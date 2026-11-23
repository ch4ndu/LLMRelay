/// <reference lib="deno.ns" />
import { Window } from "happy-dom";
import type { ReactNode } from "react";
import type { Root } from "react-dom/client";
import { roleLabel, ROLES } from "./types";
import type {
  AppState,
  AttentionActionKind,
  AttentionItem,
  AttentionTarget,
  CapabilityRecordFunctionalProofOperation,
  CmuxKeyboardControlOutcome,
  CmuxSessionSurface,
  CmuxViewOutcome,
  ContinuationAction,
  DecisionExplanation,
  DiagnosticsRuntimeBinding,
  ObservedUsage,
  WorkflowComparisonPage,
  WorkflowComparisonQuery,
  ComparisonEvidencePage,
  ComparisonEvidenceRow,
  PermissionRequest,
  Project,
  ProjectExecution,
  ProviderFailureHold,
  ProviderValidationBatch,
  RuntimeAdmissionState,
  Session,
  SingleAgentCheck,
  SingleAgentRun,
  StateCursor,
  StateWaitResult,
  Task,
  TranscriptPage,
  TripSetupProfile,
  TripSetupState,
  TripTaskVerification,
} from "./types";
import type { LiveEnvironment, LiveStatus } from "./liveState";
import type { WorkflowCommandRunner } from "./components/WorkflowControls";

const window = new Window({ url: "http://127.0.0.1/" });
for (
  const [name, value] of Object.entries({
    window,
    document: window.document,
    localStorage: window.localStorage,
    sessionStorage: window.sessionStorage,
    Event: window.Event,
    Node: window.Node,
    HTMLElement: window.HTMLElement,
    KeyboardEvent: window.KeyboardEvent,
    PointerEvent: window.PointerEvent,
    IS_REACT_ACT_ENVIRONMENT: true,
  })
) {
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value,
  });
}

const { act, useLayoutEffect, useState } = await import("react");
const { createRoot } = await import("react-dom/client");
const { AttentionInbox } = await import("./components/AttentionInbox");
const { ApprovalInbox } = await import("./components/ApprovalInbox");
const { ReviewPanel } = await import("./components/ReviewPanel");
const { ResourceStatus } = await import("./components/ResourceStatus");
const { RoleSettings } = await import("./components/RoleSettings");
const { DiagnosticsPanel } = await import("./components/DiagnosticsPanel");
const { RecoveryPanel } = await import("./components/RecoveryPanel");
const { ProjectSetup } = await import("./components/ProjectSetup");
const { ProjectSettings } = await import("./components/ProjectSettings");
const { ProjectPicker } = await import("./components/ProjectPicker");
const { TaskForm } = await import("./components/TaskForm");
const { TaskDetail } = await import("./components/TaskDetail");
const { TaskBoard } = await import("./components/TaskBoard");
const { History } = await import("./components/History");
const { Recipes } = await import("./components/Recipes");
const { WorkflowControls, useWorkflowCommands } = await import(
  "./components/WorkflowControls"
);
const { storageLockName } = await import("./storageCoordination");
const { ModelSelector } = await import("./components/ModelSelector");
const { Workspace } = await import("./components/Workspace");
const { SessionTree } = await import("./components/SessionTree");
const {
  ApiError,
  ProtocolError,
  command,
  operation,
  getState,
  recipeScheduleExecutionPreview,
  getTaskContent,
  recoveryJournalChanged,
  waitForState,
  transportTimeouts,
} = await import("./api");
const { liveEnvironment, liveTiming, startLiveState } = await import(
  "./liveState"
);
const { attentionTargetProblem } = await import("./components/AttentionInbox");
const { App, applyAppearance, storedAppearance } = await import("./App");
const { MarkdownContent, safeMarkdownUrl } = await import(
  "./components/MarkdownContent"
);
const { taskStatus } = await import("./components/TaskBoard");
const { GuidanceRecovery } = await import("./components/GuidanceRecovery");
const { ProviderSettings } = await import("./components/ProviderSettings");
const { explainError } = await import("./components/ErrorNotice");
const { AppErrorBoundary } = await import("./components/AppErrorBoundary");
const nativeFetch = globalThis.fetch;
const fixtureSource = Symbol("protocol fixture source");
type FixtureFetch = typeof fetch & { [fixtureSource]?: typeof fetch };
// Shared fixtures advertise only the capabilities their transports implement.
// Conversation flows opt in explicitly to their additional read/mutation contract.
const allFeatures = [
  "http_operational_v1",
  "history_view_v1",
  "provider_validation_v1",
  "multi_workflow_v1",
  "task_interactions_v1",
  "history_insights_v1",
  "workflow_comparisons_v1",
  "project_knowledge_v1",
  "schedule_execution_authorization_v1",
];
const protocolFixture = (features = allFeatures, instanceId = "test-instance") =>
  new Response(
    JSON.stringify({
      generation: 1,
      server_version: "fixture",
      instance_id: instanceId,
      supported_features: features,
    }),
    { headers: { "content-type": "application/json" } },
  );
let protocolFixtureResponder = () => Promise.resolve(protocolFixture());
const wrapFetch = (source: typeof fetch): FixtureFetch => {
  const wrapped =
    ((input: string | URL | Request, init?: RequestInit) =>
      String(input) === "/api/protocol"
        ? protocolFixtureResponder()
        : /^\/api\/tasks\/[^/]+\/activity(?:\?|$)/.test(String(input))
        ? Promise.resolve(new Response(JSON.stringify({ events: [], next_cursor: null, historical_associations_incomplete: true }), { headers: { "content-type": "application/json" } }))
        : source(input, init)) as FixtureFetch;
  wrapped[fixtureSource] = source;
  return wrapped;
};
let fixtureFetch = wrapFetch(nativeFetch);
Object.defineProperty(globalThis, "fetch", {
  configurable: true,
  get: () => fixtureFetch,
  set: (value: FixtureFetch) => {
    fixtureFetch = wrapFetch(value[fixtureSource] ?? value);
  },
});
// Web Locks stand-in: one FIFO queue per name. Like browsers, the head is
// granted in a later task (here a microtask), and a waiter aborted before its
// grant leaves the queue. holdStorageLock occupies a name until released.
type LockWaiter = { granted: boolean; run: () => void };
const lockQueues = new Map<string, LockWaiter[]>();
const scheduleLockGrant = (name: string) =>
  queueMicrotask(() => {
    const head = lockQueues.get(name)?.[0];
    if (!head || head.granted) return;
    head.granted = true;
    head.run();
  });
const leaveLockQueue = (name: string, waiter: LockWaiter) => {
  const queue = lockQueues.get(name) ?? [];
  const index = queue.indexOf(waiter);
  if (index >= 0) queue.splice(index, 1);
  if (queue.length) scheduleLockGrant(name);
  else lockQueues.delete(name);
};
const joinLockQueue = (name: string, waiter: LockWaiter) => {
  const queue = lockQueues.get(name) ?? [];
  lockQueues.set(name, queue);
  queue.push(waiter);
  if (queue.length === 1) scheduleLockGrant(name);
};
const storageLocks = {
  request: (
    name: string,
    options: { signal?: AbortSignal },
    callback: (lock: unknown) => unknown,
  ) =>
    new Promise<unknown>((resolve, reject) => {
      const abort = () => reject(new DOMException("Lock request aborted", "AbortError"));
      if (options.signal?.aborted) return abort();
      const withdraw = () => {
        if (waiter.granted) return;
        leaveLockQueue(name, waiter);
        abort();
      };
      const waiter: LockWaiter = {
        granted: false,
        run: () => {
          options.signal?.removeEventListener("abort", withdraw);
          try {
            resolve(callback({ name, mode: "exclusive" }));
          } catch (error) {
            reject(error);
          }
          leaveLockQueue(name, waiter);
        },
      };
      options.signal?.addEventListener("abort", withdraw);
      joinLockQueue(name, waiter);
    }),
};
const installStorageLocks = (locks: unknown) =>
  Object.defineProperty(navigator, "locks", { configurable: true, value: locks });
installStorageLocks(storageLocks);
const holdStorageLock = (storageKey: string) => {
  const name = storageLockName(storageKey);
  if (lockQueues.has(name)) throw new Error(`storage lock is busy: ${name}`);
  const holder: LockWaiter = { granted: true, run: () => {} };
  lockQueues.set(name, [holder]);
  return () => leaveLockQueue(name, holder);
};

Deno.test("ReviewPanel hides decisions for completed and cancelled tasks with retained review phases", () => {
  try {
    for (const lifecycle of ["done", "cancelled"]) {
      mount(
        <ReviewPanel
          task={{
            ...task,
            lifecycle,
            active_attempt: {
              id: "finished-review",
              phase: "awaiting_human_review",
              status: lifecycle,
              base_revision: "base",
              candidate_hash: "reviewed-candidate",
            },
          }}
          onChanged={noop}
        />,
      );
      check(
        !document.querySelector(".review-panel"),
        `${lifecycle} task still offered review decisions`,
      );
    }
  } finally {
    unmount();
  }
});

Deno.test("ReviewPanel warns before approval and binds missing-check rework to the held candidate", async () => {
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input, init) => {
    requests.push(JSON.parse(String(init?.body)));
    return new Response("{}");
  }) as typeof fetch;
  try {
    const attempt = { ...task.active_attempt!, phase: "awaiting_plan_approval", plan_hash: "plan", plan: "Plan" };
    mount(<ReviewPanel task={{ ...task, active_attempt: attempt }} onChanged={noop} />);
    check(document.body.textContent?.includes("no required verification check"), "missing preapproval warning");
    const held = { ...task, attention: "needs_input", active_attempt: {
      ...attempt, phase: "checks", status: "needs_input", candidate_hash: "reviewed",
    } };
    rerender(<ReviewPanel task={held} onChanged={noop} />);
    check(!document.body.textContent?.includes("Accept result"), "held candidate offered acceptance");
    field("Rework feedback", "Select the file check");
    click("Request rework");
    await settle();
    check(requests.length === 1 && requests[0].kind === "replan_missing_checks" &&
      requests[0].task_id === task.id && requests[0].attempt_id === attempt.id &&
      requests[0].candidate_hash === "reviewed" && requests[0].expected_version === task.version &&
      requests[0].reason === "Select the file check", "incorrect rework binding");
    check(!document.querySelector(".review-panel"), "stale request remained actionable");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("ReviewPanel sends one decision while pending and hides it after confirmation before refresh", async () => {
  const reviewing: Task = {
    ...task,
    id: "review-once",
    lifecycle: "awaiting_review",
    active_attempt: {
      id: "review-once-attempt",
      phase: "awaiting_human_review",
      status: "running",
      base_revision: "base",
      candidate_hash: "reviewed-candidate",
    },
  };
  const requests: Record<string, unknown>[] = [];
  const responses: Array<(response: Response) => void> = [];
  let refreshes = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return await new Promise<Response>((resolve) => responses.push(resolve));
    }) as typeof fetch;
  try {
    mount(
      <ReviewPanel
        task={reviewing}
        onChanged={() => {
          refreshes += 1;
        }}
      />,
    );
    field("Review or rework feedback", "An alternative decision");
    const accept = [...document.querySelectorAll("button")].find((button) =>
      button.textContent === "Accept result"
    )!;
    act(() => {
      accept.click();
      accept.click();
    });
    await settle();
    check(
      accept.disabled,
      "accept stayed enabled while its request was pending",
    );
    click("Request rework");
    await settle();
    check(
      requests.length === 1,
      "repeated or conflicting clicks submitted another decision",
    );
    check(requests[0].decision === "accept", "the accepted decision changed");
    responses[0](
      new Response(JSON.stringify({
        result: {
          entity_id: reviewing.id,
          version: reviewing.version + 1,
          state: "accepted",
        },
      })),
    );
    await settle();
    check(
      refreshes === 1,
      "the confirmed decision did not request state refresh",
    );
    check(
      !document.querySelector(".review-panel"),
      "accepted decision remained actionable before the state refresh",
    );
    rerender(<ReviewPanel task={{ ...reviewing }} onChanged={noop} />);
    check(
      !document.querySelector(".review-panel"),
      "an unchanged snapshot restored the accepted decision",
    );
    rerender(
      <ReviewPanel
        task={{
          ...reviewing,
          version: reviewing.version + 1,
          lifecycle: "done",
          active_attempt: { ...reviewing.active_attempt!, status: "done" },
        }}
        onChanged={noop}
      />,
    );
    check(
      !document.querySelector(".review-panel"),
      "completed snapshot restored the accepted decision",
    );
    check(requests.length === 1, "completion submitted an extra request");
  } finally {
    for (const resolve of responses) resolve(new Response("{}"));
    await settle();
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("ReviewPanel preserves the operation identity after an unconfirmed decision", async () => {
  const reviewing: Task = {
    ...task,
    id: "review-unconfirmed",
    lifecycle: "awaiting_review",
    active_attempt: {
      id: "review-unconfirmed-attempt",
      phase: "awaiting_human_review",
      status: "running",
      base_revision: "base",
      candidate_hash: "reviewed-candidate",
    },
  };
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      if (requests.length === 1) {
        throw new ApiError("request outcome is unknown", 0, undefined, true);
      }
      return new Response(JSON.stringify({ result: { state: "accepted" } }));
    }) as typeof fetch;
  try {
    mount(<ReviewPanel task={reviewing} onChanged={noop} />);
    click("Accept result");
    await settle();
    check(
      !!document.querySelector(".review-panel"),
      "an unconfirmed decision hid the review",
    );
    check(
      document.body.textContent?.includes("Refresh and reconcile"),
      "uncertain outcome lost its recovery guidance",
    );
    rerender(<ReviewPanel task={{ ...reviewing }} onChanged={noop} />);
    click("Accept result");
    await settle();
    check(requests.length === 2, "the explicit retry did not submit");
    check(
      requests[0].operation_id === requests[1].operation_id,
      "the retry created a new operation for an uncertain outcome",
    );
    check(
      !document.querySelector(".review-panel"),
      "confirmed retry left acceptance visible",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 Recipes creates an exact draft and explicitly arms a paused schedule", async () => {
  sessionStorage.clear();
  const requests: Record<string, unknown>[] = [];
  const opened: string[] = [];
  let refreshes = 0;
  const refreshed = () => {
    refreshes += 1;
  };
  let failNextSave = false;
  let failNextConflict = false;
  let deferRecipeSave = false;
  let finishRecipeSave: ((response: Response) => void) | undefined;
  const currentProject: Project = {
    ...initialized,
    trip: { ...initialized.trip!, active_config_revision_id: "config-1" },
  };
  const state: AppState = {
    ...liveBase,
    projects: [currentProject],
    profile_sets: [{
      id: "profile-1",
      project_id: "p1",
      name: "Saved roles",
      version: 1,
      archived: false,
      revision: 1,
      revision_id: "profile-rev-1",
      roles: inheritedRoles as Record<
        (typeof ROLES)[number],
        { provider: "codex"; model: string; effort: string }
      >,
      config_revision_id: "config-1",
      configuration_hash: "hash-1",
    }],
    task_recipes: [{
      id: "recipe-1",
      project_id: "p1",
      name: "Review",
      version: 2,
      archived: false,
      revision: 2,
      revision_id: "recipe-rev-2",
      title: "Review change",
      description: "",
      acceptance_criteria: ["Evidence"],
      priority: 0,
      profile_revision_id: "profile-rev-1",
      required_check_ids: ["old-check"],
      config_revision_id: "config-1",
      configuration_hash: "hash-1",
      workflow_version: "workflow-1",
      workflow_hash: "workflow-hash",
    }],
    recipe_schedules: [{
      id: "schedule-1",
      project_id: "p1",
      name: "Morning",
      version: 1,
      archived: false,
      paused: true,
      recipe_revision_id: "recipe-rev-2",
      recipe_name: "Review",
      recipe_config_revision_id: "config-1",
      recipe_archived: false,
      cadence: "daily",
      anchor_utc: "2026-10-01T09:00:00Z",
      next_fire_utc: null,
      last_fire: null,
    }],
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (deferRecipeSave && body.kind === "upsert_task_recipe") {
        return await new Promise<Response>((resolve) => { finishRecipeSave = resolve; });
      }
      if (failNextSave) {
        failNextSave = false;
        throw new ApiError(
          "unknown save outcome",
          0,
          String(body.operation_id),
          true,
        );
      }
      if (failNextConflict) {
        failNextConflict = false;
        throw new ApiError("version conflict", 409);
      }
      return new Response(
        JSON.stringify({ result: { entity_id: "AJ-created", version: 1 } }),
      );
    }) as typeof fetch;
  try {
    mount(
      <Recipes
        state={state}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={(id) => opened.push(id)}
      />,
    );
    field("Name", "Unsaved profile edits");
    rerender(
      <Recipes
        state={{ ...state, revision: "2" }}
        project={currentProject}
        onChanged={noop}
        onOpenTask={(id) => opened.push(id)}
      />,
    );
    check(
      findField("Name").value === "Unsaved profile edits",
      "polling reset the dirty profile form",
    );
    click("Save profile set");
    await settle();
    const profileSave = requests.find((body) =>
      body.kind === "upsert_profile_set"
    );
    check(
      profileSave?.name === "Unsaved profile edits" &&
        profileSave.profile_set_id === null &&
        profileSave.expected_version === null &&
        Object.keys(profileSave.roles as object).length === 6,
      "profile save did not submit the six-role configuration",
    );
    const sections = [...document.querySelectorAll("section.panel")];
    const profilePanel = sections.find((element) =>
      element.querySelector("h2")?.textContent === "Saved agent settings"
    )!;
    act(() =>
      profilePanel.querySelector<HTMLButtonElement>("article button")!.click()
    );
    field("Name", "Edited saved roles");
    click("Save profile set");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "upsert_profile_set" &&
        body.profile_set_id === "profile-1" &&
        body.expected_version === 1 && body.name === "Edited saved roles"
      ),
      "profile edit lost its identity or version",
    );
    act(() =>
      profilePanel.querySelectorAll<HTMLButtonElement>("article button")[1]
        .click()
    );
    await settle();
    check(
      requests.some((body) =>
        body.kind === "archive_profile_set" &&
        body.profile_set_id === "profile-1" && body.expected_version === 1
      ),
      "profile Archive lost its identity or version",
    );
    const recipePanel = sections.find((element) =>
      element.querySelector("h2")?.textContent === "Task templates"
    )!;
    const recipeFields = recipePanel.querySelectorAll<HTMLInputElement>(
      "input",
    );
    change(recipeFields[0], "New review");
    change(recipeFields[1], "Review exact revision");
    change(
      recipePanel.querySelectorAll<HTMLSelectElement>("select")[1],
      "profile-rev-1",
    );
    click("Save template");
    await settle();
    const recipeSave = requests.find((body) =>
      body.kind === "upsert_task_recipe"
    );
    check(
      recipeSave?.title === "Review exact revision" &&
        recipeSave.profile_revision_id === "profile-rev-1" &&
        recipeSave.recipe_id === null && recipeSave.expected_version === null,
      "recipe save did not submit the selected profile revision",
    );
    act(() =>
      recipePanel.querySelector<HTMLButtonElement>("article button")!.click()
    );
    click("Save template");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "upsert_task_recipe" &&
        body.recipe_id === "recipe-1" && body.expected_version === 2 &&
        Array.isArray(body.required_check_ids) &&
        body.required_check_ids.length === 0
      ),
      "recipe edit reused a historical check instead of requiring reselection",
    );
    click("New", recipePanel);
    change(findField("Name", recipePanel), "Original recipe");
    change(findField("Task title", recipePanel), "Original task title");
    change(recipePanel.querySelectorAll<HTMLSelectElement>("select")[1], "profile-rev-1");
    deferRecipeSave = true;
    click("Save template");
    await settle();
    check(!!finishRecipeSave && requests.at(-1)?.recipe_id === null,
      "the new recipe save did not reach the deferred response");
    change(recipePanel.querySelector<HTMLSelectElement>("select")!, "single_agent");
    change(findField("Task title", recipePanel), "New workflow title");
    deferRecipeSave = false;
    finishRecipeSave?.(new Response(JSON.stringify({ result: { entity_id: "late-trip-recipe", version: 1 } })));
    await settle();
    check(recipePanel.querySelector("h3")?.textContent === "New template" &&
      findField("Task title", recipePanel).value === "New workflow title",
      "a late TRIP save attached the old identity or replaced text after switching workflow family");
    const schedulePanel = sections.find((element) =>
      element.querySelector("h2")?.textContent === "Draft schedules"
    )!;
    const scheduleInputs = schedulePanel.querySelectorAll<HTMLInputElement>(
      "input",
    );
    change(scheduleInputs[0], "Weekly review");
    change(
      schedulePanel.querySelector<HTMLSelectElement>("select")!,
      "recipe-rev-2",
    );
    change(
      schedulePanel.querySelectorAll<HTMLSelectElement>("select")[1],
      "weekly",
    );
    change(scheduleInputs[1], "2026-10-01T09:00:00Z");
    click("Save schedule");
    await settle();
    const scheduleSave = requests.find((body) =>
      body.kind === "upsert_recipe_schedule"
    );
    check(
      scheduleSave?.cadence === "weekly" &&
        scheduleSave.recipe_revision_id === "recipe-rev-2" &&
        scheduleSave.schedule_id === null &&
        scheduleSave.expected_version === null,
      "schedule create did not submit the selected revision and cadence",
    );
    click("Create draft");
    await settle();
    const draft = requests.find((body) =>
      body.kind === "create_draft_from_recipe"
    );
    check(
      draft?.recipe_id === "recipe-1" &&
        draft.recipe_revision_id === "recipe-rev-2" &&
        draft.expected_recipe_version === 2 && opened[0] === "AJ-created",
      "manual draft did not use exact recipe identity or navigate to the task",
    );
    act(() =>
      recipePanel.querySelectorAll<HTMLButtonElement>("article button")[2]
        .click()
    );
    await settle();
    check(
      requests.some((body) =>
        body.kind === "archive_task_recipe" &&
        body.recipe_id === "recipe-1" && body.expected_version === 2
      ),
      "recipe Archive lost its identity or version",
    );
    click("Enable");
    await settle();
    const enable = requests.find((body) =>
      body.kind === "resume_recipe_schedule"
    );
    check(
      enable?.schedule_id === "schedule-1" && enable.expected_version === 1,
      "Enable did not submit the sole arming command",
    );
    act(() =>
      schedulePanel.querySelector<HTMLButtonElement>("article button")!.click()
    );
    change(
      schedulePanel.querySelectorAll<HTMLSelectElement>("select")[1],
      "weekly",
    );
    click("Save schedule");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "upsert_recipe_schedule" &&
        body.schedule_id === "schedule-1" && body.expected_version === 1 &&
        body.cadence === "weekly"
      ),
      "schedule edit lost its identity or expected version",
    );
    rerender(
      <Recipes
        state={{
          ...state,
          recipe_schedules: [{
            ...state.recipe_schedules[0],
            paused: false,
            version: 2,
          }],
        }}
        project={currentProject}
        onChanged={noop}
        onOpenTask={noop}
      />,
    );
    click("Pause");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "pause_recipe_schedule" &&
        body.schedule_id === "schedule-1" && body.expected_version === 2
      ),
      "Pause did not submit the schedule version",
    );
    rerender(
      <Recipes
        state={{
          ...state,
          recipe_schedules: [{
            ...state.recipe_schedules[0],
            paused: true,
            version: 3,
            last_fire: {
              outcome: "missed",
              scheduled_for_utc: "2026-10-01T09:00:00Z",
              task_id: null,
              reason: null,
              missed_count: 1,
              missed_first_utc: "2026-10-01T09:00:00Z",
              missed_last_utc: "2026-10-01T09:00:00Z",
            },
          }],
        }}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    click("Resume");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "resume_recipe_schedule" &&
        body.schedule_id === "schedule-1" && body.expected_version === 3
      ),
      "Resume did not submit the paused schedule version",
    );
    const activeSchedule = [...document.querySelectorAll("section.panel")].find(
      (element) =>
        element.querySelector("h2")?.textContent === "Draft schedules",
    )!;
    act(() =>
      activeSchedule.querySelectorAll<HTMLButtonElement>("article button")[2]
        .click()
    );
    await settle();
    check(
      requests.some((body) =>
        body.kind === "archive_recipe_schedule" &&
        body.schedule_id === "schedule-1" && body.expected_version === 3
      ),
      "schedule Archive did not submit the exact version",
    );
    act(() =>
      profilePanel.querySelector<HTMLButtonElement>("article button")!.click()
    );
    field("Name", "Unknown profile result");
    failNextSave = true;
    const refreshBefore = refreshes;
    click("Save profile set");
    await settle();
    const ambiguousSave = requests.at(-1)!;
    check(
      refreshes > refreshBefore,
      "unknown result did not refresh current state",
    );
    field("Name", "Changed after unknown result");
    const beforeBlocked = requests.length;
    click("Save profile set");
    await settle();
    check(
      requests.length === beforeBlocked &&
        document.body.textContent?.includes("unknown result"),
      "editing an ambiguous save dispatched a second operation",
    );
    act(() =>
      profilePanel.querySelectorAll<HTMLButtonElement>("article button")[1]
        .click()
    );
    await settle();
    check(
      requests.length === beforeBlocked,
      "cross-action Archive bypassed the pending profile edit",
    );
    const refreshedState = {
      ...state,
      profile_sets: [{
        ...state.profile_sets[0],
        version: 2,
        name: "Unknown profile result",
      }],
    };
    rerender(
      <Recipes
        state={refreshedState}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    act(() =>
      profilePanel.querySelector<HTMLButtonElement>("article button")!.click()
    );
    check(
      findField("Name").value === "Unknown profile result",
      "refreshed profile was not selectable",
    );
    unmount();
    mount(
      <Recipes
        state={refreshedState}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    const remountedProfile = [...document.querySelectorAll("section.panel")]
      .find((element) =>
        element.querySelector("h2")?.textContent === "Saved agent settings"
      )!;
    act(() =>
      remountedProfile.querySelector<HTMLButtonElement>("article button")!
        .click()
    );
    field("Name", "Modified after remount");
    click("Save profile set");
    await settle();
    check(
      requests.length === beforeBlocked &&
        document.body.textContent?.includes("Retry exact pending request"),
      "remount lost the pending guard",
    );
    click("Retry exact pending request");
    await settle();
    check(
      requests.at(-1)?.operation_id === ambiguousSave.operation_id &&
        JSON.stringify(requests.at(-1)) === JSON.stringify(ambiguousSave),
      "explicit retry changed the pending body or operation identity",
    );
    click("Save profile set");
    await settle();
    check(
      requests.at(-1)?.name === "Modified after remount" &&
        requests.at(-1)?.profile_set_id === "profile-1" &&
        requests.at(-1)?.operation_id !== ambiguousSave.operation_id,
      "existing-ID edit did not remain bound after exact retry receipt",
    );
    field("Name", "Conflict profile result");
    failNextConflict = true;
    click("Save profile set");
    await settle();
    const conflictId = requests.at(-1)?.operation_id;
    field("Name", "Edited after conflict");
    click("Save profile set");
    await settle();
    check(
      requests.at(-1)?.operation_id !== conflictId &&
        requests.at(-1)?.name === "Edited after conflict",
      "conflict retry failed to submit the edited intent with a fresh identity",
    );
    click("New");
    field("Name", "Creation with lost response");
    failNextSave = true;
    click("Save profile set");
    await settle();
    const unknownCreate = requests.at(-1)!;
    const beforeCreateRetry = requests.length;
    check(
      unknownCreate.profile_set_id === null &&
        sessionStorage.getItem("llmrelay.m9.pending-commands.v1")?.includes(
          String(unknownCreate.operation_id),
        ),
      "unknown create was not retained before navigation",
    );
    const otherProject = {
      ...currentProject,
      id: "p2",
      display_name: "Other project",
    };
    rerender(
      <Recipes
        state={{ ...state, projects: [currentProject, otherProject] }}
        project={otherProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    rerender(
      <Recipes
        state={state}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    unmount();
    mount(
      <Recipes
        state={state}
        project={currentProject}
        onChanged={refreshed}
        onOpenTask={noop}
      />,
    );
    field("Name", "Another creation after reload");
    click("Save profile set");
    await settle();
    check(
      requests.length === beforeCreateRetry,
      "unknown create became a fresh create after remount",
    );
    click("Retry exact pending request");
    await settle();
    check(
      requests.length === beforeCreateRetry + 1 &&
        JSON.stringify(requests.at(-1)) === JSON.stringify(unknownCreate) &&
        document.body.textContent?.includes("New profile set") &&
        findField("Name").value === "Another creation after reload",
      "unknown create retry changed the request or rebound an unrelated New profile",
    );
    field("Name", "Project one draft");
    rerender(
      <Recipes
        state={{ ...state, projects: [currentProject, otherProject] }}
        project={otherProject}
        onChanged={noop}
        onOpenTask={noop}
      />,
    );
    check(
      findField("Name").value === "",
      "project change retained another project's dirty form",
    );
    check(
      requests.every((body) =>
        !["make_ready", "scheduler_run_once", "approve_plan"].includes(
          String(body.kind),
        )
      ),
      "recipe controls submitted execution or approval authority",
    );
  } finally {
    unmount();
    sessionStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("A05 recipe New controls preserve each form identity during deferred saves", async () => {
  sessionStorage.clear();
  const currentProject: Project = {
    ...initialized,
    trip: { ...initialized.trip!, active_config_revision_id: "config-1" },
  };
  const state: AppState = {
    ...liveBase,
    projects: [currentProject],
    profile_sets: [{
      id: "profile-1",
      project_id: "p1",
      name: "Saved profile",
      version: 1,
      archived: false,
      revision: 1,
      revision_id: "profile-rev-1",
      roles: inheritedRoles as Record<
        (typeof ROLES)[number],
        { provider: "codex"; model: string; effort: string }
      >,
      config_revision_id: "config-1",
      configuration_hash: "profile-hash",
    }],
    task_recipes: [{
      id: "recipe-1",
      project_id: "p1",
      name: "Saved recipe",
      version: 1,
      archived: false,
      revision: 1,
      revision_id: "recipe-rev-1",
      title: "Saved task",
      description: "",
      acceptance_criteria: [],
      priority: 0,
      profile_revision_id: "profile-rev-1",
      required_check_ids: [],
      config_revision_id: "config-1",
      configuration_hash: "recipe-hash",
      workflow_version: "workflow-1",
      workflow_hash: "workflow-hash",
    }],
    recipe_schedules: [],
  };
  const deferred: Array<{
    body: Record<string, unknown>;
    resolve: (response: Response) => void;
  }> = [];
  globalThis.fetch = (async (
    _input: string | URL | Request,
    init?: RequestInit,
  ) => {
    const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
    return await new Promise<Response>((resolve) => {
      deferred.push({ body, resolve });
    });
  }) as typeof fetch;
  const panel = (heading: string) =>
    [...document.querySelectorAll<HTMLElement>("section.panel")].find(
      (element) => element.querySelector("h2")?.textContent === heading,
    )!;
  const newButton = (owner: HTMLElement) =>
    [...owner.querySelectorAll<HTMLButtonElement>("button")].find(
      (button) => button.textContent === "New",
    )!;
  try {
    mount(
      <Recipes
        state={state}
        project={currentProject}
        onChanged={noop}
        onOpenTask={noop}
      />,
    );

    const profilePanel = panel("Saved agent settings");
    field("Name", "Profile being saved");
    click("Save profile set");
    await settle();
    const profileNew = newButton(profilePanel);
    check(profileNew.disabled, "profile New remained enabled during its save");
    act(() => profileNew.click());
    check(
      findField("Name").value === "Profile being saved",
      "profile New changed identity while its save was pending",
    );
    field("Name", "Profile edit made while saving");
    deferred[0].resolve(
      new Response(JSON.stringify({
        result: { entity_id: "profile-created", version: 1 },
      })),
    );
    await settle();
    check(
      profilePanel.querySelector("h3")?.textContent === "Edit profile set" &&
        findField("Name").value === "Profile edit made while saving",
      "profile response lost a same-form edit or attached to another draft",
    );

    const recipePanel = panel("Task templates");
    const recipeInputs = recipePanel.querySelectorAll<HTMLInputElement>(
      "input",
    );
    change(recipeInputs[0], "Recipe being saved");
    change(recipeInputs[1], "Original recipe task");
    change(
      recipePanel.querySelectorAll<HTMLSelectElement>("select")[1],
      "profile-rev-1",
    );
    click("Save template");
    await settle();
    const recipeNew = newButton(recipePanel);
    check(recipeNew.disabled, "recipe New remained enabled during its save");
    act(() => recipeNew.click());
    check(
      recipeInputs[0].value === "Recipe being saved",
      "recipe New changed identity while its save was pending",
    );
    change(recipeInputs[0], "Recipe edit made while saving");
    deferred[1].resolve(
      new Response(JSON.stringify({
        result: { entity_id: "recipe-created", version: 1 },
      })),
    );
    await settle();
    check(
      recipePanel.querySelector("h3")?.textContent === "Edit template" &&
        recipeInputs[0].value === "Recipe edit made while saving",
      "recipe response lost a same-form edit or attached to another draft",
    );

    const schedulePanel = panel("Draft schedules");
    const scheduleInputs = schedulePanel.querySelectorAll<HTMLInputElement>(
      "input",
    );
    change(scheduleInputs[0], "Schedule being saved");
    change(
      schedulePanel.querySelector<HTMLSelectElement>("select")!,
      "recipe-rev-1",
    );
    click("Save schedule");
    await settle();
    const scheduleNew = newButton(schedulePanel);
    check(
      scheduleNew.disabled,
      "schedule New remained enabled during its save",
    );
    act(() => scheduleNew.click());
    check(
      scheduleInputs[0].value === "Schedule being saved",
      "schedule New changed identity while its save was pending",
    );
    change(scheduleInputs[0], "Schedule edit made while saving");
    deferred[2].resolve(
      new Response(JSON.stringify({
        result: { entity_id: "schedule-created", version: 1 },
      })),
    );
    await settle();
    check(
      schedulePanel.querySelector("h3")?.textContent === "Edit schedule" &&
        scheduleInputs[0].value === "Schedule edit made while saving",
      "schedule response lost a same-form edit or attached to another draft",
    );
    check(
      deferred.map((entry) => entry.body.kind).join(",") ===
        "upsert_profile_set,upsert_task_recipe,upsert_recipe_schedule",
      "deferred saves did not exercise all three ordinary form paths",
    );
  } finally {
    unmount();
    sessionStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 App opens created and recovered recipe drafts after authoritative refresh", async () => {
  const projectWithRecipe = {
    ...initialized,
    trip: { ...initialized.trip!, active_config_revision_id: "config-1" },
  };
  const initial: AppState = {
    ...liveBase,
    projects: [projectWithRecipe],
    tasks: [],
    task_recipes: [{
      id: "recipe-1",
      project_id: "p1",
      name: "Review",
      version: 2,
      archived: false,
      revision: 2,
      revision_id: "recipe-rev-2",
      title: "Review change",
      description: "",
      acceptance_criteria: [],
      priority: 0,
      profile_revision_id: "profile-rev-1",
      required_check_ids: [],
      config_revision_id: "config-1",
      configuration_hash: "hash-1",
      workflow_version: "workflow-1",
      workflow_hash: "workflow-hash",
    }],
  };
  const created: AppState = {
    ...initial,
    revision: "2",
    tasks: [{
      ...task,
      id: "AJ-created",
      title: "Review change",
      lifecycle: "backlog",
      active_attempt: undefined,
    }],
  };
  const priorEnvironment = { ...liveEnvironment };
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      return new Response(
        JSON.stringify({ result: { entity_id: "AJ-created", version: 1 } }),
      );
    }) as typeof fetch;
  try {
    for (
      const outcome of ["created", "recovered", "missing", "left"] as const
    ) {
      const recovered = outcome === "recovered";
      const live = liveHarness();
      liveEnvironment.transport = live.environment.transport;
      liveEnvironment.scheduler = live.environment.scheduler;
      localStorage.clear();
      localStorage.setItem("agenticjira.page", "recipes");
      localStorage.setItem("agenticjira.project", "p1");
      sessionStorage.clear();
      if (recovered) {
        const body = {
          kind: "create_draft_from_recipe",
          project_id: "p1",
          operation_id: "pending-create",
          recipe_id: "recipe-1",
          recipe_revision_id: "recipe-rev-2",
          expected_recipe_version: 2,
        };
        sessionStorage.setItem(
          "llmrelay.m9.pending-commands.v1",
          JSON.stringify([{
            version: 1,
            resource: "p1:recipe:recipe-1",
            body,
          }]),
        );
      }
      mount(<App />);
      await settle();
      live.reads[0].resolve(initial);
      await settle();
      click(recovered ? "Retry exact pending request" : "Create draft");
      await settle();
      check(
        !document.querySelector('[role="dialog"]') && live.reads.length >= 2,
        "task detail opened before the authoritative read",
      );
      if (outcome === "left") click("Tasks");
      const next = outcome === "missing" ? initial : created;
      live.reads[1].resolve(next);
      await settle();
      for (let index = 2; index < live.reads.length; index++) {
        live.reads[index].resolve(next);
        await settle();
      }
      check(
        requests.at(-1)?.kind === "create_draft_from_recipe" &&
          (!recovered || requests.at(-1)?.operation_id === "pending-create"),
        `${outcome} draft did not submit the exact command`,
      );
      if (outcome === "created" || outcome === "recovered") {
        check(
          document.querySelector('[role="dialog"]')?.getAttribute(
            "data-attention-target",
          ) === "task:AJ-created",
          `${outcome} draft did not open its task detail`,
        );
      } else {
        check(
          !document.querySelector('[role="dialog"]') &&
            (outcome === "left" ||
              document.body.textContent?.includes("not in the latest state")),
          `${outcome} draft crossed navigation or selected a task missing from the refresh`,
        );
      }
      unmount();
    }
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    sessionStorage.clear();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 exact create retry leaves unrelated recipe and schedule New forms unbound", async () => {
  const requests: Record<string, unknown>[] = [];
  const currentProject = {
    ...initialized,
    trip: { ...initialized.trip!, active_config_revision_id: "config-1" },
  };
  const state: AppState = {
    ...liveBase,
    projects: [currentProject],
    tasks: [],
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({ result: { entity_id: "recovered", version: 1 } }),
      );
    }) as typeof fetch;
  try {
    for (
      const kind of ["upsert_task_recipe", "upsert_recipe_schedule"] as const
    ) {
      sessionStorage.clear();
      const recipe = kind === "upsert_task_recipe";
      const body = recipe
        ? {
          kind,
          project_id: "p1",
          operation_id: "pending-recipe",
          recipe_id: null,
          expected_version: null,
          name: "Original",
          title: "Original task",
          description: "",
          acceptance_criteria: [],
          priority: 0,
          profile_revision_id: "profile-rev-1",
          required_check_ids: [],
        }
        : {
          kind,
          project_id: "p1",
          operation_id: "pending-schedule",
          schedule_id: null,
          expected_version: null,
          name: "Original",
          recipe_revision_id: "recipe-rev-2",
          cadence: "daily",
          anchor_utc: "2026-10-01T09:00:00Z",
        };
      sessionStorage.setItem(
        "llmrelay.m9.pending-commands.v1",
        JSON.stringify([{
          version: 1,
          resource: recipe ? "p1:recipe:new" : "p1:schedule:new",
          body,
        }]),
      );
      mount(
        <Recipes
          state={state}
          project={currentProject}
          onChanged={noop}
          onOpenTask={noop}
        />,
      );
      const heading = recipe ? "Task templates" : "Draft schedules";
      const panel = [...document.querySelectorAll("section.panel")].find((
        element,
      ) => element.querySelector("h2")?.textContent === heading)!;
      change(panel.querySelector<HTMLInputElement>("input")!, "Unrelated");
      click("Retry exact pending request");
      await settle();
      check(
        panel.querySelector("h3")?.textContent ===
            (recipe ? "New template" : "New schedule") &&
          panel.querySelector<HTMLInputElement>("input")?.value ===
            "Unrelated" &&
          requests.at(-1)?.operation_id === body.operation_id &&
          document.body.textContent?.includes("Pending request recovered"),
        `${heading} exact retry rebound or erased an unrelated New form`,
      );
      unmount();
    }
  } finally {
    unmount();
    sessionStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 archived backlog drafts stay visible in History for Restore", async () => {
  const requests: Record<string, unknown>[] = [];
  const archivedDraft: Task = {
    ...task,
    id: "AJ-archived",
    lifecycle: "backlog",
    archived: true,
    active_attempt: undefined,
    version: 3,
    can_archive: false,
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.body) requests.push(JSON.parse(String(init.body)));
      return new Response(
        JSON.stringify({ result: { entity_id: archivedDraft.id, version: 4 } }),
      );
    }) as typeof fetch;
  try {
    mount(
      <History
        tasks={[archivedDraft]}
        projects={[initialized]}
        incarnation="history-fixture"
        onOpen={noop}
        onChanged={noop}
      />,
    );
    check(
      document.body.textContent?.includes("AJ-archived"),
      "archived draft is missing from History",
    );
    click("Restore");
    await settle();
    check(
      requests[0]?.kind === "restore" &&
        requests[0]?.task_id === archivedDraft.id &&
        requests[0]?.expected_version === 3,
      "History did not submit the ordinary Restore command",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 task detail Archive submits the never-attempted draft version", async () => {
  const requests: Record<string, unknown>[] = [];
  const draft: Task = {
    ...task,
    id: "AJ-draft",
    lifecycle: "backlog",
    archived: false,
    active_attempt: undefined,
    version: 4,
    can_archive: true,
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.body) requests.push(JSON.parse(String(init.body)));
      return new Response(
        JSON.stringify({ result: { entity_id: draft.id, version: 5 } }),
      );
    }) as typeof fetch;
  try {
    mount(
      <TaskDetail
        task={draft}
        state={{ ...liveBase, tasks: [draft] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    click("Activity");
    click("Archive");
    await settle();
    check(
      requests.some((body) =>
        body.kind === "archive" && body.task_id === draft.id &&
        body.expected_version === 4
      ),
      "Task detail did not archive the exact draft version",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("task detail explains an unset-up project plainly and routes to project setup", () => {
  const draft: Task = {
    ...task,
    id: "AJ-unset",
    lifecycle: "backlog",
    active_attempt: undefined,
    can_archive: true,
  };
  const unset: Project = {
    ...initialized,
    trip: {
      readiness: "not_initialized",
      reason: "Project setup has not been inspected",
      detected_installation: "unknown",
    },
  };
  const raw =
    "project TRIP readiness is not_initialized; execution requires ready";
  const decision: DecisionExplanation = {
    decision_schema: 1,
    reason_code: "task.backlog_readiness",
    disposition: "waiting",
    subject: { project_id: unset.id, task_id: draft.id },
    observed_revision: { task_version: draft.version },
    primary_blocker: {
      code: "task.project_ready",
      state: "missing",
      owner: "human",
      evidence: null,
      message: raw,
    },
    prerequisites: [],
    ownership: { owner: "human", state: "recorded_task_status", binding: {} },
    next_action: {
      operation: "inspect_project",
      enabled: true,
      owner: "human",
      binding: { project_id: unset.id },
    },
    control_policy: {
      allowed_controls: ["inspect_project"],
      disabled_reason_code: "task.project_ready",
    },
  };
  const opened: string[] = [];
  try {
    mount(
      <TaskDetail
        task={draft}
        state={{
          ...liveBase,
          projects: [unset],
          tasks: [draft],
          decisions: [decision],
        }}
        onClose={noop}
        onChanged={noop}
        onOpenSetup={(projectId) => opened.push(projectId)}
      />,
    );
    const waiting = document.querySelector(
      '[aria-labelledby="task-waiting-title"]',
    );
    const primary = waiting?.querySelector("p")?.textContent || "";
    const summary = document.querySelector(".decision-summary")?.textContent ||
      "";
    check(
      primary.includes("has not been set up yet") &&
        summary.includes("has not been set up yet"),
      `unset-up project was not explained plainly: ${primary} | ${summary}`,
    );
    check(
      ![primary, summary].some((text) => text.includes("not_initialized")),
      "raw readiness enum was the primary explanation",
    );
    check(
      waiting?.querySelector(".technical-details")?.textContent?.includes(raw),
      "raw readiness diagnostic was not kept under Technical details",
    );
    const makeReady = [
      ...document.querySelectorAll<HTMLButtonElement>("button"),
    ]
      .find((button) => button.textContent?.trim() === "Queue task");
    check(
      makeReady?.disabled && !makeReady.title.includes("not_initialized"),
      "Queue task was enabled or explained with the raw enum",
    );
    click("Open project setup");
    check(
      opened.length === 1 && opened[0] === unset.id,
      "Open project setup did not route to the task's project",
    );
  } finally {
    unmount();
  }
});

Deno.test("M9 malformed can_archive state is rejected before controls render", async () => {
  globalThis.fetch = (async () =>
    new Response(JSON.stringify({
      ...liveBase,
      tasks: [{ ...task, can_archive: "false" }],
    }))) as typeof fetch;
  try {
    let refused = false;
    try {
      await getState();
    } catch (error) {
      refused = error instanceof Error &&
        error.message.includes("unsupported recipe state");
    }
    check(refused, "non-boolean can_archive crossed the snapshot boundary");
    mount(
      <TaskDetail
        task={task}
        state={liveBase}
        onClose={noop}
        onChanged={noop}
      />,
    );
    click("Activity");
    const archive = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Archive");
    check(
      archive?.disabled,
      "last known good state unexpectedly enabled Archive",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M9 board and detail display exact scheduled draft provenance", () => {
  const scheduled: Task = {
    ...task,
    id: "AJ-scheduled",
    lifecycle: "backlog",
    can_archive: true,
    recipe_provenance: {
      recipe_id: "recipe-1",
      recipe_name: "Review",
      recipe_revision_id: "revision-2",
      recipe_revision: 2,
      profile_revision_id: "profile-revision-3",
      required_check_ids: [],
      config_revision_id: "config-1",
      configuration_hash: "hash-1",
      workflow_version: "workflow-1",
      workflow_hash: "workflow-hash",
      schedule_id: "schedule-1",
      scheduled_for_utc: "2026-09-25T09:00:00Z",
    },
  };
  try {
    mount(
      <TaskBoard
        tasks={[scheduled]}
        projects={[initialized]}
        onOpen={noop}
        onEdit={noop}
        onChanged={noop}
      />,
    );
    check(
      document.body.textContent?.includes(
        "Scheduled TRIP draft · Review revision 2",
      ),
      "board omitted the scheduled recipe revision",
    );
    rerender(
      <TaskDetail
        task={scheduled}
        state={{ ...liveBase, tasks: [scheduled] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    click("Activity");
    check(
      document.body.textContent?.includes("Exact recipe revision revision-2") &&
        document.body.textContent?.includes(
          "schedule schedule-1 at 2026-09-25T09:00:00Z",
        ),
      "detail omitted exact scheduled provenance",
    );
  } finally {
    unmount();
  }
});

Deno.test("M7 unknown Claude contract explains the release route and blocks setup verification", () => {
  const compatibility = {
    status: "unknown_version" as const,
    observed_version: null,
    pack_id: "claude",
    pack_revision: "1",
    contract_id: null,
    contract_revision: null,
    short_hash: null,
    predicate_id: null,
    missing_evidence: ["reviewed_exact_version_predicate"],
    action: "update_llmrelay_release" as const,
    message: "This provider version has no reviewed contract in this release.",
  };
  try {
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          setup_operation_id: "claude-unknown",
          project_id: initialized.id,
          state: "activated",
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: true,
          installation_source_binding_reason: "activated",
          selected_profiles: [{
            role: "explorer",
            selection_state: "selected",
            profile: {
              provider: "claude",
              model: "advisory-model",
              effort: "high",
            },
            compatibility,
          }],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [],
          agents_file: {},
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        }}
        onChanged={noop}
        onViewSession={async () => ({
          state: "failed",
          message: "unavailable",
          retry_available: false,
        })}
      />,
    );
    if (
      !document.body.textContent?.includes(
        "Update LLMRelay to a release that supports this agent version",
      ) ||
      !document.body.textContent?.includes(
        "reviewed_exact_version_predicate",
      ) ||
      ![...document.querySelectorAll("button")].some((button) =>
        button.textContent?.includes("Prepare exact runtime verification") &&
        button.disabled
      )
    ) {
      throw new Error(
        "unknown Claude contract was presented as qualification eligible",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          setup_operation_id: "claude-discovery",
          project_id: initialized.id,
          state: "discovery",
          discovery_attempt_id: "claude-attempt",
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: false,
          installation_source_binding_reason: "discovery",
          selected_profiles: [{
            role: "manager",
            selection_state: "selected",
            profile: {
              provider: "claude",
              model: "advisory-model",
              effort: "high",
            },
            compatibility,
          }],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [],
          agents_file: {},
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        }}
        onChanged={noop}
        onViewSession={async () => ({
          state: "failed",
          message: "unavailable",
          retry_available: false,
        })}
      />,
    );
    if (
      [...document.querySelectorAll("button")].some((button) =>
        button.textContent?.includes("Launch manager discovery")
      )
    ) {
      throw new Error(
        "unknown Claude contract exposed a failing discovery launch",
      );
    }
    unmount();
    const savedEvidence = {
      provider: "claude" as const,
      role: "explorer" as const,
      mode: "interactive_pty",
      status: "supported" as const,
      gaps: [],
      compatibility,
    };
    mount(<DiagnosticsPanel capabilities={[savedEvidence]} />);
    if (
      !document.body.textContent?.includes(
        "Agent verification needs attention",
      ) ||
      !document.body.textContent?.includes(
        "Update LLMRelay to a release that supports this agent version",
      )
    ) {
      throw new Error(
        "diagnostics omitted the structured compatibility action",
      );
    }
    check(
      !document.body.textContent?.includes("Agent verification passed"),
      "unsupported compatibility became successful proof",
    );
    const matchedEvidence = {
      ...savedEvidence,
      compatibility: {
        ...compatibility,
        status: "matched" as const,
        observed_version: "claude 2.1.289",
        contract_id: "claude-explorer",
        contract_revision: "1",
        missing_evidence: [],
        action: "requalify_exact_profile" as const,
      },
    };
    rerender(<DiagnosticsPanel capabilities={[matchedEvidence]} />);
    check(
      document.querySelector(".compatibility-details")?.textContent?.includes(
        "This saved record passed verification.",
      ) &&
        !document.querySelector(".compatibility-details")?.textContent
          ?.includes("Next step:"),
      "successful saved evidence still advised requalification or claimed current task readiness",
    );
    rerender(
      <DiagnosticsPanel
        capabilities={[{ ...matchedEvidence, status: "unverified" }]}
      />,
    );
    check(
      document.querySelector(".compatibility-details")?.textContent?.includes(
        "Next step:",
      ) &&
        !document.body.textContent?.includes("Agent verification passed"),
      "missing proof lost its verification action",
    );
  } finally {
    unmount();
  }
});
Deno.test("W06 F17 Diagnostics reads current runtime proof and refreshes mounted events independently", async () => {
  const profile = {
    adapter: "llmrelay_codex", provider: "codex" as const, model: "gpt-6.2-sol",
    effort: "medium", authority: "workspace-write", session: "retained",
  };
  const hashProfile = async (value: object) => {
    const bytes = new TextEncoder().encode(JSON.stringify(value));
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  };
  // SetupProfile serializes in field order. The runtime JSON value sorts its keys.
  const setupProfileHash = await hashProfile(profile);
  const runtimeProfileHash = await hashProfile(Object.fromEntries(
    Object.keys(profile).sort().map((key) => [key, profile[key as keyof typeof profile]]),
  ));
  check(setupProfileHash !== runtimeProfileHash, "fixture profile hashes must distinguish the two writers");
  const proof = (config_hash: string, rowid = 1): AppState["capabilities"][number] & { id: string; rowid: number } => ({
    id: `capability-${config_hash}`, rowid, version: "codex-cli 0.162.1",
    provider: "codex", role: "implementer", mode: "interactive_pty",
    config_hash, status: "supported", gaps: [], checked_at: "2026-11-17T10:00:00Z",
  });
  const receipt = (profile_hash: string, capability_key: string): TripSetupState["probe_receipts"][number] => ({
    id: `receipt-${profile_hash}-${capability_key}`, profile_id: profile_hash, profile_hash, capability_key,
    provider: "codex", role: "implementer", adapter_hash: "adapter",
    authority: "workspace-write", session_mode: "retained", generation_id: "probe-generation",
    result: "success", model_evidence: "recorded-model",
    evidence: { session_mode_observed: "retained" }, created_at: "2026-11-17",
  });
  const setup: TripSetupState = {
    setup_operation_id: "selected-setup", project_id: "p1", state: "draft",
    target_inventory: {}, final_files: [], installation_source_binding_complete: false,
    installation_source_binding_reason: "pending", agents_file: {}, sessions: [], runtime_admissions: [],
    selected_profiles: [{
      role: "implementer", selection_state: "selected",
      profile,
      profile_hash: setupProfileHash, current_adapter_hash: "adapter",
    }],
    probe_receipts: [
      receipt("old-profile", "old-proof"),
      { ...receipt(setupProfileHash, "old-proof"), adapter_hash: "old-adapter" },
    ],
    created_at: "2026-11-17", updated_at: "2026-11-17",
  };
  const probe: RuntimeAdmissionState["probes"][number] = {
    role: "implementer", profile, profile_hash: runtimeProfileHash,
    project_config_revision_id: "configuration-revision", project_configuration_hash: "configuration-hash",
    adapter: "llmrelay_codex", adapter_hash: "adapter", capability_key: "runtime-proof",
    capability_id: "capability-runtime-proof", nonce: "runtime-nonce",
    state: "published", published_at: "2026-11-17T10:00:00Z",
    attempt_id: "runtime-attempt", session_id: "runtime-session", has_native_session: true,
  };
  const runtimeProof = proof(probe.capability_key, 2);
  const binding: DiagnosticsRuntimeBinding = {
    project_id: setup.project_id,
    setup_operation_id: setup.setup_operation_id,
    role: probe.role,
    profile_hash: setupProfileHash,
    runtime_profile_hash: runtimeProfileHash,
    project_config_revision_id: probe.project_config_revision_id,
    adapter_hash: probe.adapter_hash,
    capability_id: runtimeProof.id,
    capability_key: probe.capability_key,
  };
  const activated: TripSetupState = {
    ...setup, state: "activated", fixture_project_id: "fixture-project",
    installation_source_binding_complete: true,
    installation_source_binding_reason: "Exact post-preflight bytes and destination preimages are frozen",
    probe_receipts: [...setup.probe_receipts, receipt(setupProfileHash, "current-proof")],
    runtime_admissions: [{
      id: "ordinary-runtime", project_id: setup.project_id, task_id: null,
      scope_hash: "runtime-scope", state: "ready", fresh_call_count: 1, probes: [probe],
    }],
  };
  const alternative: TripSetupState = {
    ...activated,
    setup_operation_id: "alternative-setup",
    selected_profiles: [{
      ...activated.selected_profiles[0],
      profile: { ...profile, effort: "high" },
      profile_hash: "alternative-profile",
    }],
  };
  const currentCapabilities = [proof("old-proof"), runtimeProof];
  const show = (
    selected: TripSetupState,
    revision: string | null,
    capabilities = currentCapabilities,
  ) => (
    <DiagnosticsPanel
      capabilities={capabilities}
      setups={selected === alternative ? [activated, alternative] : [selected]}
      projects={[{
        ...project,
        settings: { roles: { [selected.selected_profiles[0].role]: selected.selected_profiles[0].profile } },
        trip: {
          readiness: revision ? "ready" : "setup_in_progress",
          active_config_revision_id: revision,
          setup_operation_id: selected.setup_operation_id,
          reason: "",
          detected_installation: "fixture",
        },
      }]}
      attention={[]}
    />
  );
  const eventResponses: Array<(response: Response) => void> = [];
  const bindingResponses: typeof eventResponses = [];
  globalThis.fetch = (async (url, init) => {
    if (String(url) === "/api/diagnostics/runtime-bindings") {
      check((init?.method ?? "GET") === "GET" && init?.credentials === "same-origin" &&
        new Headers(init.headers).has("x-llmrelay-protocol"),
        "runtime verification did not use the authenticated dashboard read");
      return await new Promise<Response>((resolve) => { bindingResponses.push(resolve); });
    }
    check(String(url) === "/api/diagnostics", "unexpected Diagnostics request");
    return await new Promise<Response>((resolve) => { eventResponses.push(resolve); });
  }) as typeof fetch;
  try {
    mount(show(setup, null, [proof("old-proof")]));
    await settle();
    const panel = document.querySelector(".diagnostics");
    const selectedLabel = () => [...(panel?.querySelectorAll("strong") || [])]
      .find((label) => label.parentElement?.querySelector("p")?.textContent?.startsWith("Selected profile"))
      ?.textContent;
    check(panel?.textContent?.includes("Not verified yet") &&
      panel.textContent.includes("Historical evidence · Verified"),
      "a capability for a different profile masked the selected profile");
    check(bindingResponses.length === 1, "entering Diagnostics did not read runtime proof");
    rerender(show(activated, binding.project_config_revision_id));
    await settle();
    check(eventResponses.length === 2 && document.querySelector(".diagnostics") === panel,
      "new state did not refresh the mounted diagnostic list");
    eventResponses[1](knowledgeJson({ events: [{ outcome: "current_snapshot" }] }));
    check(bindingResponses.length === 2, "newly published proof did not trigger a read");
    await settle();
    eventResponses[0](knowledgeJson({ events: [{ outcome: "old_snapshot" }] }));
    await settle();
    check(panel?.textContent?.includes("Codex · Implementer · Setup proof recorded") &&
      panel.textContent.includes("Historical evidence · Verified") &&
      !panel.textContent.includes("Not verified yet") &&
      panel.textContent.includes("current snapshot") && !panel.textContent.includes("old snapshot"),
      "exact proof did not update the selected row or a stale event response displaced current events");
    bindingResponses[1](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("· Verified") && panel?.textContent?.includes("Setup proof recorded") &&
      !panel.textContent.includes("Capability binding runtime-proof"),
      "published ordinary runtime proof was shown as historical evidence or hid the separate setup proof");

    rerender(show(structuredClone(activated), binding.project_config_revision_id, structuredClone(currentCapabilities)));
    await settle();
    check(eventResponses.length === 3 && bindingResponses.length === 2 && selectedLabel()?.includes("· Verified"),
      "refreshing only events also refreshed or invalidated the runtime proof");

    rerender(show(alternative, "alternative-revision"));
    await settle();
    check(bindingResponses.length === 3 && selectedLabel()?.includes("Not verified yet") &&
      panel?.textContent?.includes("Selected profile · gpt-6.2-sol · high"),
      "switching configurations reused the previous verification or selected the historical setup");
    bindingResponses[2](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("Not verified yet"),
      "the previous configuration's binding was accepted for the current selection");

    rerender(show(activated, binding.project_config_revision_id));
    await settle();
    check(bindingResponses.length === 4 && selectedLabel()?.includes("Setup proof recorded"),
      "returning to a configuration reused its previous result before the on-demand read");
    const superseding = { ...proof("other-runtime-proof", 3), status: "unsupported" as const };
    rerender(show(activated, binding.project_config_revision_id, [...currentCapabilities, superseding]));
    await settle();
    check(bindingResponses.length === 5, "a superseding capability did not trigger a read");
    bindingResponses[4](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("Setup proof recorded"),
      "a runtime binding superseded by a capability with a higher row ID was accepted");
    bindingResponses[3](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("Setup proof recorded") &&
      panel?.textContent?.includes("Capability binding runtime-proof"),
      "an earlier response restored superseded runtime proof");

    rerender(show(activated, binding.project_config_revision_id));
    await settle();
    check(bindingResponses.length === 6, "changing the capability winner did not refresh proof");
    bindingResponses[5](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("· Verified"), "current proof did not return after a fresh read");
    bindingResponses[0](knowledgeJson({ bindings: [] }));
    await settle();
    check(selectedLabel()?.includes("· Verified"), "a delayed empty response cleared current proof");
    rerender(show({ ...activated, runtime_admissions: [] }, binding.project_config_revision_id));
    await settle();
    check(bindingResponses.length === 7 && selectedLabel()?.includes("Setup proof recorded"),
      "changing only the admission did not invalidate runtime proof");
    bindingResponses[6](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("Setup proof recorded"),
      "a runtime binding without a matching published admission verified the role");

    rerender(show(activated, binding.project_config_revision_id));
    await settle();
    check(bindingResponses.length === 8, "restoring the admission did not fetch current proof");
    bindingResponses[7](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("· Verified"), "current proof did not verify the restored admission");
    const refocus = async () => {
      act(() => window.dispatchEvent(new window.Event("focus")));
      await settle();
    };
    await refocus();
    check(bindingResponses.length === 9 && document.querySelector(".diagnostics") === panel &&
      selectedLabel()?.includes("Setup proof recorded"),
      "returning focus with an unchanged snapshot did not immediately invalidate old proof");
    await refocus();
    check(bindingResponses.length === 10, "a second focus did not supersede the pending proof read");
    bindingResponses[9](knowledgeJson({ bindings: [] }));
    await settle();
    bindingResponses[8](knowledgeJson({ bindings: [binding] }));
    await settle();
    check(selectedLabel()?.includes("Setup proof recorded"),
      "a late pre-change response restored proof after the executable was no longer verified");

    await refocus();
    check(bindingResponses.length === 11, "returning focus did not recheck the two profile bindings");
    bindingResponses[10](knowledgeJson({ bindings: [
      { ...binding, profile_hash: runtimeProfileHash },
      { ...binding, runtime_profile_hash: setupProfileHash },
    ] }));
    await settle();
    check(selectedLabel()?.includes("Setup proof recorded"),
      "a binding with the wrong setup or runtime profile hash verified the role");

    const managerProfile = { provider: profile.provider, model: profile.model, effort: profile.effort };
    const managerSetupHash = await hashProfile(managerProfile);
    const managerRuntimeProfile = {
      adapter: "llmrelay_service_native_manager", authority: "read-only",
      effort: profile.effort, model: profile.model, provider: profile.provider, session: "retained",
    };
    const managerRuntimeHash = await hashProfile(managerRuntimeProfile);
    const managerProbe = {
      ...probe, role: "manager" as const, profile: managerRuntimeProfile, profile_hash: managerRuntimeHash,
      adapter: managerRuntimeProfile.adapter, adapter_hash: "manager-adapter",
    };
    const managerSetup: TripSetupState = {
      ...activated,
      selected_profiles: [{
        role: "manager", selection_state: "selected", profile: managerProfile,
        profile_hash: managerSetupHash, current_adapter_hash: managerProbe.adapter_hash,
      }],
      runtime_admissions: [{ ...activated.runtime_admissions[0], probes: [managerProbe] }],
    };
    const managerBinding: DiagnosticsRuntimeBinding = {
      ...binding, role: "manager", profile_hash: managerSetupHash, runtime_profile_hash: managerRuntimeHash,
      adapter_hash: managerProbe.adapter_hash,
    };
    rerender(show(managerSetup, binding.project_config_revision_id, [{ ...runtimeProof, role: "manager" }]));
    await settle();
    check(bindingResponses.length === 12, "switching to the Manager profile did not recheck proof");
    bindingResponses[11](knowledgeJson({ bindings: [managerBinding] }));
    await settle();
    check(selectedLabel()?.includes("· Verified"), "the service Manager's runtime profile did not verify");
    click("Refresh diagnostics");
    await settle();
    check(bindingResponses.length === 13 && selectedLabel()?.includes("Not verified yet"),
      "explicit Diagnostics refresh did not invalidate the Manager's proof");
    bindingResponses[12](knowledgeJson({ bindings: [{ ...managerBinding, runtime_profile_hash: managerSetupHash }] }));
    await settle();
    check(selectedLabel()?.includes("Not verified yet"),
      "Manager verification ignored the published runtime profile hash");
  } finally {
    unmount();
    for (const respond of eventResponses) respond(knowledgeJson({ events: [] }));
    for (const respond of bindingResponses) respond(knowledgeJson({ bindings: [] }));
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M7 fresh qualification stays reachable while stale exact resume is held", async () => {
  localStorage.clear();
  const priorFetch = globalThis.fetch;
  const requests: Record<string, unknown>[] = [];
  let prepareFailure: "refused" | "ambiguous" | null = null;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      if (request.action === "prepare_runtime_admission" && prepareFailure) {
        if (prepareFailure === "ambiguous") {
          throw new Error("Preparation response lost");
        }
        return new Response(JSON.stringify({ error: "Preparation refused", operation_id: request.operation_id, outcome_unknown: false }), {
          status: 409,
        });
      }
      return request.action === "prepare_runtime_admission"
        ? preparedRuntimeReceipt(request)
        : setupLaunchReceipt(request);
    }) as typeof fetch;
  const compatibility = (
    status:
      | "matched"
      | "evidence_stale"
      | "contract_changed"
      | "unknown_version"
      | "ambiguous_manifest"
      | "manifest_invalid",
  ) => ({
    status,
    observed_version: status === "evidence_stale" ? null : "codex-cli 0.155.1",
    pack_id: status === "evidence_stale" ? null : "codex",
    pack_revision: status === "evidence_stale" ? null : "1",
    contract_id: status === "evidence_stale" ? null : "codex-explorer",
    contract_revision: status === "evidence_stale" ? null : "1",
    short_hash: status === "evidence_stale" ? null : "123456789abc",
    predicate_id: status === "evidence_stale" ? null : "codex-cli-0.155.1",
    missing_evidence: status === "matched"
      ? []
      : ["exact_selected_profile_observation"],
    action: "requalify_exact_profile" as const,
    message: status === "matched"
      ? "Candidate is reviewed."
      : "Exact observation is missing.",
  });
  const probe = (role: "explorer" | "plan_reviewer") => ({
    role,
    profile: { provider: "codex" as const, model: "model", effort: "high" },
    profile_hash: `${role}-profile`,
    project_config_revision_id: `${role}-config`,
    project_configuration_hash: `${role}-configuration`,
    adapter: "llmrelay_codex",
    adapter_hash: `${role}-adapter`,
    capability_key: `${role}-capability`,
    nonce: "fixture-only",
    state: "authorized" as const,
    has_native_session: false,
  });
  const setup: TripSetupState = {
    setup_operation_id: "m7-role-scope",
    project_id: initialized.id,
    state: "activated",
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: true,
    installation_source_binding_reason: "activated",
    selected_profiles: [
      {
        role: "explorer",
        selection_state: "selected",
        profile: probe("explorer").profile,
        compatibility: compatibility("evidence_stale"),
      },
      {
        role: "plan_reviewer",
        selection_state: "selected",
        profile: probe("plan_reviewer").profile,
        compatibility: compatibility("matched"),
      },
    ],
    probe_receipts: [],
    sessions: [],
    runtime_admissions: [{
      id: "m7-admission",
      scope_hash: "m7-scope",
      state: "running",
      fresh_call_count: 2,
      probes: [probe("explorer"), probe("plan_reviewer")],
    }],
    agents_file: {},
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
  const correctionAction: ContinuationAction = {
    kind: "prepare_corrected_runtime",
    enabled: true,
    owner: "human",
    reason: "The Explorer verification failed.",
    operation: "prepare_runtime_admission",
    binding: {
      project_id: initialized.id,
      task_id: null,
      admission_id: "m7-admission",
      role: "explorer",
    },
  };
  const actionableSetup: TripSetupState = {
    ...setup,
    continuation_actions: [correctionAction],
    runtime_admissions: [
      {
        ...setup.runtime_admissions[0],
        id: "newer-correction",
        project_id: initialized.id,
        task_id: null,
        state: "ready",
        probes: [],
      },
      {
        ...setup.runtime_admissions[0],
        project_id: initialized.id,
        task_id: null,
        state: "failed",
        probes: [{ ...probe("explorer"), state: "failed" }],
      },
    ],
  };
  try {
    mount(
      <ProjectSetup
        project={initialized}
        setup={setup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      document.body.textContent?.includes("These are installation records") &&
        !document.body.textContent.includes(
          "verification again before tasks can use",
        ),
      "historical setup evidence was presented as current runtime authority",
    );
    const probeRows = [...document.querySelectorAll(".profile-list > div")];
    const explorerRow = probeRows.find((row) =>
      row.querySelector("strong")?.textContent === "Explorer"
    );
    const reviewerRow = probeRows.find((row) =>
      row.querySelector("strong")?.textContent === "Plan Reviewer"
    );
    if (
      !explorerRow?.textContent?.includes("Launch bounded probe") ||
      !reviewerRow?.textContent?.includes("Launch bounded probe")
    ) {
      throw new Error(
        `fresh stale and unaffected roles did not retain bounded launches: ${
          document.body.textContent?.slice(-1800)
        }`,
      );
    }
    const staleLaunch = [...explorerRow.querySelectorAll("button")].find((
      button,
    ) => button.textContent?.includes("Launch bounded probe"))!;
    act(() => staleLaunch.click());
    await settle();
    if (
      requests.at(-1)?.kind !== "runtime_probe_launch" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error(
        "fresh stale role launch was not routed to backend admission",
      );
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={actionableSetup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      findSelect("Runtime verification group").value === "m7-admission",
      "initial setup view hid the actionable failure behind a ready sibling",
    );
    act(() => {
      const group = findSelect("Runtime verification group");
      group.value = "newer-correction";
      group.dispatchEvent(new Event("change", { bubbles: true }));
    });
    rerender(
      <ProjectSetup
        project={initialized}
        setup={actionableSetup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      findSelect("Runtime verification group").value === "newer-correction",
      "actionable failure replaced an explicit group selection on refresh",
    );
    rerender(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setup,
          runtime_admissions: [
            actionableSetup.runtime_admissions[0],
            setup.runtime_admissions[0],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const verificationGroup = [...document.querySelectorAll("label")]
      .find((label) =>
        label.textContent?.includes("Runtime verification group")
      )
      ?.querySelector("select");
    if (!verificationGroup) {
      throw new Error("earlier runtime verification group became unreachable");
    }
    act(() => {
      verificationGroup.value = "m7-admission";
      verificationGroup.dispatchEvent(new Event("change", { bubbles: true }));
    });
    const earlierExplorer = [
      ...document.querySelectorAll(".runtime-admission .profile-list > div"),
    ]
      .find((row) => row.querySelector("strong")?.textContent === "Explorer");
    const earlierLaunch = earlierExplorer?.querySelector("button");
    if (!earlierLaunch) {
      throw new Error("earlier authorized probe was not restored");
    }
    act(() => earlierLaunch.click());
    await settle();
    if (
      requests.at(-1)?.admission_id !== "m7-admission" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error("earlier probe launch lost its exact admission binding");
    }
    const pendingClaudeExplorer = {
      ...setup.selected_profiles[0],
      profile: {
        ...probe("explorer").profile,
        provider: "claude" as const,
      },
    };
    const claudeManagerProject: Project = {
      ...initialized,
      settings: {
        ...initialized.settings,
        roles: {
          ...inheritedRoles,
          manager: {
            provider: "claude",
            model: "current-claude-model",
            effort: "high",
          },
        },
      },
    };
    const claudeExplorerProject: Project = {
      ...initialized,
      settings: {
        ...initialized.settings,
        roles: { ...inheritedRoles, explorer: pendingClaudeExplorer.profile },
      },
    };
    const correctionSetup: TripSetupState = {
      ...setup,
      continuation_actions: [correctionAction],
      selected_profiles: [pendingClaudeExplorer, setup.selected_profiles[1]],
      runtime_admissions: [
        {
          ...setup.runtime_admissions[0],
          id: "newer-correction",
          state: "ready",
          probes: [],
        },
        {
          ...setup.runtime_admissions[0],
          project_id: initialized.id,
          task_id: null,
          probes: [{ ...probe("explorer"), state: "failed" }],
        },
      ],
    };
    rerender(
      <ProjectSetup
        project={claudeManagerProject}
        setup={correctionSetup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    for (const failure of ["refused", "ambiguous"] as const) {
      prepareFailure = failure;
      click("Prepare a new verification");
      await settle();
      check(
        findSelect("Runtime verification group").value === "m7-admission",
        "failed preparation replaced the selected verification group",
      );
      check(
        document.body.textContent?.includes(
          failure === "refused"
            ? "Preparation refused"
            : "Refresh and reconcile",
        ),
        "preparation failure did not retain its actionable error",
      );
    }
    const ambiguousOperation = requests.at(-1)?.operation_id;
    prepareFailure = null;
    click("Prepare a new verification");
    await settle();
    check(
      typeof ambiguousOperation === "string" &&
        requests.at(-1)?.operation_id === ambiguousOperation &&
        requests.at(-1)?.role === "explorer" &&
        !("cmux_socket_path" in (requests.at(-1) || {})),
      "Codex correction changed uncertain identity or required a sibling's cmux path",
    );
    rerender(
      <ProjectSetup
        project={claudeManagerProject}
        setup={{
          ...correctionSetup,
          runtime_admissions: [correctionSetup.runtime_admissions[0], {
            ...setup.runtime_admissions[0],
            id: "created-group",
          }, correctionSetup.runtime_admissions[1]],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      findSelect("Runtime verification group").value === "created-group",
      "successful preparation did not select its returned entity after refreshed props",
    );
    rerender(
      <ProjectSetup
        project={claudeExplorerProject}
        setup={{
          ...setup,
          runtime_admissions: [{
            ...setup.runtime_admissions[0],
            id: "created-group",
            probes: [{ ...probe("explorer"), state: "failed" }],
          }],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const beforeClaudeCorrection = requests.length;
    click("Prepare a new verification");
    await settle();
    check(
      requests.length === beforeClaudeCorrection + 1 &&
        requests.at(-1)?.action === "prepare_runtime_admission" &&
        requests.at(-1)?.role === "explorer" &&
        !("cmux_socket_path" in (requests.at(-1) || {})),
      "Claude correction inherited the legacy denial diagnostic's cmux prerequisite",
    );
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...actionableSetup,
          continuation_actions: [
            {
              ...correctionAction,
              binding: { ...correctionAction.binding, task_id: "task" },
            },
            {
              ...correctionAction,
              binding: {
                ...correctionAction.binding,
                project_id: "other-project",
              },
            },
            { ...correctionAction, kind: "wait_for_service" },
            { ...correctionAction, enabled: false },
            {
              ...correctionAction,
              binding: { ...correctionAction.binding, admission_id: "missing" },
            },
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      findSelect("Runtime verification group").value === "newer-correction",
      "inapplicable correction actions overrode the first project verification group",
    );
    unmount();

    for (
      const status of [
        "unknown_version",
        "ambiguous_manifest",
        "manifest_invalid",
      ] as const
    ) {
      mount(
        <ProjectSetup
          project={initialized}
          setup={{
            ...setup,
            runtime_admissions: [],
            selected_profiles: [
              ...setup.selected_profiles,
              {
                role: "manager",
                selection_state: "selected",
                profile: probe("explorer").profile,
                compatibility: compatibility(status),
              },
            ],
          }}
          onChanged={noop}
          onViewSession={cmuxFixture}
        />,
      );
      const prepare = [
        ...document.querySelectorAll<HTMLButtonElement>("button"),
      ].find((button) =>
        button.textContent?.includes("Prepare exact runtime verification")
      );
      if (!prepare?.disabled) {
        throw new Error(`${status} enabled runtime preparation`);
      }
      unmount();
    }

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setup,
          runtime_admissions: [],
          selected_profiles: [
            pendingClaudeExplorer,
            setup.selected_profiles[1],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const beforeCodexGroup = requests.length;
    click("Prepare exact runtime verification");
    await settle();
    if (
      requests.length !== beforeCodexGroup + 1 ||
      requests.at(-1)?.action !== "prepare_runtime_admission" ||
      "role" in (requests.at(-1) || {})
    ) {
      throw new Error(
        "pending Claude setup selection blocked the current Codex group",
      );
    }
    check(
      !("cmux_socket_path" in (requests.at(-1) || {})),
      "Codex-only preparation required cmux",
    );
    rerender(
      <ProjectSetup
        project={claudeManagerProject}
        setup={{ ...setup, runtime_admissions: [] }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const beforeClaudeGroup = requests.length;
    click("Prepare exact runtime verification");
    await settle();
    check(
      requests.length === beforeClaudeGroup + 1 &&
        requests.at(-1)?.action === "prepare_runtime_admission" &&
        !("cmux_socket_path" in (requests.at(-1) || {})) &&
        document.body.textContent?.includes("do not attest OS confinement") &&
        !document.body.textContent.includes("Live cmux Unix socket"),
      "Claude functional preparation retained a denial-probe prerequisite or claimed confinement",
    );
    unmount();

    mount(
      <ProjectSetup
        project={claudeManagerProject}
        setup={{
          ...setup,
          runtime_admissions: [{
            ...setup.runtime_admissions[0],
            state: "ready",
            probes: setup.runtime_admissions[0].probes.map((probe) => ({
              ...probe, state: "published",
            })),
          }],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const beforeHistoricalGroup = requests.length;
    click("Prepare exact runtime verification");
    await settle();
    check(requests.length === beforeHistoricalGroup + 1 &&
      requests.at(-1)?.action === "prepare_runtime_admission" &&
      !("cmux_socket_path" in (requests.at(-1) || {})) &&
      document.body.textContent?.includes("Legacy denial diagnostics keep their original interpretation"),
      "published history hid preparation of the current functional profiles");
    check(document.querySelector(".runtime-admission")?.textContent?.includes("Legacy denial diagnostic group") &&
      !document.querySelector(".runtime-admission")?.textContent?.includes("Functional qualification"),
      "ready legacy history was relabeled as functional qualification");
    const publishedGroup = {
      ...setup.runtime_admissions[0],
      state: "ready",
      probes: setup.runtime_admissions[0].probes.map((probe) => ({
        ...probe, state: "published", qualification_contract: "functional-v2",
      })),
    };
    const showGroup = (group: RuntimeAdmissionState) => rerender(
      <ProjectSetup
        project={claudeManagerProject}
        setup={{ ...setup, runtime_admissions: [group] }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    showGroup(publishedGroup);
    check(document.querySelector(".runtime-admission")?.textContent?.includes("Functional qualification group"),
      "frozen functional probes lost their group classification");
    showGroup({ ...publishedGroup, probes: [publishedGroup.probes[0], { ...probe("plan_reviewer"), state: "published" }] });
    check(document.querySelector(".runtime-admission")?.textContent?.includes("Mixed or unknown qualification group") &&
      !document.querySelector(".runtime-admission")?.textContent?.includes("Functional qualification group") &&
      document.querySelector(".runtime-admission")?.textContent?.includes("Legacy denial diagnostic"),
      "mixed contracts were presented as one functional group");
    showGroup({ ...publishedGroup, probes: [{ ...publishedGroup.probes[0], qualification_contract: null }] });
    check(document.querySelector(".runtime-admission")?.textContent?.includes("Unknown qualification contract") &&
      !document.querySelector(".runtime-admission")?.textContent?.includes("Functional qualification group") &&
      !document.querySelector(".runtime-admission")?.textContent?.includes("Legacy denial diagnostic"),
      "an explicit unknown discriminator inherited functional or legacy interpretation");
    unmount();

    const retainedProbe = {
      ...probe("explorer"),
      state: "running" as const,
      session_id: "retained-explorer",
      session_status: "exited",
      has_native_session: true,
    };
    const retainedSetup = {
      ...setup,
      runtime_admissions: [{
        ...setup.runtime_admissions[0],
        probes: [retainedProbe, probe("plan_reviewer")],
      }],
    };
    mount(
      <ProjectSetup
        project={initialized}
        setup={retainedSetup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Resume same native session");
    await settle();
    if (
      requests.at(-1)?.kind !== "runtime_probe_resume" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error(
        "first runtime qualification could not resume to produce its missing proof",
      );
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...retainedSetup,
          selected_profiles: [
            {
              ...setup.selected_profiles[0],
              compatibility: {
                ...compatibility("evidence_stale"),
                observed_version: "codex-cli 0.155.1",
                missing_evidence: ["executable_identity_changed"],
              },
            },
            setup.selected_profiles[1],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const staleRow = [...document.querySelectorAll(".profile-list > div")].find(
      (row) => row.querySelector("strong")?.textContent === "Explorer",
    );
    if (staleRow?.textContent?.includes("Resume same native session")) {
      throw new Error("stale runtime binding exposed exact native resume");
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...retainedSetup,
          selected_profiles: [
            {
              ...setup.selected_profiles[0],
              compatibility: compatibility("matched"),
            },
            setup.selected_profiles[1],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const matchedRow = [...document.querySelectorAll(".profile-list > div")]
      .find((row) => row.querySelector("strong")?.textContent === "Explorer");
    const resume = [...matchedRow?.querySelectorAll("button") || []].find((
      button,
    ) => button.textContent?.includes("Resume same native session"));
    if (!resume) throw new Error("matched role lost exact runtime resume");
    act(() => resume.click());
    await settle();
    if (
      requests.at(-1)?.kind !== "runtime_probe_resume" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error("matched exact resume did not retain its role binding");
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...retainedSetup,
          selected_profiles: [
            {
              ...setup.selected_profiles[0],
              compatibility: compatibility("contract_changed"),
            },
            setup.selected_profiles[1],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const changedRow = [...document.querySelectorAll(".profile-list > div")]
      .find((row) => row.querySelector("strong")?.textContent === "Explorer");
    if (changedRow?.textContent?.includes("Resume same native session")) {
      throw new Error("changed contract exposed exact native resume");
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...retainedSetup,
          runtime_admissions: [],
          selected_profiles: [
            {
              ...setup.selected_profiles[0],
              compatibility: compatibility("contract_changed"),
            },
            setup.selected_profiles[1],
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Prepare exact runtime verification");
    await settle();
    if (requests.at(-1)?.action !== "prepare_runtime_admission") {
      throw new Error(
        "changed contract could not request fresh backend admission",
      );
    }
  } finally {
    unmount();
    globalThis.fetch = priorFetch;
  }
});
Deno.test("M7 fresh Codex discovery and stale probe retry preserve exact resume hold", async () => {
  localStorage.clear();
  const priorFetch = globalThis.fetch;
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      return setupLaunchReceipt(request);
    }) as typeof fetch;
  const profile = {
    provider: "codex" as const,
    model: "gpt-6-sol",
    effort: "medium",
  };
  const compatibility = {
    status: "evidence_stale" as const,
    observed_version: null,
    pack_id: null,
    pack_revision: null,
    contract_id: null,
    contract_revision: null,
    short_hash: null,
    predicate_id: null,
    missing_evidence: ["exact_selected_profile_observation"],
    action: "requalify_exact_profile" as const,
    message:
      "No exact compatibility observation is recorded for this selected profile.",
  };
  const setup: TripSetupState = {
    setup_operation_id: "fresh-codex",
    project_id: initialized.id,
    state: "discovery",
    discovery_attempt_id: "discovery-attempt",
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: false,
    installation_source_binding_reason: "discovery",
    selected_profiles: [{
      role: "manager",
      selection_state: "selected",
      profile,
      compatibility,
    }],
    probe_receipts: [],
    sessions: [],
    runtime_admissions: [],
    agents_file: {},
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  };
  const session: TripSetupState["sessions"][number] = {
    id: "stale-probe-session",
    attempt_id: "probe-attempt",
    role: "explorer",
    provider: "codex",
    generation: 1,
    lane_id: "probe-lane",
    status: "exited",
    launch_state: "started",
    readiness: "idle_candidate",
    capture_state: "complete",
    has_native_session: true,
    resume_count: 0,
    updated_at: "2026-01-01T00:00:00Z",
  };
  try {
    mount(
      <ProjectSetup
        project={initialized}
        setup={setup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Launch manager discovery");
    await settle();
    if (
      requests.at(-1)?.kind !== "trip_setup_dispatch" ||
      requests.at(-1)?.attempt_id !== "discovery-attempt" ||
      requests.at(-1)?.role !== "manager"
    ) {
      throw new Error(
        "fresh Codex manager discovery did not reach its exact backend route",
      );
    }
    unmount();

    const probing: TripSetupState = {
      ...setup,
      state: "probing",
      probe_attempt_id: "probe-attempt",
      selected_profiles: [{
        role: "explorer",
        selection_state: "selected",
        profile,
        compatibility,
      }],
    };
    mount(
      <ProjectSetup
        project={initialized}
        setup={probing}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Agents");
    const explorer = [...document.querySelectorAll(".setup-invocation")].find((
      row,
    ) => row.querySelector("strong")?.textContent === "Explorer");
    const firstProbe = [...explorer?.querySelectorAll("button") || []].find((
      button,
    ) => button.textContent?.includes("Launch bounded probe"));
    if (!firstProbe) {
      throw new Error(
        `fresh delegated Codex probe was hidden without a receipt: ${
          document.body.textContent?.slice(-1800)
        }`,
      );
    }
    act(() => firstProbe.click());
    await settle();
    if (
      requests.at(-1)?.kind !== "trip_setup_dispatch" ||
      requests.at(-1)?.attempt_id !== "probe-attempt" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error(
        "first delegated probe did not retain exact role routing",
      );
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{ ...probing, sessions: [session] }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Agents");
    click("Resume the stopped session");
    await settle();
    if (
      requests.at(-1)?.kind !== "role_resume" ||
      requests.at(-1)?.session_id !== session.id
    ) {
      throw new Error(
        "first setup probe could not resume to produce its missing qualification receipt",
      );
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setup,
          sessions: [{
            ...session,
            id: "discovery-session",
            attempt_id: "discovery-attempt",
            role: "manager",
          }],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Discover");
    click("Resume the stopped session");
    await settle();
    if (
      requests.at(-1)?.kind !== "role_resume" ||
      requests.at(-1)?.session_id !== "discovery-session"
    ) {
      throw new Error(
        "first discovery turn could not resume before its qualification receipt exists",
      );
    }
    unmount();

    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...probing,
          sessions: [session],
          selected_profiles: [{
            ...probing.selected_profiles[0],
            compatibility: {
              ...compatibility,
              observed_version: "codex-cli 0.155.1",
              missing_evidence: ["current_executable"],
            },
          }],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    click("Agents");
    const staleRow = [...document.querySelectorAll(".setup-invocation")].find((
      row,
    ) => row.querySelector("strong")?.textContent === "Explorer");
    if (
      !staleRow?.textContent?.includes("Launch exact-profile retry") ||
      staleRow.textContent.includes("Resume the stopped session")
    ) {
      throw new Error(
        "stale probe did not offer fresh retry while holding exact resume",
      );
    }
    const retry = [...staleRow.querySelectorAll("button")].find((button) =>
      button.textContent?.includes("Launch exact-profile retry")
    )!;
    act(() => retry.click());
    await settle();
    if (
      requests.at(-1)?.kind !== "trip_setup_dispatch" ||
      requests.at(-1)?.attempt_id !== "probe-attempt" ||
      requests.at(-1)?.role !== "explorer"
    ) {
      throw new Error(
        "stale retry did not route the selected profile to backend validation",
      );
    }
  } finally {
    unmount();
    globalThis.fetch = priorFetch;
  }
});
const noop = () => {};
const encodedBytes = (bytes: Uint8Array) => {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
};
const persistentSurface = (
  id = "00000000-0000-0000-0000-000000000041",
  overrides: Partial<CmuxSessionSurface> = {},
): CmuxSessionSurface => ({
  id,
  task_workspace_id: "00000000-0000-0000-0000-000000000001",
  workspace_id: "00000000-0000-0000-0000-000000000002",
  surface_id: "00000000-0000-0000-0000-000000000003",
  binding_revision: 1,
  surface_state: "open",
  attachment_state: "live",
  desired_input_state: "view_only",
  actual_input_state: "view_only",
  control_revision: 0,
  applied_revision: 0,
  updated_at: "now",
  ...overrides,
});
const cmuxFixture = async (_sessionId = ""): Promise<CmuxViewOutcome> => ({
  state: "recorded_output" as const,
  message: "fixture recorded output only",
  retry_available: false,
});

function setupReceipt(
  request: Record<string, unknown>,
  entityKind: string,
  entityId: unknown,
  state: string,
  version: unknown,
  detail: Record<string, unknown>,
) {
  return new Response(JSON.stringify({ result: {
    operation_id: request.operation_id,
    entity_kind: entityKind,
    entity_id: entityId,
    state,
    version,
    detail,
  } }));
}

function preparedRuntimeReceipt(request: Record<string, unknown>) {
  return setupReceipt(request, "runtime_admission", "created-group", "ready", null, {
    admission_id: "created-group",
  });
}

function setupLaunchReceipt(request: Record<string, unknown>) {
  const resume = ["role_resume", "runtime_probe_resume"].includes(String(request.kind));
  return new Response(JSON.stringify({ result: {
    operation_id: request.operation_id,
    ...(request.kind === "runtime_probe_launch" || request.kind === "runtime_probe_resume"
      ? { admission_id: request.admission_id }
      : {}),
    task_id: "setup-validation-task",
    attempt_id: request.attempt_id ?? "setup-fixture-attempt",
    session_id: request.session_id ?? "setup-fixture-session",
    role_generation_id: "setup-fixture-generation",
    status: resume ? "running_resumed_unverified" : "running",
    launch: { provider: "codex", role: request.role ?? "explorer", model: "setup-model" },
    process: {
      pid: 42,
      process_group_id: 42,
      native_start_marker: "process-start",
      observed_started_at: "2026-01-01T00:00:00Z",
    },
  } }));
}

const project: Project = {
  id: "p1",
  display_name: "Fixture",
  repository_path: "/tmp/fixture",
  repository_identity: "/tmp/fixture/.git",
  base_revision: "abc",
  queue_paused: false,
  version: 1,
  settings: {},
};

Deno.test("report reminders settings preserve all keys and refresh after save", async () => {
  const requests: Record<string, unknown>[] = [];
  const originalSettings = {
    roles: { manager: { model: "fixture" } },
    trip_config_revision_id: "config-1",
    custom: { keep: true },
  };
  let current: Project = {
    ...project,
    settings: originalSettings,
  };
  let stale = false;
  let refreshes = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (stale) {
        return new Response(
          JSON.stringify({ error: "project version is stale" }),
          { status: 409 },
        );
      }
      return new Response(
        JSON.stringify({ result: { state: "settings_updated" } }),
        { status: 200 },
      );
    }) as typeof fetch;
  const refreshed = () => {
    refreshes += 1;
    current = {
      ...current,
      version: current.version + 1,
      settings: requests.at(-1)!.settings as Record<string, unknown>,
    };
    rerender(<ProjectSettings project={current} onChanged={refreshed} />);
  };
  try {
    mount(<ProjectSettings project={current} onChanged={refreshed} />);
    const checkbox = () =>
      [...document.querySelectorAll<HTMLLabelElement>("label")]
        .find((label) =>
          label.textContent?.includes("Remind agents to submit reports")
        )!
        .querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    check(!checkbox().checked, "reminders did not default off");
    check(
      document.body.textContent?.includes("provider quota"),
      "quota cost missing",
    );
    check(
      document.body.textContent?.includes("two reminder reservations"),
      "lifetime cap missing",
    );
    check(
      document.body.textContent?.includes(
        "already written cannot be retracted",
      ),
      "disable boundary missing",
    );
    await act(async () => checkbox().click());
    await click("Save report reminders");
    await settle();
    check(
      requests.length === 1 && requests[0].kind === "update_project_settings",
      "wrong save route",
    );
    check(
      requests[0].expected_version === 1 && requests[0].project_id === "p1",
      "save lost project version",
    );
    const settings = requests[0].settings as Record<string, unknown>;
    check(settings.role_report_reminders === true, "enabled value missing");
    check(
      JSON.stringify(settings.roles) === JSON.stringify(originalSettings.roles),
      "role settings lost",
    );
    check(
      settings.trip_config_revision_id === "config-1" &&
        JSON.stringify(settings.custom) === '{"keep":true}',
      "unrelated keys lost",
    );
    check(
      refreshes === 1 && checkbox().checked,
      "saved settings did not refresh",
    );
    stale = true;
    await act(async () => checkbox().click());
    await click("Save report reminders");
    await settle();
    check(
      requests.length === 2 && requests[1].expected_version === 2,
      "refreshed version not used",
    );
    check(
      refreshes === 1 && current.settings.role_report_reminders === true,
      "stale save changed current settings",
    );
    check(
      document.body.textContent?.includes("Refresh"),
      "stale failure has no recovery step",
    );
    const details = [...document.querySelectorAll("details")].find((item) =>
      item.textContent?.includes("project version is stale")
    );
    check(details && !details.open, "diagnostics were not collapsed");
    current = {
      ...current,
      version: 3,
      settings: { ...current.settings, role_report_reminders: false },
    };
    rerender(<ProjectSettings project={current} onChanged={refreshed} />);
    check(
      !checkbox().checked,
      "new project snapshot did not refresh the toggle",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});
const inheritedRoles = Object.fromEntries(
  ROLES.map((role) => [
    role,
    { provider: "codex", model: "gpt-5.6-sol", effort: "high" },
  ]),
);
const initialized: Project = {
  ...project,
  settings: { roles: inheritedRoles },
  trip: {
    readiness: "ready",
    reason: "Fixture has an activated TRIP configuration",
    detected_installation: "compatible",
  },
};
Deno.test("setup migration review follows installation kind rather than path inventory", async () => {
  const profile = (
    authority: TripSetupProfile["authority"],
    session: TripSetupProfile["session"],
  ): TripSetupProfile => ({
    adapter: "llmrelay_codex",
    provider: "codex",
    model: "gpt-6.1-sol",
    effort: "xhigh",
    authority,
    session,
  });
  const configuration = {
    project_name: "Fixture",
    guidance: ["AGENTS.md"],
    documentation: { no_change_text: "No documentation changes required." },
    verification: { focused: [], broad: [], cleanup: [] },
    testing: { coverage: "moderate" },
    observability: { cmux: "off" },
    roles: Object.fromEntries(
      ROLES.filter((role) => role !== "manager").map((
        role,
      ) => [role, { profile: role }]),
    ),
    profiles: {
      explorer: profile("read-only", "retained"),
      plan_reviewer: profile("read-only", "retained"),
      implementer: profile("workspace-write", "retained"),
      code_reviewer: profile("read-only", "retained"),
      final_verifier: profile("read-only", "fresh"),
    },
  };
  const setup: TripSetupState = {
    setup_operation_id: "migration-kind",
    project_id: "p1",
    state: "draft",
    selected_profiles: [{
      role: "manager",
      selection_state: "selected",
      profile: { provider: "codex", model: "gpt-6.1-sol", effort: "xhigh" },
    }],
    probe_receipts: [{
      id: "manager-proof",
      profile_id: "manager",
      profile_hash: "hash",
      provider: "codex",
      role: "manager",
      authority: "read-only",
      session_mode: "retained",
      generation_id: "generation",
      result: "pass",
      model_evidence: "observed",
      evidence: {},
      created_at: "",
    }],
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: false,
    installation_source_binding_reason: "draft",
    sessions: [],
    runtime_admissions: [],
    agents_file: { content: "Project guidance" },
    created_at: "",
    updated_at: "",
  };
  const observed = (kind: string): Project => ({
    ...initialized,
    trip: {
      ...initialized.trip!,
      detected: {
        kind,
        observation_hash: "observation",
        partial_paths: [".agents/trip-explorer"],
        configuration,
      },
    },
  });
  const requests: Array<
    {
      operation_id: string;
      proposal: {
        canonical_migration?: {
          observed_kind: string;
          observation_hash: string;
          resolutions: Record<string, string>;
        };
      };
    }
  > = [];
  let loseProposalResponse = false;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      if (loseProposalResponse) return new Response("{");
      return setupReceipt(request, "trip_setup", request.setup_operation_id, "draft_saved",
        request.expected_project_version, { proposal_hash: "draft-hash" });
    }) as typeof fetch;
  try {
    for (const kind of ["compatible", "absent", "partial", "conflicting"]) {
      localStorage.clear();
      mount(
        <ProjectSetup
          project={observed(kind)}
          setup={setup}
          onChanged={noop}
          onViewSession={cmuxFixture}
        />,
      );
      const review = [...document.querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent?.includes("Review changes"));
      check(!!review, "review stage missing");
      act(() => review!.click());
      const save = [...document.querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent === "Save setup proposal");
      check(!!save, "save control missing");
      if (kind === "compatible" || kind === "absent") {
        check(
          !save!.disabled,
          `${kind} inventory incorrectly requires migration resolution: ${
            save!.title
          }`,
        );
        check(
          !document.body.textContent?.includes(
            "Existing customization preservation",
          ),
          "informational paths rendered as conflicts",
        );
      } else {
        check(
          save!.disabled,
          "genuine migration did not require preservation resolution",
        );
        const resolution = [
          ...document.querySelectorAll<HTMLSelectElement>("select"),
        ].find((select) =>
          [...select.options].some((option) => option.value === "use_pinned")
        );
        check(!!resolution, "migration resolution missing");
        act(() => {
          resolution!.value = "use_pinned";
          resolution!.dispatchEvent(new Event("change", { bubbles: true }));
        });
      }
      click("Save setup proposal");
      await settle();
      const migration = requests.at(-1)?.proposal.canonical_migration;
      if (kind === "compatible" || kind === "absent") {
        check(
          migration === undefined,
          "compatible/absent proposal contains migration authority",
        );
      } else {
        check(
          migration?.observed_kind === kind &&
            migration.observation_hash === "observation" &&
            migration.resolutions["partial:.agents/trip-explorer"] ===
              "use_pinned",
          "migration lost exact observation or resolution",
        );
      }
      unmount();
    }
    localStorage.clear();
    const renderCompatible = () => <ProjectSetup project={observed("compatible")}
      setup={setup} onChanged={noop} onViewSession={cmuxFixture} />;
    const key = "llmrelay.trip.operations.p1";
    const beforeFailedSave = requests.length;
    mount(renderCompatible());
    field("Project name", "Original proposal");
    click("Review changes");
    loseProposalResponse = true;
    click("Save setup proposal"); await settle();
    const saved = localStorage.getItem(key);
    const original = requests.at(-1);
    check(!!original && requests.length === beforeFailedSave + 1 &&
      saved?.includes(original.operation_id) && saved.includes("Original proposal"),
    "malformed save success did not preserve the original proposal");
    click("Project settings");
    field("Project name", "Edited proposal");
    click("Review changes");
    click("Save setup proposal"); await settle();
    check(requests.length === beforeFailedSave + 1 && localStorage.getItem(key) === saved,
      "editing the proposal replaced or dispatched over the unresolved save");
    mount(renderCompatible());
    loseProposalResponse = false;
    click("Recover saved setup proposal"); await settle();
    check(requests.length === beforeFailedSave + 2 &&
      JSON.stringify(requests.at(-1)) === JSON.stringify(original) && localStorage.getItem(key) === "[]",
      "recovering the original proposal changed its operation or body");
    click("Project settings");
    check(findField("Project name").value === "Edited proposal", "recovering the earlier proposal erased local edits");
    click("Review changes");
    click("Save setup proposal"); await settle();
    check(requests.length === beforeFailedSave + 3 &&
      requests.at(-1)?.operation_id !== original?.operation_id &&
      JSON.stringify(requests.at(-1)?.proposal).includes("Edited proposal"),
      "settling the original proposal did not allow a new save for the edited proposal");
    unmount();
    localStorage.clear();
    mount(
      <ProjectSetup
        project={observed("compatible")}
        setup={setup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    field("Project name", "Preserved edited name");
    const review = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.includes("Review changes"));
    act(() => review!.click());
    rerender(
      <ProjectSetup
        project={observed("partial")}
        setup={setup}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const save = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Save setup proposal");
    check(
      save?.disabled,
      "changed observation retained compatible-installation save authority",
    );
    const settings = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) =>
        button.textContent?.includes("2") &&
        button.textContent.includes("Project settings")
      );
    act(() => settings!.click());
    check(
      findField("Project name").value === "Preserved edited name",
      "observation refresh discarded edited settings",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});
const task: Task = {
  id: "AJ-1",
  project_id: "p1",
  title: "Existing",
  description: "",
  acceptance_criteria: ["works"],
  priority: 0,
  manual_order: 0,
  lifecycle: "in_progress",
  attention: "none",
  version: 7,
  archived: false,
  can_archive: false,
  permission_waiting: false,
  role_overrides: {},
  dependencies: [],
  active_attempt: {
    id: "a1",
    phase: "implementation",
    status: "running",
    base_revision: "abc",
  },
  role_settings: [],
  reviews: [],
  snapshots: [],
  review_budgets: [],
  legacy: {},
};
let root: Root | undefined;

function mount(node: ReactNode) {
  unmount();
  document.body.innerHTML = '<div id="root"></div>';
  const mounted = createRoot(document.getElementById("root")!);
  root = mounted;
  act(() => mounted.render(node));
}
function rerender(node: ReactNode) {
  if (!root) throw new Error("no root to rerender");
  act(() => root!.render(node));
}
function unmount() {
  if (!root) return;
  const mounted = root;
  root = undefined;
  act(() => mounted.unmount());
}
function SettleJournalBeforeSubscription(
  { storage, storageKey, saved, pendingControl }: {
    storage: Pick<Storage, "getItem" | "removeItem">;
    storageKey: string;
    saved: string;
    pendingControl: string;
  },
) {
  useLayoutEffect(() => {
    // The replacement panel has rendered the saved request. Publish its
    // settlement at the browser boundary before passive effects subscribe.
    check(document.body.textContent?.includes(pendingControl) && storage.getItem(storageKey) === saved,
      "the replacement panel did not initially see the saved request");
    storage.removeItem(storageKey);
    // The installed browser global exposes the DOM CustomEvent's string detail type.
    const browserWindow = globalThis.window;
    browserWindow.dispatchEvent(
      new browserWindow.CustomEvent(recoveryJournalChanged, { detail: storageKey }),
    );
  }, [storage, storageKey, saved, pendingControl]);
  return null;
}
function change(
  element: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement,
  value: string,
) {
  const setter = Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(element),
    "value",
  )?.set;
  act(() => {
    setter?.call(element, value);
    element.dispatchEvent(new Event("input", { bubbles: true }));
    element.dispatchEvent(new Event("change", { bubbles: true }));
  });
}
function findField(label: string, within: ParentNode = document) {
  const owner = [...within.querySelectorAll("label")].find((item) =>
    item.textContent?.startsWith(label)
  );
  const element = owner?.querySelector<HTMLInputElement | HTMLTextAreaElement>(
    "input, textarea",
  ) ?? [...within.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>(
    "input, textarea",
  )].find((item) => item.getAttribute("aria-label") === label);
  if (!element) throw new Error(`field not found: ${label}`);
  return element;
}
function field(label: string, value: string) {
  const element = findField(label);
  change(element, value);
  return element;
}
function findSelect(label: string) {
  const owner = [...document.querySelectorAll("label")].find((item) =>
    item.textContent?.startsWith(label)
  );
  const element = owner?.querySelector<HTMLSelectElement>("select");
  if (!element) throw new Error(`select not found: ${label}`);
  return element;
}
function click(text: string, within: ParentNode = document) {
  const button = [...within.querySelectorAll("button")].find((value) =>
    value.textContent?.includes(text)
  ) as HTMLButtonElement;
  if (!button) {
    throw new Error(
      `button not found: ${text}; available: ${
        [...document.querySelectorAll("button")].map((value) =>
          value.textContent
        ).join(" | ")
      }`,
    );
  }
  act(() => button.click());
}
async function settle() {
  await act(async () => await new Promise((resolve) => setTimeout(resolve, 0)));
}
function assertLiveCmuxLossFence() {
  if (
    [...document.querySelectorAll<HTMLButtonElement>("button")].some((button) =>
      /View output|Take control|Release control|Discard unknown/
        .test(
          button.textContent || "",
        ) && !button.disabled
    ) ||
    !document.body.textContent?.includes(
      "fixture validated cmux loss observation",
    ) ||
    !document.body.textContent.includes("previous terminal connection to close")
  ) throw new Error("stale cmux result replaced durable live-loss retirement");
}
async function verifyDeferredCmuxView(
  card: (
    surface: CmuxSessionSurface,
    onView: (sessionId: string) => Promise<CmuxViewOutcome>,
  ) => ReactNode,
  open: CmuxSessionSurface,
  lostLive: CmuxSessionSurface,
  assertLost = () => {},
  localSurface = open,
) {
  let resolveView!: (outcome: CmuxViewOutcome) => void;
  const pendingView = new Promise<CmuxViewOutcome>((resolve) =>
    resolveView = resolve
  );
  const onView = () => pendingView;
  mount(card(open, onView));
  click("View output");
  rerender(card(lostLive, onView));
  await settle();
  resolveView({
    state: "view_only",
    message: "stale open response",
    retry_available: true,
    surface: localSurface,
  });
  await settle();
  assertLost();
  assertLiveCmuxLossFence();
}

Deno.test("T14 New task inherits roles, submits explicit overrides, and retains failed draft", async () => {
  const requests: Record<string, unknown>[] = [];
  const provider = "claude" as const;
  const roleOverride = { provider, model: "fable", effort: "medium" };
  let fail = true;
  localStorage.clear();
  localStorage.setItem(
    "agenticjira.new-task",
    JSON.stringify({
      project_id: "",
      title: "Preserve this draft",
      description: "Keep this text",
      criteria: "first\nsecond",
      roles: {},
    }),
  );
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return fail
        ? new Response(JSON.stringify({ error: "base revision changed" }), {
          status: 409,
        })
        : new Response(JSON.stringify({ result: { state: "ready" } }));
    }) as typeof fetch;
  try {
    mount(
      <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />,
    );
    if (findSelect("Project").value !== "") {
      throw new Error("restored blank project was visually retargeted");
    }
    click("Save draft");
    await settle();
    if (
      requests.length !== 0 ||
      !document.body.textContent?.includes("Choose a project")
    ) {
      throw new Error("blank project submitted or lacked a visible reason");
    }
    unmount();

    localStorage.setItem(
      "agenticjira.new-task",
      JSON.stringify({
        project_id: "removed-project",
        title: "Preserve this draft",
        description: "Keep this text",
        criteria: "first\nsecond",
        roles: { implementer: roleOverride },
        roleOverrides: { implementer: true },
      }),
    );
    mount(
      <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />,
    );
    const projectSelect = findSelect("Project");
    if (
      projectSelect.value !== "removed-project" ||
      !projectSelect.selectedOptions[0]?.textContent?.includes(
        "Choose an available project",
      )
    ) throw new Error("stale project selection was hidden or retargeted");
    click("Save draft");
    await settle();
    if (requests.length !== 0) throw new Error("stale project was submitted");

    change(projectSelect, "p1");
    click("Save draft");
    await settle();
    if (
      (document.body.textContent?.match(/Inherited:/g) || []).length !== 5 ||
      !document.body.textContent?.includes("Your draft is still here") ||
      findField("Title").value !== "Preserve this draft"
    ) throw new Error("failed submission lost the draft or inherited roles");
    if (
      requests.at(-1)?.kind !== "create_task" ||
      requests.at(-1)?.ready !== false ||
      requests.at(-1)?.project_id !== "p1" ||
      requests.at(-1)?.title !== "Preserve this draft" ||
      JSON.stringify(requests.at(-1)?.acceptance_criteria) !==
        JSON.stringify(["first", "second"]) ||
      JSON.stringify(requests.at(-1)?.role_overrides) !==
        JSON.stringify({ implementer: roleOverride })
    ) throw new Error("repaired draft command did not preserve exact fields");
    const rejectedCreateOperation = requests.at(-1)?.operation_id;
    check(
      localStorage.getItem("agenticjira.new-task.operation") === null,
      "definitively rejected create retained its own operation record",
    );
    fail = false;
    if (
      !document.querySelector<HTMLButtonElement>(".primary")!.disabled ||
      !document.body.textContent?.includes("differs from the project default")
    ) throw new Error("unpreflighted override was presented as Ready");
    click("Save draft");
    await settle();
    if (
      requests.at(-1)?.kind !== "create_task" ||
      requests.at(-1)?.ready !== false ||
      requests.at(-1)?.operation_id === rejectedCreateOperation ||
      JSON.stringify(requests.at(-1)?.role_overrides) !==
        JSON.stringify({ implementer: roleOverride })
    ) {
      throw new Error(
        "definitively rejected create did not retain the draft with a fresh identity",
      );
    }
    check(
      localStorage.getItem("agenticjira.new-task") === null &&
        localStorage.getItem("agenticjira.new-task.operation") === null,
      "successful create retained its own draft or operation record",
    );

    unmount();
    localStorage.removeItem("agenticjira.new-task");
    mount(
      <TaskForm projects={[project]} onSaved={noop} onClose={noop} />,
    );
    field("Title", "Uninitialized draft");
    const ready = document.querySelector<HTMLButtonElement>(".primary")!;
    click("Save draft");
    await settle();
    if (
      !ready.disabled || requests.at(-1)?.ready !== false ||
      requests.at(-1)?.title !== "Uninitialized draft"
    ) throw new Error("uninitialized project did not allow only a draft");

    unmount();
    const editing = {
      ...task,
      role_overrides: { implementer: roleOverride },
    };
    mount(
      <TaskForm
        projects={[initialized]}
        editing={editing}
        onSaved={noop}
        onClose={noop}
      />,
    );
    field("Title", "Edited without role mutation");
    click("Save changes");
    await settle();
    if (
      requests.at(-1)?.kind !== "update_task" ||
      requests.at(-1)?.role_overrides !== null
    ) throw new Error("task edit attempted to replace role settings");

    unmount();
    localStorage.removeItem("agenticjira.new-task");
    const otherProject = { ...initialized, id: "p-other" };
    mount(
      <TaskForm
        projects={[otherProject, initialized]}
        selectedProjectId="p1"
        onSaved={noop}
        onClose={noop}
      />,
    );
    if (findSelect("Project").value !== "p1") {
      throw new Error("fresh task ignored the explicitly selected project");
    }
    field("Title", "Fresh selected project task");
    click("Save draft");
    await settle();
    if (
      requests.at(-1)?.project_id !== "p1" ||
      requests.at(-1)?.title !== "Fresh selected project task"
    ) {
      throw new Error(
        "fresh task did not submit the selected project or title",
      );
    }
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

for (
  const scenario of ["create success", "edit success", "create refusal"] as const
) {
  Deno.test(`TaskForm older ${scenario} preserves newer draft and operation storage`, async () => {
    localStorage.clear();
    const editing = scenario === "edit success" ? task : undefined;
    const refused = scenario === "create refusal";
    const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
    const requests: Record<string, unknown>[] = [];
    const responses: Array<(response: Response) => void> = [];
    let saved = 0;
    globalThis.fetch = (async (
      _input: string | URL | Request,
      init?: RequestInit,
    ) => {
      requests.push(JSON.parse(String(init?.body)));
      return await new Promise<Response>((resolve) => responses.push(resolve));
    }) as typeof fetch;
    const form = () => (
      <TaskForm
        projects={[initialized]}
        editing={editing}
        onSaved={() => saved++}
        onClose={noop}
      />
    );
    try {
      mount(form());
      field("Title", "Older submitted draft");
      click(editing ? "Save changes" : "Save draft");
      await settle();
      check(
        requests.length === 1 && responses.length === 1 && saved === 0 &&
          requests[0].kind === (editing ? "update_task" : "create_task") &&
          requests[0].title === "Older submitted draft",
        "the older save did not remain pending with its submitted fields",
      );
      const { operation_id: submittedId, ...submittedBody } = requests[0];
      check(
        localStorage.getItem(`${key}.operation`) === JSON.stringify({
          body: JSON.stringify(submittedBody),
          id: submittedId,
        }),
        "the pending save did not persist its exact operation",
      );
      const submittedDraft = JSON.parse(localStorage.getItem(key)!) as Record<
        string,
        unknown
      >;
      const newerTitle = "Newer draft from another dashboard";
      const newerDraft = JSON.stringify({ ...submittedDraft, title: newerTitle });
      const newerOperation = JSON.stringify({
        body: JSON.stringify({ ...submittedBody, title: newerTitle }),
        id: "newer-dashboard-operation",
      });
      localStorage.setItem(key, newerDraft);
      localStorage.setItem(`${key}.operation`, newerOperation);
      responses[0](
        refused
          ? new Response(JSON.stringify({ error: "base revision changed" }), {
            status: 409,
          })
          : new Response(JSON.stringify({ result: { state: "saved" } })),
      );
      await settle();
      check(
        saved === (refused ? 0 : 1) && requests.length === 1 &&
          (!refused ||
            document.body.textContent?.includes("Your draft is still here")),
        "the older save did not settle with the expected success or refusal",
      );
      check(
        localStorage.getItem(key) === newerDraft &&
          localStorage.getItem(`${key}.operation`) === newerOperation,
        `older ${scenario} erased newer draft or operation storage`,
      );
      unmount();
      mount(form());
      check(
        findField("Title").value === newerTitle &&
          (!!editing ||
            document.body.textContent?.includes("Retry exact unresolved create")) &&
          requests.length === 1,
        "remount lost the newer draft or its unresolved create, or replayed it automatically",
      );
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (
  const scenario of [
    "edited draft",
    "newer storage on success",
    "newer storage on refusal",
  ] as const
) {
  Deno.test(`A09 unresolved task create blocks edited intent and reloads its exact reconciliation (${scenario})`, async () => {
    localStorage.clear();
    const refused = scenario === "newer storage on refusal";
    const requests: Record<string, unknown>[] = [];
    const responses: Array<(response: Response) => void> = [];
    const committedOperations = new Set<string>();
    let committedCreates = 0;
    let saved = 0;
    globalThis.fetch = (async (
      _input: string | URL | Request,
      init?: RequestInit,
    ) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      const operation = String(body.operation_id);
      if (!refused && !committedOperations.has(operation)) {
        committedOperations.add(operation);
        committedCreates++;
      }
      if (requests.length === 1) {
        throw new ApiError(
          refused ? "task response was lost" : "task committed but its response was lost",
          0,
          operation,
          true,
        );
      }
      return await new Promise<Response>((resolve) => responses.push(resolve));
    }) as typeof fetch;
    const form = () => (
      <TaskForm
        projects={[initialized]}
        onSaved={() => saved++}
        onClose={noop}
      />
    );
    try {
      mount(form());
      field("Title", "Original unresolved task");
      click("Save draft");
      await settle();
      const original = requests[0];
      check(
        original?.kind === "create_task" && original.ready === false &&
          document.body.textContent?.includes("may already be committed") &&
          localStorage.getItem("agenticjira.new-task.operation")?.includes(
            String(original.operation_id),
          ),
        "ambiguous task create did not retain its exact persisted request",
      );

      const { operation_id: originalId, ...originalBody } = original;
      field("Title", "Edited after response loss");
      await settle();
      unmount();
      mount(form());
      check(
        findField("Title").value === "Edited after response loss" &&
          document.body.textContent?.includes("Retry exact unresolved create"),
        "reload lost the edited draft or unresolved-create recovery",
      );
      click("Save draft");
      await settle();
      check(
        requests.length === 1 && committedCreates === (refused ? 0 : 1) &&
          document.body.textContent?.includes(
            "earlier task create still has an unknown result",
          ),
        "edited task submission bypassed the unresolved-create guard",
      );
      field("Title", "Original unresolved task");
      click("Create and queue task");
      await settle();
      check(
        requests.length === 1 && committedCreates === (refused ? 0 : 1),
        "a different Ready mode bypassed the unresolved-create guard",
      );

      field(
        "Title",
        scenario === "edited draft"
          ? "Edited after response loss"
          : "Original unresolved task",
      );
      click("Retry exact unresolved create");
      await settle();
      check(
        requests.length === 2 && responses.length === 1 && saved === 0 &&
          JSON.stringify(requests[1]) === JSON.stringify(original) &&
          localStorage.getItem("agenticjira.new-task.operation") === JSON.stringify({
            body: JSON.stringify(originalBody),
            id: originalId,
          }),
        "pending exact reconciliation changed the original request or operation identity",
      );
      const newerTitle = "Newer draft during exact reconciliation";
      const submittedDraft = JSON.parse(
        localStorage.getItem("agenticjira.new-task")!,
      ) as Record<string, unknown>;
      const newerDraft = JSON.stringify({ ...submittedDraft, title: newerTitle });
      const newerOperation = JSON.stringify({
        body: JSON.stringify({ ...originalBody, title: newerTitle }),
        id: "newer-reconciliation-operation",
      });
      if (scenario !== "edited draft") {
        localStorage.setItem("agenticjira.new-task", newerDraft);
        localStorage.setItem("agenticjira.new-task.operation", newerOperation);
      }
      responses[0](
        refused
          ? new Response(JSON.stringify({ error: "base revision changed" }), {
            status: 409,
          })
          : new Response(JSON.stringify({
            result: { entity_id: "AJ-ambiguous", version: 1 },
          })),
      );
      await settle();
      check(
        requests.length === 2 && committedCreates === (refused ? 0 : 1) &&
          saved === (refused ? 0 : 1) &&
          JSON.stringify(requests[1]) === JSON.stringify(original) &&
          (!refused ||
            document.body.textContent?.includes("Your draft is still here")),
        "exact task-create reconciliation changed intent, duplicated the commit, or reported the wrong result",
      );
      if (scenario === "edited draft") {
        check(
          localStorage.getItem("agenticjira.new-task.operation") === null &&
            localStorage.getItem("agenticjira.new-task")?.includes(
              "Edited after response loss",
            ),
          "exact reconciliation retained its own operation or discarded edited draft fields",
        );
      } else {
        check(
          localStorage.getItem("agenticjira.new-task") === newerDraft &&
            localStorage.getItem("agenticjira.new-task.operation") === newerOperation,
          `exact reconciliation with ${scenario} erased newer draft or operation storage`,
        );
        unmount();
        mount(form());
        check(
          findField("Title").value === newerTitle &&
            document.body.textContent?.includes("Retry exact unresolved create") &&
            requests.length === 2,
          "remount lost the newer draft or unresolved create, or replayed it automatically",
        );
      }
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

Deno.test("A04 setup clears definite stale identity but preserves an ambiguous exact retry", async () => {
  localStorage.clear();
  const definiteRequests: Record<string, unknown>[] = [];
  let definiteRefreshes = 0;
  globalThis.fetch = (async (
    _input: string | URL | Request,
    init?: RequestInit,
  ) => {
    const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
    definiteRequests.push(body);
    return definiteRequests.length === 1
      ? new Response(JSON.stringify({ error: "stale project version", operation_id: body.operation_id, outcome_unknown: false }), {
        status: 409,
      })
      : preparedRuntimeReceipt(body);
  }) as typeof fetch;
  try {
    mount(
      <ProjectSetup
        project={{ ...initialized, version: 1 }}
        onChanged={() => {
          definiteRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    click("Prepare exact runtime verification");
    await settle();
    const stale = definiteRequests[0];
    check(
      stale?.expected_version === 1 && definiteRefreshes === 1 &&
        document.body.textContent?.includes("stale project version"),
      "definite setup rejection did not surface and refresh current state",
    );
    rerender(
      <ProjectSetup
        project={{ ...initialized, version: 2 }}
        onChanged={() => {
          definiteRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    await settle();
    click("Prepare exact runtime verification");
    await settle();
    check(
      definiteRequests[1]?.expected_version === 2 &&
        definiteRequests[1]?.operation_id !== stale.operation_id &&
        definiteRefreshes === 2,
      "same setup action replayed a definitively rejected stale version",
    );

    unmount();
    localStorage.clear();
    const ambiguousRequests: Record<string, unknown>[] = [];
    let ambiguousRefreshes = 0;
    globalThis.fetch = (async (
      _input: string | URL | Request,
      init?: RequestInit,
    ) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      ambiguousRequests.push(body);
      if (ambiguousRequests.length === 1) {
        throw new ApiError(
          "setup response was lost",
          0,
          String(body.operation_id),
          true,
        );
      }
      return preparedRuntimeReceipt(body);
    }) as typeof fetch;
    mount(
      <ProjectSetup
        project={{ ...initialized, version: 3 }}
        onChanged={() => {
          ambiguousRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    click("Prepare exact runtime verification");
    await settle();
    unmount();
    mount(
      <ProjectSetup
        project={{ ...initialized, version: 3 }}
        onChanged={() => {
          ambiguousRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    click("Prepare exact runtime verification");
    await settle();
    check(
      ambiguousRequests.length === 2 && ambiguousRefreshes === 2 &&
        JSON.stringify(ambiguousRequests[1]) ===
          JSON.stringify(ambiguousRequests[0]),
      "ambiguous setup retry did not preserve the exact request and identity",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("A13 setup storage failure stays visible and releases the command guard", async () => {
  localStorage.clear();
  const originalSetItem = localStorage.setItem;
  const operationKey = "llmrelay.trip.operations.p1";
  let operationStorageAttempts = 0;
  let requests = 0;
  let refreshes = 0;
  Object.defineProperty(localStorage, "setItem", {
    configurable: true,
    writable: true,
    value: (key: string, value: string) => {
      if (key === operationKey) {
        operationStorageAttempts++;
        throw new Error("fixture browser storage denied");
      }
      originalSetItem(key, value);
    },
  });
  globalThis.fetch = (async () => {
    requests++;
    return new Response(JSON.stringify({ result: { state: "prepared" } }));
  }) as typeof fetch;
  try {
    mount(
      <ProjectSetup
        project={initialized}
        onChanged={() => {
          refreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    click("Prepare exact runtime verification");
    await settle();
    check(
      document.body.textContent?.includes("fixture browser storage denied") &&
        requests === 0 && refreshes === 1,
      "setup storage failure was hidden or allowed an unretained request",
    );
    click("Prepare exact runtime verification");
    await settle();
    const retry = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) =>
        button.textContent?.includes("Prepare exact runtime verification")
      );
    check(
      operationStorageAttempts >= 2 && requests === 0 && refreshes === 2 &&
        retry !== undefined && !retry.disabled,
      "setup storage failure left the real command guard latched",
    );
  } finally {
    unmount();
    Object.defineProperty(localStorage, "setItem", {
      configurable: true,
      writable: true,
      value: originalSetItem,
    });
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Project Setup retains the exact request until a matching receipt confirms it", async () => {
  const key = `llmrelay.trip.operations.${initialized.id}`;
  const wrongId = (request: Record<string, unknown>) =>
    preparedRuntimeReceipt({ ...request, operation_id: "different-setup-request" });
  const badReplies = [
    ["empty", () => new Response("")],
    ["malformed", () => new Response("private fixture bytes")],
    ["wrong envelope", () => new Response(JSON.stringify({ result: [] }))],
    ["wrong receipt shape", () => new Response(JSON.stringify({ result: { state: "ready" } }))],
    ["unreadable body", () => {
      const response = new Response();
      response.text = () => Promise.reject(new Error("private fixture bytes"));
      return response;
    }],
    ["different operation", wrongId],
  ] as const;
  for (const [label, reply] of badReplies) {
    localStorage.clear();
    const bodies: string[] = [];
    let refreshes = 0;
    globalThis.fetch = (async (_input, init) => {
      const body = String(init?.body);
      const request = JSON.parse(body);
      bodies.push(body);
      switch (bodies.length) {
        case 1:
          return reply(request);
        case 2:
          return wrongId(request);
        case 3:
          return new Response(JSON.stringify({ error: "stale version" }), { status: 409 });
        default:
          return preparedRuntimeReceipt(request);
      }
    }) as typeof fetch;
    const setup = (version: number) => <ProjectSetup
      project={{ ...initialized, version }}
      onChanged={() => { refreshes++; }}
      onViewSession={cmuxFixture}
    />;
    try {
      mount(setup(4));
      click("Prepare exact runtime verification");
      await settle();
      const original = JSON.parse(bodies[0]);
      const { kind: _kind, operation_id: id, ...action } = original;
      const saved = localStorage.getItem(key);
      check(saved === JSON.stringify([["prepare-runtime", { body: JSON.stringify(action), id }]]) &&
        document.body.textContent?.includes("outcome is uncertain") &&
        !document.body.textContent.includes("private fixture bytes"),
      `${label} discarded the exact saved request or showed unchecked response text`);
      mount(setup(5));
      await settle();
      check(bodies.length === 1, `${label} caused an automatic redispatch`);
      const claimed = JSON.stringify([["prepare-runtime", { body: JSON.stringify(action), id, replayClaimed: true }]]);
      for (const expectedCount of [2, 3]) {
        click("Prepare exact runtime verification");
        await settle();
        check(bodies.length === expectedCount && bodies.at(-1) === bodies[0] &&
          localStorage.getItem(key) === claimed,
        `${label} changed or cleared the exact request before a matching receipt`);
      }
      click("Prepare exact runtime verification");
      await settle();
      check(bodies.length === 4 && bodies[3] === bodies[0] && refreshes === 4 &&
        localStorage.getItem(key) === "[]" && !document.body.textContent?.includes("outcome is uncertain"),
      `${label} did not settle after the matching receipt`);
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  }
});

async function verifySetupAuthorizationRecovery(settledBy: "matching receipt" | "terminal refusal") {
  const key = `llmrelay.trip.operations.${initialized.id}`;
  const authorizationLabel = "Authorize affected profile probes and exact unchanged reuse";
  const draft: TripSetupState = {
    setup_operation_id: "authorize-setup",
    project_id: initialized.id,
    state: "draft",
    proposal_hash: "proposal-a",
    target_inventory: {}, final_files: [], agents_file: {},
    installation_source_binding_complete: false,
    installation_source_binding_reason: "draft",
    selected_profiles: [], probe_receipts: [], sessions: [], runtime_admissions: [],
    created_at: "", updated_at: "",
  };
  const setupProject: Project = {
    ...initialized,
    trip: { ...initialized.trip!, readiness: "setup_in_progress", setup_operation_id: draft.setup_operation_id },
  };
  const show = (setup: TripSetupState) => (
    <ProjectSetup project={setupProject} setup={setup} onChanged={noop} onViewSession={cmuxFixture} />
  );
  const requests: Array<{ path: string; body: string }> = [];
  let finishReplay: ((response: Response) => void) | undefined;
  globalThis.fetch = async (input, init) => {
    const body = String(init?.body);
    requests.push({ path: String(input), body });
    if (requests.length === 1) {
      // Proposal A never reached the service in the supersession case.
      throw new TypeError(settledBy === "terminal refusal" ? "Authorization never reached the service" : "Probe authorization response lost");
    }
    const request = JSON.parse(body);
    if (request.proposal_hash === "proposal-b") {
      return setupReceipt(request, "trip_setup", draft.setup_operation_id, "probes_authorized", null,
        { proposal_hash: request.proposal_hash });
    }
    return await new Promise<Response>((resolve) => { finishReplay = resolve; });
  };
  const recoveryButtons = () => [...document.querySelectorAll<HTMLButtonElement>("button")]
    .filter((button) => /recover saved/i.test(button.textContent ?? ""));
  let releaseLock: (() => void) | undefined;
  localStorage.removeItem(key);
  try {
    mount(show(draft));
    releaseLock = holdStorageLock(key);
    click(authorizationLabel);
    await settle();
    check(requests.length === 0 && localStorage.getItem(key) === null,
      "authorization published its identity or dispatched while another window held the journal lock");
    releaseLock();
    releaseLock = undefined;
    await settle();

    check(requests.length === 1 && requests[0].path === "/api/command",
      "the initial authorization did not send a command");
    const original = JSON.parse(requests[0].body);
    const saved = localStorage.getItem(key);
    check(saved && original.kind === "trip" && original.action === "authorize_setup_probes" &&
      original.setup_operation_id === draft.setup_operation_id && original.proposal_hash === "proposal-a" &&
      JSON.parse(saved)[0][1].id === original.operation_id, "proposal A was not saved with its exact identity");
    if (!saved) throw new Error("missing authorization journal");

    const newer = { ...draft, proposal_hash: "proposal-b" };
    rerender(show(newer));
    check(document.body.textContent?.includes("proposal-b"), "the visible proposal did not change");
    click(authorizationLabel);
    await settle();
    check(requests.length === 1 && localStorage.getItem(key) === saved,
      "authorizing the visible proposal overwrote or sent the unresolved proposal");

    const recover = recoveryButtons()[0];
    check(recoveryButtons().length === 1 && recover && !recover.disabled,
      "the earlier probe authorization was missing from Project Setup recovery");
    const recoverOriginal = async () => {
      const before = requests.length;
      finishReplay = undefined;
      click("Recover saved setup probe authorization");
      await settle();
      check(requests.length === before + 1 && requests[before].path === "/api/command" &&
        requests[before].body === requests[0].body && finishReplay,
        "recovery did not send proposal A and its original ID to the command route");
    };
    const unmarked = {
      error: "Setup proposal has changed",
      operation_id: original.operation_id,
      outcome_unknown: false,
    };
    const exactRefusal = { ...unmarked, terminal_refusal: true };
    if (settledBy === "terminal refusal") {
      const originalIdentity = JSON.parse(saved)[0][1];
      for (const refusal of [
        { ...exactRefusal, operation_id: "foreign-authorization" },
        { ...exactRefusal, outcome_unknown: true },
        unmarked,
      ]) {
        await recoverOriginal();
        finishReplay?.(knowledgeJson(refusal, 409));
        await settle();
        const before = requests.length;
        click(authorizationLabel);
        await settle();
        const identity = JSON.parse(localStorage.getItem(key) ?? "[]")[0]?.[1];
        check(identity?.id === originalIdentity.id && identity.body === originalIdentity.body &&
          requests.length === before, "an inconclusive refusal cleared A or let B dispatch");
      }
    }

    await recoverOriginal();
    const claimed = localStorage.getItem(key);
    if (!claimed) throw new Error("missing replay journal");
    releaseLock = holdStorageLock(key);
    finishReplay?.(settledBy === "terminal refusal" ? knowledgeJson(exactRefusal, 409) :
      setupReceipt(original, "trip_setup", draft.setup_operation_id, "probes_authorized", null,
        { proposal_hash: original.proposal_hash }));
    await settle();
    check(localStorage.getItem(key) === claimed, "recovery removed the entry before acquiring the journal lock");
    const otherWindowEntry = ["prepare-runtime", {
      id: "other-window-prepare",
      body: JSON.stringify({ action: "prepare_runtime_admission", project_id: initialized.id, expected_version: initialized.version }),
    }];
    localStorage.setItem(key, JSON.stringify([...JSON.parse(claimed), otherWindowEntry]));
    releaseLock();
    releaseLock = undefined;
    await settle();
    check(localStorage.getItem(key) === JSON.stringify([otherWindowEntry]),
      "settlement removed another window's saved request");

    if (settledBy === "terminal refusal") {
      const before = requests.length;
      const authorize = findButton(authorizationLabel);
      act(() => { authorize.click(); authorize.click(); });
      await settle();
      const fresh = JSON.parse(requests.at(-1)!.body);
      check(requests.length === before + 1 && requests[before].path === "/api/command" &&
        fresh.proposal_hash === "proposal-b" && typeof fresh.operation_id === "string" &&
        fresh.operation_id !== original.operation_id &&
        localStorage.getItem(key) === JSON.stringify([otherWindowEntry]),
        "settlement did not permit one fresh authorization for proposal B");
    }

    const beforeMalformed = requests.length;
    const malformed = JSON.stringify([["authorize-probes", {
      id: original.operation_id,
      body: JSON.stringify({
        action: "authorize_setup_probes", setup_operation_id: draft.setup_operation_id,
        proposal_hash: draft.proposal_hash,
        kind: "runtime_probe_launch", admission_id: "wrong-route", role: "implementer",
      }),
    }]]);
    localStorage.setItem(key, malformed);
    mount(show(newer));
    for (const button of recoveryButtons()) act(() => button.click());
    click(authorizationLabel);
    await settle();
    check(requests.length === beforeMalformed && localStorage.getItem(key) === malformed,
      "a mismatched saved action was routed to transport or overwritten");
  } finally {
    releaseLock?.();
    finishReplay?.(new Response(null, { status: 409 }));
    unmount();
    localStorage.removeItem(key);
    globalThis.fetch = nativeFetch;
  }
}

Deno.test("Project Setup recovers the original probe authorization and preserves another window's entry", () =>
  verifySetupAuthorizationRecovery("matching receipt"));

Deno.test("Project Setup recovers a superseded probe authorization through an exact terminal refusal", () =>
  verifySetupAuthorizationRecovery("terminal refusal"));

Deno.test("Project Setup keeps an uncertain peer replay after the initial window's admission refusal", async () => {
  const key = `llmrelay.trip.operations.${initialized.id}`;
  const pending = "prepare-runtime";
  const unrelated = ["inspect", {
    id: "other-window-inspection",
    body: JSON.stringify({ action: "inspect_project", project_id: initialized.id }),
  }];
  const windowA = new Map<string, string>();
  const windowB = new Map<string, string>();
  const setup = (inFlightRequests: Map<string, string>) => <ProjectSetup
    project={initialized}
    onChanged={noop}
    onViewSession={cmuxFixture}
    inFlightRequests={inFlightRequests}
  />;
  const show = (showPeer: boolean) => <>
    <section id="setup-window-a">{setup(windowA)}</section>
    <section id="setup-window-b">{showPeer && setup(windowB)}</section>
  </>;
  const requests: Array<{ path: string; body: string }> = [];
  let refuseInitial: (() => void) | undefined;
  let loseReplay: (() => void) | undefined;
  globalThis.fetch = async (input, init) => {
    const body = String(init?.body);
    requests.push({ path: String(input), body });
    if (requests.length === 1) {
      return await new Promise<Response>((resolve) => {
        refuseInitial = () => resolve(knowledgeJson({
          error: "Initial attempt denied admission",
          operation_id: JSON.parse(body).operation_id,
          outcome_unknown: false,
        }, 503));
      });
    }
    if (requests.length === 2) {
      return await new Promise<Response>((_resolve, reject) => {
        loseReplay = () => reject(new TypeError("Peer response lost"));
      });
    }
    return preparedRuntimeReceipt(JSON.parse(body));
  };
  localStorage.setItem(key, JSON.stringify([unrelated]));
  try {
    mount(show(false));
    const a = document.getElementById("setup-window-a")!;
    const b = document.getElementById("setup-window-b")!;
    click("Prepare exact runtime verification", a);
    await settle();
    const sent = requests[0];
    check(requests.length === 1 && sent.path === "/api/command" && refuseInitial,
      "window A did not send and hold the initial request");
    const { kind: _kind, operation_id: id, ...request } = JSON.parse(sent.body);
    const original = { body: JSON.stringify(request), id };
    check(localStorage.getItem(key) === JSON.stringify([unrelated, [pending, original]]),
      "window A did not publish the exact request alongside the unrelated entry");

    rerender(show(true));
    const recover = "Recover saved runtime verification preparation";
    click(recover, b);
    await settle();
    check(requests.length === 2 && requests[1].path === sent.path && requests[1].body === sent.body && loseReplay,
      "window B did not recover the same operation while window A was in flight");
    loseReplay?.();
    await settle();
    check(b.textContent?.includes("outcome is uncertain"), "window B did not observe the lost response");

    refuseInitial?.();
    await settle();
    check(a.textContent?.includes("Initial attempt denied admission") &&
      a.textContent.includes("outcome is uncertain") &&
      localStorage.getItem(key) === JSON.stringify([unrelated, [pending, { ...original, replayClaimed: true }]]),
      "window A's late admission refusal lost the peer's exact request or an unrelated entry");

    click(recover, b);
    await settle();
    check(requests.length === 3 && requests[2].path === sent.path && requests[2].body === sent.body &&
      localStorage.getItem(key) === JSON.stringify([unrelated]),
      "window B could not recover the original request without disturbing unrelated work");
  } finally {
    unmount();
    refuseInitial?.();
    loseReplay?.();
    await settle();
    localStorage.removeItem(key);
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Project add validates, guards repeats, and selects the created ID", async () => {
  const requests: Record<string, unknown>[] = [];
  const requestCount = () => requests.length;
  const events: string[] = [];
  let respond: (() => void) | undefined;
  const created = { ...project, id: "p-created", display_name: "JellyScope" };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return await new Promise<Response>((resolve) => {
        respond = () =>
          resolve(
            new Response(JSON.stringify({
              result: { entity_id: "p-created", state: "created" },
            })),
          );
      });
    }) as typeof fetch;
  function Harness() {
    const [projects, setProjects] = useState<Project[]>([]);
    const [adding, setAdding] = useState(false);
    return (
      <ProjectPicker adding={adding} setAdding={setAdding}
        projects={projects}
        onSelect={(id) => events.push(`select:${id}`)}
        onChanged={() => {
          events.push("refresh");
          setProjects([created]);
        }}
      />
    );
  }
  try {
    mount(<Harness />);
    click("Add project");
    if (
      !document.body.textContent?.includes("Project name") ||
      !document.body.textContent?.includes("Repository folder") ||
      !document.body.textContent?.includes("existing local Git folder")
    ) throw new Error("project form labels or path guidance are missing");

    field("Project name", "   ");
    field("Repository folder", "/tmp/JellyScope");
    click("Add project");
    await settle();
    if (requestCount() !== 0) throw new Error("blank project name submitted");

    field("Project name", " JellyScope ");
    field("Repository folder", "relative/JellyScope");
    click("Add project");
    await settle();
    if (requestCount() !== 0) {
      throw new Error("relative project path submitted");
    }

    const fullPath = "/Users/example/Projects/JellyScope/with/a/long/path";
    field("Repository folder", ` ${fullPath} `);
    if (
      !document.querySelector(".path-preview")?.textContent?.includes(fullPath)
    ) {
      throw new Error("full repository path preview is missing");
    }
    const submit = [...document.querySelectorAll("button")].find((button) =>
      button.textContent === "Add project"
    )!;
    act(() => {
      submit.click();
      submit.click();
    });
    await settle();
    if (
      requestCount() !== 1 ||
      requests[0].kind !== "add_project" ||
      requests[0].display_name !== "JellyScope" ||
      requests[0].path !== fullPath ||
      !document.body.textContent?.includes("Checking repository…")
    ) {
      throw new Error(
        "project add body, busy state, or duplicate guard drifted",
      );
    }
    respond?.();
    await settle();
    if (events.join(",") !== "refresh,select:p-created") {
      throw new Error(`created project selection order drifted: ${events}`);
    }
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("T15 role control and human review dispatch exact authority without fabricating state", async () => {
  const requests: Record<string, unknown>[] = [];
  const historyPages: Record<string, TranscriptPage[]> = {};
  const currentPreparationKey = "current-complete-preparation-key";
  let preparationContract: unknown = "functional-v2";
  let failedRuntimeView = false;
  let runtimeProvider: "codex" | "claude" = "codex";
  const codexCatalogRequests: Array<{
    resolve: (slug: string) => void;
    reject: (error: Error) => void;
  }> = [];
  let codexCatalogResolved = false;
  const cmuxDiscardResponses: Record<string, number> = {};
  let preparationSource: "project_default" | "task_override" =
    "project_default";
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes("/model-catalog?provider=codex")) {
        return await new Promise<Response>((resolve, reject) => {
          codexCatalogRequests.push({
            resolve: (slug) => {
              if (slug === "old-codex-suggestion") {
                codexCatalogResolved = true;
              }
              resolve(
                new Response(JSON.stringify({
                  provider: "codex",
                  state: "available",
                  advisory_only: true,
                  models: [{ slug, efforts: [] }],
                })),
              );
            },
            reject,
          });
        });
      }
      if (String(input).includes("/model-catalog?provider=claude")) {
        return new Response(
          JSON.stringify({
            provider: "claude",
            state: "unavailable",
            advisory_only: true,
            models: [],
            reason: "No Claude catalog",
          }),
        );
      }
      if (String(input).includes("/role-preparations")) {
        if (failedRuntimeView) {
          return new Response(JSON.stringify([{
            task_id: "AJ-1",
            role: "implementer",
            requested_revision: 1,
            config: {
              provider: runtimeProvider,
              model: "gpt-5.6-sol",
              effort: "high",
            },
            capability_key: currentPreparationKey,
            qualification_contract: preparationContract,
            generic_capability_supported: true,
            exact_runtime_authority: false,
            task_profile_source: "task_override",
            adapter: "codex",
            status: "unverified",
            reason: "fresh corrected verification required",
            compatibility: {
              status: "matched",
              observed_version: "codex-cli 0.155.1",
              pack_id: "codex",
              pack_revision: "1",
              contract_id: "manager",
              contract_revision: "1",
              short_hash: "123456789abc",
              predicate_id: "codex-exact",
              missing_evidence: ["native_proof"],
              action: "requalify_exact_profile",
              message:
                "The exact contract is eligible for capability qualification; proof is pending.",
            },
            runtime_admission: {
              id: "failed-task-runtime",
              scope_hash: "failed-task-scope",
              state: "failed",
              fresh_call_count: 1,
              probe_state: "failed",
              failure_category: "model_refusal",
            },
          }]));
        }
        const proofReady = requests.some((value) =>
          value.action === "prepare_runtime_admission"
        );
        return new Response(JSON.stringify([{
          task_id: "AJ-1",
          role: "implementer",
          requested_revision: 1,
          config: {
            provider: runtimeProvider,
            model: "gpt-5.6-sol",
            effort: "high",
          },
          capability_key: currentPreparationKey,
          qualification_contract: preparationContract,
          generic_capability_supported: true,
          exact_runtime_authority: proofReady,
          task_profile_source: preparationSource,
          adapter: "codex",
          status: proofReady ? "supported" : "unverified",
          compatibility: {
            status: "matched",
            observed_version: "codex-cli 0.155.1",
            pack_id: "codex",
            pack_revision: "1",
            contract_id: "manager",
            contract_revision: "1",
            short_hash: "123456789abc",
            predicate_id: "codex-exact",
            missing_evidence: ["native_proof"],
            action: "requalify_exact_profile",
            message:
              "The exact contract is eligible for capability qualification; proof is pending.",
          },
          reason: proofReady
            ? "Exact current runtime-scoped authority is supported"
            : "The generic prepared tuple is Supported, but exact current scoped authority is missing; it is not a usable replacement until corrected",
        }]));
      }
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      if (request.kind === "history_page") {
        const pages =
          historyPages[`${request.session_id}/${request.transcript_epoch}`] ??
            [];
        const page = request.after_sequence === 0
          ? pages[0]
          : pages.find((_, index) =>
            index > 0 &&
            pages[index - 1].next_sequence === request.after_sequence
          );
        return new Response(JSON.stringify({
          result: page ??
            {
              frames: [],
              next_sequence: request.after_sequence,
              has_more: false,
            },
        }));
      }
      if (request.kind === "history_pane_views") {
        return new Response(JSON.stringify({ result: [] }));
      }
      if (request.kind === "cmux_discard_unknown") {
        const discardSession = String(request.session_id);
        cmuxDiscardResponses[discardSession] =
          (cmuxDiscardResponses[discardSession] || 0) + 1;
        if (cmuxDiscardResponses[discardSession] === 1) {
          throw new Error("cmux discard response was lost");
        }
        return new Response(JSON.stringify({
          result: {
            state: "failed",
            message: "unknown reservation discarded without closing a surface",
            retry_available: true,
            surface: persistentSurface(String(request.surface_route_id), {
              surface_state: "retired",
              attachment_state: "failed",
            }),
          },
        }));
      }
      if (request.kind === "cmux_set_keyboard_control") {
        const acquire = request.action === "acquire";
        const revision = Number(request.expected_control_revision) + 1;
        return new Response(JSON.stringify({
          result: {
            state: acquire ? "control" : "view_only",
            message: acquire
              ? "keyboard control applied on the authenticated attachment"
              : "keyboard-control release applied on the authenticated attachment",
            surface: persistentSurface(String(request.surface_route_id), {
              binding_revision: Number(request.expected_binding_revision),
              desired_input_state: acquire ? "control" : "view_only",
              actual_input_state: acquire ? "control" : "view_only",
              control_revision: revision,
              applied_revision: revision,
            }),
          },
        }));
      }
      if (request.action === "prepare_runtime_admission" && !request.task_id) return preparedRuntimeReceipt(request);
      if (request.action === "stop_setup_manager") {
        return setupReceipt(request, "trip_setup", request.setup_operation_id,
          "manager_interrupt_requested", request.expected_project_version, {});
      }
      if (request.action === "change_setup_manager") {
        return setupReceipt(request, "trip_setup", "replacement-setup",
          "manager_replacement_ready", Number(request.expected_project_version) + 1,
          { source_setup_operation_id: request.setup_operation_id });
      }
      if (request.session_id === "setup-recovery-session-current-50" && request.kind === "role_resume" ||
        request.admission_id === "runtime-recovery-admission" && request.kind === "runtime_probe_resume") {
        return setupLaunchReceipt(request);
      }
      return new Response(JSON.stringify({ result: { state: "requested" } }));
    }) as typeof fetch;
  try {
    mount(<WorkflowControls task={task} onChanged={() => {}} />);
    click("Pause after this step");
    await settle();
    if (
      requests.at(-1)?.kind !== "control" ||
      requests.at(-1)?.task_id !== "AJ-1" ||
      requests.at(-1)?.expected_version !== 7 ||
      requests.at(-1)?.action !== "pause_after_role"
    ) throw new Error("control target or version drifted");
    unmount();

    const reportingNote =
      "One retained reporting turn; the probes are not repeated.";
    const reportingAction: ContinuationAction = {
      kind: "exact_resume",
      enabled: true,
      reason:
        "The first verification phase finished. Resume the same native session to submit its remembered result.",
      owner: "human",
      operation: "runtime_probe_resume",
      binding: {
        task_id: task.id,
        session_id: "runtime-report-session",
        runtime_admission_id: "runtime-report-admission",
        role: "plan_reviewer",
      },
      accounting_note: reportingNote,
    };
    mount(
      <WorkflowControls
        task={task}
        actions={[reportingAction]}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".continuation-copy strong")?.textContent ===
          "Verification is ready to finish · Plan Reviewer" &&
        !document.body.textContent?.includes(
          "Session stopped before finishing",
        ) &&
        document.body.textContent?.includes(reportingAction.reason) &&
        document.body.textContent?.includes(reportingNote),
      "the expected reporting phase was presented as a stopped session or lost its call accounting",
    );
    click("Resume the verification");
    await settle();
    check(
      requests.at(-1)?.kind === "runtime_probe_resume" &&
        requests.at(-1)?.admission_id === "runtime-report-admission" &&
        requests.at(-1)?.role === "plan_reviewer",
      "reporting did not preserve the dedicated admission and role binding",
    );
    rerender(
      <WorkflowControls
        task={task}
        actions={[{
          ...reportingAction,
          operation: "role_resume",
          reason: "The stopped session can continue its unfinished work.",
          accounting_note: undefined,
          binding: { task_id: task.id, session_id: "ordinary-resume-session" },
        }]}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".continuation-copy strong")?.textContent ===
          "Session stopped before finishing" &&
        !document.body.textContent?.includes("Verification is ready to finish"),
      "ordinary exact resume lost its recovery wording",
    );
    click("Resume the stopped session");
    await settle();
    check(
      requests.at(-1)?.kind === "role_resume" &&
        requests.at(-1)?.session_id === "ordinary-resume-session",
      "ordinary resume was routed as verification",
    );
    unmount();

    const freshDispatchTask: Task = {
      ...task,
      id: "AJ-fresh-dispatch",
      attention: "restart_parked",
      version: 11,
    };
    let freshDispatchRefreshes = 0;
    mount(
      <WorkflowControls
        task={freshDispatchTask}
        actions={[{
          kind: "continue_fresh_dispatch",
          enabled: true,
          reason:
            "A verified quiescent stop requires a separately confirmed fresh dispatch.",
          owner: "human",
          operation: "continue",
          binding: {
            task_id: freshDispatchTask.id,
            attempt_id: "a1",
            session_id: "settled-stop-session",
          },
        }]}
        onChanged={() => {
          freshDispatchRefreshes++;
        }}
      />,
    );
    const gatedPause = [...document.querySelectorAll("button")].find((button) =>
      button.textContent?.includes("Pause after this step")
    ) as HTMLButtonElement | undefined;
    if (!gatedPause?.disabled) {
      throw new Error("fresh dispatch recovery did not gate ordinary controls");
    }
    click("Continue with a new session");
    await settle();
    if (
      requests.at(-1)?.kind !== "control" ||
      requests.at(-1)?.task_id !== freshDispatchTask.id ||
      requests.at(-1)?.expected_version !== freshDispatchTask.version ||
      requests.at(-1)?.action !== "continue" ||
      JSON.stringify(requests.at(-1)?.payload) !== "{}" ||
      freshDispatchRefreshes !== 1
    ) {
      throw new Error(
        "fresh dispatch click did not submit the current ordinary control exactly once",
      );
    }
    rerender(
      <WorkflowControls
        task={{ ...freshDispatchTask, attention: "none", version: 12 }}
        actions={[]}
        onChanged={() => {}}
      />,
    );
    const releasedPause = [...document.querySelectorAll("button")].find((
      button,
    ) => button.textContent?.includes("Pause after this step")) as
      | HTMLButtonElement
      | undefined;
    if (releasedPause?.disabled) {
      throw new Error(
        "fresh dispatch success did not restore current ordinary controls",
      );
    }
    unmount();

    const normalizedLegacyTask: Task = {
      ...task,
      id: "AJ-legacy-normalized",
      lifecycle: "backlog",
      attention: "needs_input",
      version: 8,
      active_attempt: undefined,
      legacy: {
        source_status: "implemented",
        llmrelay_normalization: {
          state: "normalized",
          normalized_at: "2026-01-01T00:00:00Z",
        },
      },
    };
    mount(
      <WorkflowControls
        task={normalizedLegacyTask}
        project={initialized}
        onChanged={() => {}}
      />,
    );
    if (
      !document.body.textContent?.includes("Queue task") ||
      document.body.textContent.includes("Start a fresh attempt")
    ) {
      throw new Error(
        "normalized legacy work did not return to normal Ready admission",
      );
    }
    click("Queue task");
    await settle();
    if (
      requests.at(-1)?.kind !== "make_ready" ||
      requests.at(-1)?.task_id !== normalizedLegacyTask.id ||
      requests.at(-1)?.expected_version !== normalizedLegacyTask.version
    ) {
      throw new Error(
        "normalized legacy Ready action drifted from normal admission",
      );
    }
    unmount();

    const config = {
      provider: "codex" as const,
      model: "gpt-5.6-sol",
      effort: "high",
    };
    const configured: Task = {
      ...task,
      role_settings: [{
        id: "rs1",
        role: "manager",
        revision: 1,
        config,
        effective_generation_id: "g1",
      }, {
        id: "rs2",
        role: "manager",
        revision: 2,
        config: { ...config, model: "next" },
      }, {
        id: "rs3",
        role: "implementer",
        revision: 1,
        config,
      }],
    };
    const session = {
      id: "s1",
      role_generation_id: "g1",
      provider: "codex",
      status: "running",
      readiness: "busy",
      capture_state: "capturing",
      updated_at: "",
      task_id: "AJ-1",
      attempt_id: "a1",
      role: "manager",
      generation: 1,
      config_revision: 1,
      launch: {
        model: config.model,
        effort: config.effort,
        permission_policy: "read-only",
        security_policy: {},
      },
    } as Session;
    mount(
      <RoleSettings
        task={configured}
        project={initialized}
        sessions={[session]}
        productionRestrictions={[{
          provider: "codex",
          role: "implementer",
          status: "unverified",
          reason:
            "Codex Implementer requires exact current native validation, including a delivered PermissionRequest decision; native approvals may be reused without an inbox request and app revocation affects only app-owned rules",
        }]}
        onChanged={() => {}}
      />,
    );
    await settle();
    if (
      !document.body.textContent?.includes("requested revision 2") ||
      !document.body.textContent?.includes("effective revision 1") ||
      !document.body.textContent?.includes(
        "requested change, not active yet",
      ) ||
      !document.body.textContent?.includes("Running now") ||
      !document.body.textContent?.includes("Needs verification") ||
      !document.body.textContent?.includes("not a usable replacement") ||
      !document.body.textContent?.includes("Settings from the project") ||
      !document.body.textContent?.includes(
        "Approvals the agent already granted itself are honored",
      )
    ) {
      throw new Error(
        "requested, effective, running, or fixed production restriction state collapsed",
      );
    }
    await settle();
    click("Prepare verification");
    await settle();
    if (
      requests.at(-1)?.action !== "prepare_runtime_admission" ||
      requests.at(-1)?.role !== "implementer" ||
      requests.at(-1)?.expected_version !== initialized.version ||
      "task_id" in (requests.at(-1) || {}) ||
      "settings_revision" in (requests.at(-1) || {})
    ) {
      throw new Error(
        "project-default runtime correction was not project scoped",
      );
    }
    const implementerRow = [...document.querySelectorAll("article")].find((
      row,
    ) => row.querySelector("strong")?.textContent === "Implementer");
    const implementerEdit = [...implementerRow!.querySelectorAll("button")]
      .find(
        (button) => button.textContent === "Edit",
      );
    act(() => implementerEdit!.click());
    if (
      !implementerRow?.textContent?.includes("Needs verification") ||
      !implementerRow.textContent.includes("Verification required")
    ) {
      throw new Error(
        "Codex Implementer edit selection hid its validation gate",
      );
    }
    click("Edit");
    click("Save request");
    await settle();
    if (
      requests.at(-1)?.kind !== "set_role_settings" ||
      requests.at(-1)?.role !== "manager" ||
      requests.at(-1)?.expected_version !== 7
    ) throw new Error("role request authority drifted");
    unmount();
    preparationSource = "task_override";
    failedRuntimeView = true;
    runtimeProvider = "claude";
    const claudeConfigured: Task = {
      ...configured,
      role_settings: configured.role_settings.map((setting) =>
        setting.role === "implementer"
          ? {
            ...setting,
            config: { ...setting.config, provider: "claude" as const },
          }
          : setting
      ),
    };
    mount(
      <RoleSettings
        task={claudeConfigured}
        project={initialized}
        sessions={[]}
        productionRestrictions={[]}
        onChanged={() => {}}
      />,
    );
    await settle();
    const beforeClaude = requests.length;
    click("Prepare a new verification");
    await settle();
    check(
      requests.length === beforeClaude + 1,
      "task Claude functional verification did not prepare exactly one new admission",
    );
    if (
      requests.at(-1)?.action !== "prepare_runtime_admission" ||
      requests.at(-1)?.task_id !== "AJ-1" ||
      requests.at(-1)?.role !== "implementer" ||
      "cmux_socket_path" in (requests.at(-1) || {}) ||
      requests.some((request) => request.kind === "runtime_probe_launch")
    ) {
      throw new Error(
        "failed task runtime admission was relaunched instead of freshly prepared",
      );
    }
    unmount();
    runtimeProvider = "codex";
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          setup_operation_id: "setup-current",
          project_id: initialized.id,
          state: "activated",
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: true,
          installation_source_binding_reason: "activated",
          selected_profiles: [],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [{
            id: "failed-project-runtime",
            scope_hash: "failed-project-scope",
            state: "authorized",
            fresh_call_count: 2,
            failure_category: "model_refusal",
            probes: [{
              role: "explorer",
              profile: config,
              profile_hash: "explorer-profile",
              project_config_revision_id: "config-1",
              project_configuration_hash: "configuration-1",
              adapter: "codex",
              adapter_hash: "adapter-1",
              capability_key: "explorer-capability-key",
              nonce: "not-rendered",
              state: "failed",
              failure_category: "observation_unavailable",
              failure_reason:
                "ordinary runtime probe reported an observed failure",
              has_native_session: true,
            }, {
              role: "manager",
              profile: config,
              profile_hash: "manager-profile",
              project_config_revision_id: "config-1",
              project_configuration_hash: "configuration-1",
              adapter: "llmrelay_service_native_manager",
              adapter_hash: "manager-adapter",
              capability_key: "manager-capability-key",
              nonce: "not-rendered",
              state: "authorized",
              has_native_session: false,
            }],
          }],
          agents_file: {},
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        }}
        onChanged={() => {}}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      document.body.textContent?.includes(
        "did not identify which required observation was missing",
      ),
      "the historical runtime failure hid its missing-observation diagnostic",
    );
    check(
      [...document.querySelectorAll("details pre")].some((node) =>
        node.textContent ===
          "ordinary runtime probe reported an observed failure\nFailure category: observation_unavailable"
      ),
      "the historical backend reason and category were not retained in Technical details",
    );
    click("Prepare a new verification");
    await settle();
    if (
      requests.at(-1)?.action !== "prepare_runtime_admission" ||
      requests.at(-1)?.project_id !== initialized.id ||
      requests.at(-1)?.role !== "explorer" ||
      "task_id" in (requests.at(-1) || {})
    ) {
      throw new Error(
        "failed project role did not prepare a role-local corrected scope",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          setup_operation_id: "setup-failed-stop",
          project_id: initialized.id,
          state: "discovery",
          discovery_attempt_id: "setup-failed-stop-attempt",
          manager_control: {
            hold: {
              id: "setup-failed-stop-control",
              state: "held",
              requested_operation_id: "original-stop",
              created_at: "2026-01-01T00:00:00Z",
              updated_at: "2026-01-01T00:00:00Z",
            },
            current: config,
            requested: config,
            effective: config,
            interrupt_requested: false,
            quiescent: false,
            next_action: {
              action: "retry_stop" as const,
              reason:
                "The prior manager-only Stop delivery failed: exact manager process is unavailable. A fresh human Retry Stop will recheck the exact recorded manager identity; no automatic retry or replacement is scheduled.",
            },
          },
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: false,
          installation_source_binding_reason: "discovery",
          selected_profiles: [{
            role: "manager" as const,
            selection_state: "selected" as const,
            profile: config,
          }],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [],
          agents_file: {},
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        }}
        onChanged={() => {}}
        onViewSession={cmuxFixture}
      />,
    );
    if (
      !document.body.textContent?.includes(
        "exact manager process is unavailable",
      ) ||
      !document.body.textContent.includes("no automatic retry or replacement")
    ) {
      throw new Error("failed setup manager delivery reason was not shown");
    }
    click("Retry Stop discovery manager");
    await settle();
    if (
      requests.at(-1)?.kind !== "trip" ||
      requests.at(-1)?.action !== "stop_setup_manager" ||
      requests.at(-1)?.setup_operation_id !== "setup-failed-stop" ||
      requests.at(-1)?.expected_project_version !== initialized.version
    ) {
      throw new Error(
        "retry Stop did not submit fresh versioned setup authority",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          setup_operation_id: "setup-unchanged-manager",
          project_id: initialized.id,
          state: "discovery",
          discovery_attempt_id: "setup-unchanged-manager-attempt",
          manager_control: {
            hold: {
              id: "stopped-manager",
              state: "held",
              requested_operation_id: "stop-manager",
              created_at: "2026-01-01T00:00:00Z",
              updated_at: "2026-01-01T00:00:00Z",
            },
            current: { ...config, model: "previous-discovery-model" },
            requested: config,
            effective: config,
            interrupt_requested: false,
            quiescent: true,
            next_action: {
              action: "change" as const,
              reason: "Choose the exact replacement manager profile.",
            },
          },
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: false,
          installation_source_binding_reason: "discovery",
          selected_profiles: [{
            role: "manager" as const,
            selection_state: "selected" as const,
            profile: config,
          }],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [],
          agents_file: {},
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        }}
        onChanged={() => {}}
        onViewSession={cmuxFixture}
      />,
    );
    const restart = [...document.querySelectorAll("button")].find(
      (button) => button.textContent === "Restart discovery manager",
    ) as HTMLButtonElement | undefined;
    if (!restart || restart.disabled) {
      throw new Error(
        "quiescent held manager cannot restart with the same profile",
      );
    }
    act(() => restart.click());
    await settle();
    if (
      requests.at(-1)?.action !== "change_setup_manager" ||
      (requests.at(-1)?.host_manager as Record<string, unknown>)?.model !==
        config.model
    ) {
      throw new Error(
        "restart did not preserve the exact selected manager profile",
      );
    }
    field("Exact replacement model", "gpt-5.6-terra");
    const changedManager = [...document.querySelectorAll("button")].find((
      button,
    ) => button.textContent === "Change discovery manager") as
      | HTMLButtonElement
      | undefined;
    if (!changedManager || changedManager.disabled) {
      throw new Error("changed manager profile did not enable explicit Change");
    }
    act(() => changedManager.click());
    await settle();
    const changedHostManager = requests.at(-1)?.host_manager as
      | Record<string, unknown>
      | undefined;
    if (
      requests.at(-1)?.action !== "change_setup_manager" ||
      requests.at(-1)?.setup_operation_id !== "setup-unchanged-manager" ||
      changedHostManager?.model !== "gpt-5.6-terra"
    ) {
      throw new Error(
        "enabled discovery manager Change sent the wrong profile",
      );
    }
    unmount();
    let recoveryRefreshes = 0;
    const recoveryViewedSessions: string[] = [];
    const recoveryRefreshCount = () => recoveryRefreshes;
    const recoverySession = {
      id: "setup-recovery-session-current-50",
      attempt_id: "setup-recovery-attempt",
      role: "manager" as const,
      provider: "codex" as const,
      generation: 50,
      lane_id: "default",
      status: "recovery_required",
      launch_state: "delivery_unknown",
      readiness: "unknown",
      capture_state: "idle",
      has_native_session: true,
      resume_count: 0,
      updated_at: "2026-01-01T00:00:50Z",
    };
    const oldRecoverySession = {
      ...recoverySession,
      id: "setup-recovery-session-old-49",
      generation: 49,
      status: "exited",
      launch_state: "finished",
      readiness: "idle",
      updated_at: "2026-01-01T00:00:49Z",
    };
    const setupRecovery = {
      record_id: "setup-recovery-record",
      session_id: recoverySession.id,
      attempt_id: recoverySession.attempt_id,
      task_id: "hidden-setup-task",
      task_version: 50,
      role: "manager" as const,
      validation_cell: "trip_setup_discovery" as const,
      state: "attention_required" as const,
      session_status: "recovery_required",
      attempt_status: "needs_recovery",
      task_attention: "needs_recovery",
      ownership_state: "recorded_process_verification_required" as const,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    };
    const setupRecoveryView = {
      setup_operation_id: "setup-recovery",
      project_id: initialized.id,
      state: "discovery" as const,
      discovery_attempt_id: recoverySession.attempt_id,
      target_inventory: {},
      final_files: [],
      installation_source_binding_complete: false,
      installation_source_binding_reason: "discovery",
      selected_profiles: [],
      probe_receipts: [],
      sessions: [oldRecoverySession, recoverySession],
      recoveries: [setupRecovery],
      runtime_admissions: [],
      agents_file: {},
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    };
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setupRecoveryView,
          sessions: [{
            ...recoverySession,
            status: "running",
            launch_state: "started",
            readiness: "busy_unresolved_hook_work",
            input_control: {
              owner_kind: "human" as const,
              expires_at: "9999-01-01T00:00:00Z",
            },
          }],
          recoveries: [],
        }}
        onChanged={() => {}}
        onViewSession={cmuxFixture}
      />,
    );
    if (
      !document.body.textContent?.includes(
        "waiting for keyboard control release",
      ) ||
      !document.body.textContent.includes(
        "Automatic manager progress is paused",
      ) ||
      !document.body.textContent.includes("press Ctrl-]") ||
      document.body.textContent.includes(
        "running · busy_unresolved_hook_work",
      )
    ) {
      throw new Error(
        "active setup keyboard control was not presented as the progress hold",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={setupRecoveryView}
        onChanged={() => {
          recoveryRefreshes++;
        }}
        onViewSession={async (sessionId) => {
          recoveryViewedSessions.push(sessionId);
          if (recoveryViewedSessions.length > 1) {
            return {
              state: "unknown" as const,
              message: "setup cmux create result is unknown",
              retry_available: false,
              surface: persistentSurface(
                "00000000-0000-0000-0000-000000000043",
                {
                  surface_state: "unknown" as const,
                  attachment_state: "pending" as const,
                },
              ),
            };
          }
          return cmuxFixture(sessionId);
        }}
      />,
    );
    click("View recorded output");
    await settle();
    if (
      recoveryViewedSessions.at(-1) !== recoverySession.id ||
      !document.body.textContent?.includes(
        "LLMRelay will check the recorded",
      ) ||
      !document.body.textContent.includes("resume or retry action") ||
      document.body.textContent.includes("Resume the stopped session")
    ) {
      throw new Error(
        "current setup output/recovery identity or conditional guidance drifted",
      );
    }
    // Recovery-required sessions are intentionally view-only. A second explicit
    // View may surface an unknown durable reservation, but must not turn a
    // recovery record into a keyboard-control target.
    if (
      [...document.querySelectorAll("button")].some((button) =>
        button.textContent?.includes("Take control")
      )
    ) {
      throw new Error(
        "recovery-required setup session exposed keyboard control",
      );
    }
    click("View recorded output");
    await settle();
    if (
      recoveryViewedSessions.at(-1) !== recoverySession.id
    ) {
      throw new Error(
        "discovery output did not retain its exact current session",
      );
    }
    if (
      !document.body.textContent?.includes(
        "setup cmux create result is unknown",
      )
    ) {
      throw new Error(
        `setup cmux notice missing: ${document.body.textContent}`,
      );
    }
    click("Discard unknown reservation");
    await settle();
    click("Discard unknown reservation");
    await settle();
    const setupDiscards = requests.filter((request) =>
      request.kind === "cmux_discard_unknown" &&
      request.session_id === recoverySession.id
    );
    if (
      setupDiscards.length !== 2 ||
      setupDiscards[0].operation_id !== setupDiscards[1].operation_id ||
      setupDiscards[1].surface_route_id !==
        "00000000-0000-0000-0000-000000000043"
    ) {
      throw new Error(
        "setup unknown-route retry changed its operation identity",
      );
    }
    field(
      "Recovery evidence for manager",
      "Operator observed the stopped setup invocation",
    );
    click("Check recovery and continue");
    await settle();
    if (
      requests.at(-1)?.kind !== "resolve_recovery" ||
      requests.at(-1)?.task_id !== "hidden-setup-task" ||
      requests.at(-1)?.recovery_id !== "setup-recovery-record" ||
      requests.at(-1)?.attempt_id !== recoverySession.attempt_id ||
      requests.at(-1)?.session_id !== recoverySession.id ||
      requests.at(-1)?.expected_version !== 50 ||
      requests.at(-1)?.decision !== "confirm_quiescent" ||
      recoveryRefreshCount() !== 4
    ) {
      throw new Error(
        "setup recovery click did not execute and refresh exact authority",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setupRecoveryView,
          sessions: [oldRecoverySession, {
            ...recoverySession,
            status: "exited",
            launch_state: "finished",
            readiness: "idle_candidate",
          }],
          recoveries: [],
        }}
        onChanged={() => {
          recoveryRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    if (
      !document.body.textContent?.includes(
        "first pass complete · retained resume ready",
      ) || !document.body.textContent.includes(
        "completed the first turn without spending this resume",
      )
    ) {
      throw new Error("retained setup completion state was not explained");
    }
    click("Resume the stopped session");
    await settle();
    if (
      requests.at(-1)?.kind !== "role_resume" ||
      requests.at(-1)?.session_id !== recoverySession.id ||
      requests.at(-1)?.prompt !== "" || recoveryRefreshCount() !== 5
    ) {
      throw new Error(
        "verified setup recovery did not expose exact public resume",
      );
    }
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...setupRecoveryView,
          sessions: [oldRecoverySession, {
            ...recoverySession,
            status: "exited",
            launch_state: "finished",
            readiness: "idle_candidate",
            resume_count: 1,
          }],
          recoveries: [],
        }}
        onChanged={() => {
          recoveryRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    if (
      document.body.textContent?.includes("Resume the stopped session") ||
      document.body.textContent?.includes(
        "first pass complete · retained resume ready",
      ) || !document.body.textContent?.includes(
        "Its one resume is spent; it cannot be resumed again",
      )
    ) {
      throw new Error("spent retained setup resume was presented as reusable");
    }
    unmount();
    const runtimeSession = {
      ...recoverySession,
      id: "runtime-recovery-session",
      attempt_id: "runtime-recovery-attempt",
      role: "plan_reviewer" as const,
    };
    const runtimeRecovery = {
      ...setupRecovery,
      record_id: "runtime-recovery-record",
      session_id: runtimeSession.id,
      attempt_id: runtimeSession.attempt_id,
      role: "plan_reviewer" as const,
      validation_cell: "trip_runtime_probe" as const,
      runtime_admission_id: "runtime-recovery-admission",
    };
    const runtimeRecoveryView = {
      ...setupRecoveryView,
      setup_operation_id: "setup-activated",
      state: "activated" as const,
      discovery_attempt_id: undefined,
      sessions: [runtimeSession],
      recoveries: [runtimeRecovery],
      installation_source_binding_complete: true,
      installation_source_binding_reason: "activated",
      runtime_admissions: [{
        id: "runtime-recovery-admission",
        scope_hash: "runtime-recovery-scope",
        state: "running",
        fresh_call_count: 6,
        probes: [{
          role: "plan_reviewer" as const,
          profile: config,
          profile_hash: "plan-reviewer-profile",
          project_config_revision_id: "config-1",
          project_configuration_hash: "configuration-1",
          adapter: "codex",
          adapter_hash: "adapter-1",
          capability_key: "plan-reviewer-capability-key",
          nonce: "not-rendered",
          state: "running",
          session_id: runtimeSession.id,
          session_status: "running",
          readiness: "unknown",
          has_native_session: true,
        }],
      }],
    };
    const runtimeViewedSessions: string[] = [];
    mount(
      <ProjectSetup
        project={initialized}
        setup={{ ...runtimeRecoveryView, recoveries: [setupRecovery] }}
        onChanged={() => {}}
        onViewSession={cmuxFixture}
      />,
    );
    if (
      !document.querySelector(
        'textarea[aria-label="Recovery evidence for manager"]',
      )
    ) {
      throw new Error(
        "activated setup hid unresolved recovery from an earlier invocation",
      );
    }
    unmount();
    const refreshesBeforeRuntime = recoveryRefreshCount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={runtimeRecoveryView}
        onChanged={() => {
          recoveryRefreshes++;
        }}
        onViewSession={async (sessionId) => {
          runtimeViewedSessions.push(sessionId);
          if (runtimeViewedSessions.length > 1) {
            return {
              state: "view_only" as const,
              message:
                "runtime cmux surface is ready for explicit keyboard control",
              retry_available: true,
              surface: persistentSurface(
                "00000000-0000-0000-0000-000000000044",
                { attachment_state: "live" as const },
              ),
            };
          }
          return cmuxFixture(sessionId);
        }}
      />,
    );
    click("View output");
    await settle();
    click("Take control");
    await settle();
    if (
      JSON.stringify(runtimeViewedSessions) !==
        JSON.stringify([
          runtimeSession.id,
          runtimeSession.id,
        ])
    ) {
      throw new Error(
        "runtime output did not preserve its exact current session",
      );
    }
    click("Release control");
    await settle();
    const runtimeControls = requests.filter((request) =>
      request.kind === "cmux_set_keyboard_control" &&
      request.session_id === runtimeSession.id
    );
    if (
      runtimeControls.length !== 2 ||
      JSON.stringify(runtimeControls.map((request) => request.action)) !==
        JSON.stringify(["acquire", "release"]) ||
      runtimeControls.some((request) =>
        request.surface_route_id !== "00000000-0000-0000-0000-000000000044" ||
        request.expected_binding_revision !== 1 ||
        "lease" in request || "secret" in request
      )
    ) {
      throw new Error(
        "runtime keyboard-control requests drifted from the revision-bound protocol",
      );
    }
    field(
      "Recovery evidence for plan_reviewer",
      "Operator observed the stopped runtime probe",
    );
    click("Check recovery and continue");
    await settle();
    if (
      requests.at(-1)?.kind !== "resolve_recovery" ||
      requests.at(-1)?.recovery_id !== "runtime-recovery-record" ||
      requests.at(-1)?.session_id !== runtimeSession.id ||
      requests.at(-1)?.attempt_id !== runtimeSession.attempt_id ||
      recoveryRefreshCount() !== refreshesBeforeRuntime + 5
    ) {
      throw new Error(
        "runtime admission recovery was not reachable from setup",
      );
    }
    const refreshesAfterRuntime = recoveryRefreshCount();
    unmount();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{
          ...runtimeRecoveryView,
          recoveries: [],
          runtime_admissions: [{
            ...runtimeRecoveryView.runtime_admissions[0],
            probes: [{
              ...runtimeRecoveryView.runtime_admissions[0].probes[0],
              session_status: "exited",
            }],
          }],
        }}
        onChanged={() => {
          recoveryRefreshes++;
        }}
        onViewSession={cmuxFixture}
      />,
    );
    click("Resume same native session");
    await settle();
    if (
      requests.at(-1)?.kind !== "runtime_probe_resume" ||
      requests.at(-1)?.admission_id !== "runtime-recovery-admission" ||
      requests.at(-1)?.role !== "plan_reviewer" ||
      recoveryRefreshCount() !== refreshesAfterRuntime + 1
    ) {
      throw new Error(
        "verified runtime recovery did not expose dedicated resume",
      );
    }
    unmount();
    failedRuntimeView = false;
    mount(
      <RoleSettings
        task={configured}
        sessions={[session]}
        productionRestrictions={[{
          provider: "codex",
          role: "implementer",
          status: "unverified",
          reason: "exact native validation required",
        }]}
        capabilities={[{
          provider: "codex",
          role: "implementer",
          mode: "interactive_pty",
          status: "supported",
          config_hash: "stale-complete-preparation-key",
          proof: {
            model: "gpt-5.6-sol",
            effort: "high",
            local_mcp_coverage_revision: "codex-local-mcp-coverage-v1-0.154.0",
            native_approval_ownership_revision:
              "codex-native-approval-ownership-v1",
          },
          gaps: [],
        }]}
        onChanged={() => {}}
      />,
    );
    await settle();
    if (
      !document.body.textContent?.includes("Verification required") ||
      !document.body.textContent?.includes(
        "current preparation key has not yet appeared",
      ) ||
      !document.body.textContent?.includes("Earlier legacy diagnostic evidence remains in history")
    ) {
      throw new Error(
        "stale Supported evidence with identical labels hid the exact current preparation gate",
      );
    }
    check(
      !document.body.textContent?.includes(
        "These exact agent settings passed verification.",
      ) &&
        document.body.textContent?.includes("Next step:"),
      "stale proof hid the current verification action",
    );
    unmount();
    const supportedRoles = (
      <RoleSettings
        task={configured}
        sessions={[session]}
        productionRestrictions={[{
          provider: "codex",
          role: "implementer",
          status: "unverified",
          reason: "exact native validation required",
        }]}
        capabilities={[{
          provider: "codex",
          role: "implementer",
          mode: "interactive_pty",
          status: "supported",
          config_hash: currentPreparationKey,
          proof: {
            qualification_contract: "functional-v2",
            os_confinement_attested: false,
            model: "gpt-5.6-sol",
            effort: "high",
            local_mcp_coverage_revision: "codex-local-mcp-coverage-v1-0.155.1",
            native_approval_ownership_revision:
              "codex-native-approval-ownership-v1",
          },
          gaps: [],
        }]}
        onChanged={() => {}}
      />
    );
    mount(supportedRoles);
    await settle();
    if (
      document.body.textContent?.includes("exact native validation required")
    ) {
      throw new Error(
        "exact current Supported preparation remained validation-required",
      );
    }
    const proofCopy = [...document.querySelectorAll(".role-settings article")]
      .find((row) => row.querySelector("strong")?.textContent === "Implementer")
      ?.querySelector(".compatibility-details")?.textContent;
    check(
      proofCopy?.includes("These exact agent settings passed verification.") &&
        proofCopy.includes("Functional qualification passed") &&
        proofCopy.includes("does not attest OS confinement") &&
        !proofCopy.includes("Next step:"),
      "exact current proof still advised requalification",
    );
    click("Activate task profile");
    await settle();
    if (
      requests.at(-1)?.kind !== "activate_task_profile" ||
      requests.at(-1)?.role !== "implementer" ||
      requests.at(-1)?.settings_revision !== 1 ||
      requests.at(-1)?.expected_version !== 7
    ) throw new Error("task-profile activation authority drifted");
    unmount();
    for (const contract of [undefined, "functional-v99"]) {
      preparationContract = contract;
      const beforeContractCheck = requests.length;
      mount(supportedRoles);
      await settle();
      check(!document.body.textContent?.includes("These exact agent settings passed verification.") &&
        ![...document.querySelectorAll("button")].some((button) => button.textContent === "Activate task profile") &&
        document.body.textContent?.includes(contract === undefined
          ? "Prepared contract: Legacy denial diagnostic"
          : "Prepared contract: Unknown qualification contract") &&
        requests.length === beforeContractCheck,
        "a legacy or unknown preparation borrowed current functional proof authority");
      unmount();
    }
    preparationContract = "functional-v2";

    let selectProvider: (provider: "codex" | "claude") => void = () => {};
    const CatalogRace = () => {
      const [provider, setProvider] = useState<"codex" | "claude">("codex");
      selectProvider = setProvider;
      return (
        <ModelSelector
          provider={provider}
          value="manual-exact-model"
          onChange={noop}
        />
      );
    };
    mount(<CatalogRace />);
    click("Refresh local suggestions");
    act(() => selectProvider("claude"));
    if (!codexCatalogRequests[0]) {
      throw new Error("Codex catalog request did not start");
    }
    codexCatalogRequests[0].resolve("old-codex-suggestion");
    await settle();
    if (
      !codexCatalogResolved ||
      document.body.textContent?.includes("old-codex-suggestion") ||
      findField("Exact model").value !== "manual-exact-model"
    ) {
      throw new Error(
        "provider-switch catalog response changed scoped suggestions or the exact model",
      );
    }
    act(() => selectProvider("codex"));
    click("Refresh local suggestions");
    act(() => selectProvider("claude"));
    act(() => selectProvider("codex"));
    click("Refresh local suggestions");
    if (!codexCatalogRequests[1] || !codexCatalogRequests[2]) {
      throw new Error("Codex ABA catalog requests did not both start");
    }
    codexCatalogRequests[2].resolve("latest-codex-suggestion");
    await settle();
    codexCatalogRequests[1].resolve("stale-codex-a-suggestion");
    await settle();
    if (
      !document.body.textContent?.includes("latest-codex-suggestion") ||
      document.body.textContent?.includes("old-codex-suggestion") ||
      document.body.textContent?.includes("stale-codex-a-suggestion") ||
      findField("Exact model").value !== "manual-exact-model"
    ) {
      throw new Error(
        "stale Codex-A success replaced the newer Codex-B catalog or exact model",
      );
    }
    act(() => selectProvider("claude"));
    act(() => selectProvider("codex"));
    click("Refresh local suggestions");
    act(() => selectProvider("claude"));
    act(() => selectProvider("codex"));
    click("Refresh local suggestions");
    if (!codexCatalogRequests[3] || !codexCatalogRequests[4]) {
      throw new Error(
        "Codex stale-error ABA catalog requests did not both start",
      );
    }
    codexCatalogRequests[4].resolve("latest-codex-after-error");
    await settle();
    codexCatalogRequests[3].reject(new Error("stale Codex catalog failure"));
    await settle();
    if (
      !document.body.textContent?.includes("latest-codex-after-error") ||
      document.body.textContent?.includes("stale Codex catalog failure") ||
      findField("Exact model").value !== "manual-exact-model"
    ) {
      throw new Error(
        "stale Codex error replaced the newer catalog or exact model",
      );
    }

    const terminal: Task = {
      ...configured,
      lifecycle: "done",
      archived: true,
    };
    mount(<WorkflowControls task={terminal} onChanged={() => {}} />);
    if (
      document.body.textContent?.includes("Continue") ||
      document.body.textContent?.includes("Run next")
    ) throw new Error("terminal workflow controls remained actionable");
    unmount();
    mount(
      <RoleSettings
        task={terminal}
        sessions={[{ ...session, status: "exited" }]}
        onChanged={() => {}}
      />,
    );
    if (
      [...document.querySelectorAll("button")].some((button) =>
        [
          "Edit",
          "Resume the stopped session",
          "Freeze safe plan checkpoint",
          "Request checkpoint switch",
        ].includes(button.textContent || "")
      )
    ) throw new Error("terminal history exposed role mutation or resume");
    unmount();

    const terminalHistory: Task = {
      ...terminal,
      dependencies: [{ task_id: "AJ-0", verified_at: null }],
      review_budgets: [{
        id: "budget-1",
        attempt_id: "a1",
        kind: "code",
        initial_allowance: 2,
        extension_allowance: 1,
        spent: 2,
        remaining: 1,
        version: 1,
      }],
      reviews: [{
        id: "review-1",
        kind: "code",
        candidate_hash: "candidate",
        delivery_state: "finished",
        verdict: "approved",
      }],
    };
    const terminalState = {
      schema: 2,
      generated_at: "",
      incarnation: "fixture",
      revision: "1",
      attention: [],
      projects: [project],
      tasks: [terminalHistory],
      production_role_restrictions: [],
      capabilities: [],
      active_sessions: [],
      controls: [{
        id: "proposal-1",
        attempt_id: "a1",
        kind: "transition_proposal",
        state: "proposed",
        payload: { phase: "checks" },
        updated_at: "2026-09-18T00:00:00.000Z",
      }],
      guidance: [],
      check_suites: [{
        id: "suite-1",
        project_id: "p1",
        enabled: true,
        name: "contracts",
        executable: "cargo",
      }],
      checks: [],
      switches: [],
      recovery: [],
      history: [],
      profile_sets: [],
      task_recipes: [],
      recipe_schedules: [],
      continuation_actions: [],
      decisions: [],
      instance_settings: {
        version: 1,
        auto_resume_eligible: false,
        updated_at: "",
      },
      restart_candidates: [],
      permission_requests: [],
      permission_rules: [],
      resources: {
        active_sessions: 0,
        active_controls: 0,
        queued_guidance: 0,
        running_checks: 0,
        observed_at: "",
        processes: [],
      },
    } as AppState;
    mount(
      <TaskDetail
        task={terminalHistory}
        state={terminalState}
        onClose={() => {}}
        onChanged={() => {}}
      />,
    );
    let historyText = "";
    for (const tab of ["Overview", "Changes", "Checks", "Roles", "Activity"]) {
      click(tab);
      historyText += document.body.textContent || "";
      for (
        const action of [
          "Apply proposed step",
          "Run the approved check",
          "Record",
          "Add",
          "Extend +1",
        ]
      ) {
        if (
          [...document.querySelectorAll("button")].some((button) =>
            button.textContent?.trim() === action
          )
        ) throw new Error(`terminal task exposed ${action} on ${tab}`);
      }
      if (
        document.querySelector('[aria-label="Dependency task"]') ||
        document.querySelector('[aria-label^="Integration ref for"]')
      ) throw new Error("terminal task exposed dependency mutation fields");
    }
    for (
      const historical of [
        "Earlier transition proposals",
        "contracts",
        "AJ-0",
        "2 used · 1 left",
        "Approved",
      ]
    ) {
      if (!historyText.includes(historical)) {
        throw new Error(`terminal history hid ${historical}`);
      }
    }
    unmount();

    mount(
      <ResourceStatus
        resources={{
          observed_at: "now",
          active_sessions: 3,
          running_checks: 0,
          queued_guidance: 0,
          processes: [],
          capacity: {
            policy: "up to four occupied invocations",
            occupied_global: 3,
            global_processes: 4,
            occupied_by_provider: { codex: 2, claude: 1 },
            active_invocations_per_provider: 2,
            occupied_managers: 2,
            occupied_managers_by_provider: { codex: 1, claude: 1 },
            managers_per_provider: 1,
            issued_reservations: 0,
          },
        }}
      />,
    );
    for (
      const truthful of [
        "global 3/4",
        "Codex 2/2",
        "Claude 1/2",
        "reserved 0",
        "Codex managers 1/1",
        "Claude managers 1/1",
      ]
    ) {
      if (!document.body.textContent?.includes(truthful)) {
        throw new Error(`capacity status hid ${truthful}`);
      }
    }
    unmount();

    const restoreState = {
      schema: 2,
      generated_at: "",
      incarnation: "fixture",
      revision: "1",
      attention: [],
      projects: [project],
      tasks: [task],
      production_role_restrictions: [],
      capabilities: [],
      active_sessions: [
        {
          ...session,
          id: "restore-s",
          setup_operation_id: "setup-workspace-session",
          input_control: {
            owner_kind: "human",
            expires_at: "9999-01-01T00:00:00Z",
          },
        },
        {
          ...session,
          id: "restore-s-2",
          role: "implementer",
          status: "exited",
          transcript_epoch: "recorded-epoch",
          exit_code: 1,
          exit_reason: `error: invalid model identifier gpt-missing ${
            "diagnostic context ".repeat(80)
          }`,
        },
        {
          ...session,
          id: "direct-take-s",
          role: "explorer",
        },
      ],
      controls: [],
      guidance: [],
      check_suites: [],
      checks: [],
      switches: [],
      recovery: [],
      history: [],
      profile_sets: [],
      task_recipes: [],
      recipe_schedules: [],
      continuation_actions: [{
        kind: "exact_resume",
        enabled: true,
        reason:
          "The exact retained restart session can resume after current authority rechecks.",
        owner: "human",
        operation: "restart_resume",
        binding: {
          task_id: "AJ-1",
          attempt_id: "a1",
          session_id: "restore-s",
        },
        accounting_note: "Reuses the retained native session.",
      }],
      decisions: [],
      instance_settings: {
        version: 4,
        auto_resume_eligible: false,
        updated_at: "now",
      },
      restart_candidates: [{
        session_id: "restore-s",
        attempt_id: "a1",
        task_id: "AJ-1",
        source: "planned_shutdown",
        state: "parked",
        reason: "eligible exact native binding is parked",
        result: {},
        updated_at: "now",
      }],
      permission_requests: [],
      permission_rules: [],
      resources: {
        active_sessions: 0,
        active_controls: 0,
        queued_guidance: 0,
        running_checks: 0,
        observed_at: "now",
        processes: [],
      },
    } as AppState;
    const taskOutputRequests: string[] = [];
    const directTakeViews: string[] = [];
    const directTakeControls: Array<{
      sessionId: string;
      surfaceRouteId: string;
      bindingRevision: number;
      controlRevision: number;
      action: string;
    }> = [];
    const directTakeSurface = persistentSurface(
      "00000000-0000-0000-0000-000000000046",
      { binding_revision: 17, control_revision: 23, applied_revision: 23 },
    );
    const openedSetupProjects: string[] = [];
    const textEncoder = new TextEncoder();
    const longRawOsc = new Uint8Array([
      0x9d,
      ...textEncoder.encode("SECRET-LONG-RAW-OSC".repeat(1200)),
    ]);
    const rawControlEnd = new Uint8Array([
      0x9c,
      ...textEncoder.encode("safe after long raw OSC\n"),
      0x90,
      ...textEncoder.encode("SECRET-RAW-DCS\u0007SECRET-AFTER-BEL"),
      0x9c,
      0x98,
      ...textEncoder.encode("SECRET-RAW-SOS"),
      0x9c,
      0x9f,
      ...textEncoder.encode("SECRET-RAW-APC"),
      0x9c,
      0x9e,
      ...textEncoder.encode("SECRET-RAW-PM"),
      0x9c,
      0x9b,
      ...textEncoder.encode("31mraw CSI safe\n"),
      0xc2,
    ]);
    const splitUtf8C1 = new Uint8Array([
      0x9d,
      ...textEncoder.encode("SECRET-SPLIT-UTF8-OSC"),
      0xc2,
      0x9c,
      ...textEncoder.encode("safe after raw controls\n"),
    ]);
    const escapeIntermediatesStart = new Uint8Array([
      ...textEncoder.encode("escape-left"),
      0x1b,
      0x28,
    ]);
    const escapeIntermediatesEnd = new Uint8Array([
      0x42,
      ...textEncoder.encode("escape-middle"),
      0x1b,
      0x29,
      0x30,
      ...textEncoder.encode("escape-next"),
      0x1b,
      0x23,
      0x38,
      ...textEncoder.encode("escape-safe"),
      0x7f,
      0x85,
      ...textEncoder.encode("control-filter-safe\n"),
    ]);
    const doubleEscapeStart = new Uint8Array([
      ...textEncoder.encode("double-escape-left"),
      0x1b,
    ]);
    const doubleEscapeEnd = new Uint8Array([
      0x1b,
      0x5d,
      ...textEncoder.encode("SECRET-DOUBLE-ESC-OSC"),
      0x07,
      ...textEncoder.encode("double-escape-safe\n"),
    ]);
    let restoreViewCount = 0;
    const recordedFrame = (
      sequence: number,
      encoding: "base64" | "utf8",
      data: string,
      gap = false,
    ) => ({
      epoch: "recorded-epoch",
      sequence,
      captured_at: `2026-01-01T00:00:${String(sequence).padStart(2, "0")}Z`,
      encoding,
      data,
      gap,
    });
    // The stopped implementer's saved output, served by history_page in two
    // pages; decoder state must carry across frames and the page boundary.
    historyPages["restore-s-2/recorded-epoch"] = [{
      frames: [
        recordedFrame(1, "base64", "4oI="),
        recordedFrame(2, "base64", "rBtb"),
        recordedFrame(3, "base64", "MzFtcmVkG1swbQ=="),
        recordedFrame(4, "base64", encodedBytes(longRawOsc)),
        recordedFrame(5, "base64", encodedBytes(rawControlEnd)),
        recordedFrame(6, "base64", encodedBytes(splitUtf8C1)),
        recordedFrame(7, "utf8", "\u001b]0;SECRET-OSC"),
        recordedFrame(
          8,
          "utf8",
          "-CONT\u0007\u001bPSECRET-DCS\u0007SECRET-DCS-AFTER-BEL\u001b\\\u001b_SECRET-APC\u001b\\\u001b^SECRET-PM\u001b\\\u009dSECRET-C1-OSC\u009c\u0090SECRET-C1-DCS\u009c\u009fSECRET-C1-APC\u009csafe after controls",
        ),
        recordedFrame(9, "base64", encodedBytes(doubleEscapeStart)),
      ],
      next_sequence: 9,
      has_more: true,
    }, {
      frames: [
        recordedFrame(10, "base64", encodedBytes(doubleEscapeEnd)),
        recordedFrame(11, "base64", encodedBytes(escapeIntermediatesStart)),
        recordedFrame(12, "base64", encodedBytes(escapeIntermediatesEnd)),
        recordedFrame(
          13,
          "utf8",
          "older output was retained only in part",
          true,
        ),
        recordedFrame(14, "utf8", "final retained marker"),
      ],
      next_sequence: 14,
      has_more: false,
    }];
    let selectedRecoveryTask: Task | undefined;
    mount(
      <Workspace
        state={restoreState}
        onSelect={(selected) => {
          selectedRecoveryTask = selected;
        }}
        onChanged={() => {}}
        onOpenSetup={(projectId) => openedSetupProjects.push(projectId)}
        onViewCmuxSession={async (sessionId) => {
          if (sessionId === "direct-take-s") {
            directTakeViews.push(sessionId);
            return {
              state: "view_only" as const,
              message: "direct Take received one exact fresh view route",
              retry_available: true,
              surface: directTakeSurface,
            };
          }
          taskOutputRequests.push(sessionId);
          if (sessionId === "restore-s") {
            restoreViewCount++;
          }
          if (sessionId === "restore-s" && restoreViewCount === 1) {
            throw new Error("watch attachment unavailable");
          }
          if (sessionId === "restore-s" && restoreViewCount === 2) {
            return {
              state: "view_only" as const,
              message:
                "exact persistent cmux surface is ready for explicit keyboard control",
              retry_available: true,
              surface: persistentSurface(),
            };
          }
          if (sessionId === "restore-s" && restoreViewCount >= 3) {
            return {
              state: "unknown" as const,
              message: "cmux create result is unknown",
              retry_available: false,
              surface: persistentSurface(
                "00000000-0000-0000-0000-000000000042",
                {
                  surface_state: "unknown" as const,
                  attachment_state: "pending" as const,
                },
              ),
            };
          }
          throw new Error(`a stopped session opened a cmux view: ${sessionId}`);
        }}
        onSetCmuxKeyboardControl={async (sessionId, surface, action) => {
          directTakeControls.push({
            sessionId,
            surfaceRouteId: surface.id,
            bindingRevision: surface.binding_revision,
            controlRevision: surface.control_revision,
            action,
          });
          return {
            state: "pending" as const,
            message: "exact direct keyboard-control request is pending",
            surface: {
              ...surface,
              desired_input_state: action === "acquire"
                ? "control"
                : "view_only",
              control_revision: surface.control_revision + 1,
              updated_at: "2026-09-20T00:00:00Z",
            },
          };
        }}
        onDiscardCmuxSurface={async (
          sessionId,
          surfaceRouteId,
          operationId,
        ) => {
          const response = await fetch("/api/operation", {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({
              kind: "cmux_discard_unknown",
              operation_id: operationId,
              session_id: sessionId,
              surface_route_id: surfaceRouteId,
            }),
          });
          const body = await response.json() as {
            result?: CmuxViewOutcome;
            error?: string;
          };
          if (!response.ok || !body.result) {
            throw new Error(
              body.error || "cmux discard did not return an outcome",
            );
          }
          return body.result;
        }}
      />,
    );
    if (
      !document.body.textContent?.includes("Waiting after restart") ||
      !document.body.textContent?.includes(
        "eligible exact native binding is parked",
      )
    ) {
      throw new Error(
        "restart reason was not restored",
      );
    }
    const fetchBeforePreview = globalThis.fetch;
    const previewPaths: string[] = [];
    globalThis.fetch = (async (input: string | URL | Request) => {
      previewPaths.push(String(input));
      return new Response(JSON.stringify({
        decision_schema: 1,
        snapshot: {
          captured_at: "now",
          process_inventory: "satisfied",
          boot_identity: "satisfied",
          dispatch_enabled: true,
          draining: false,
          revalidation_required: true,
          notice: "No drain or resume was requested",
        },
        sessions: [{
          classification: "fresh_only",
          can_resume_now: false,
          could_resume_after_confirmed_shutdown: false,
          decision: {
            decision_schema: 1,
            reason_code: "restart.fresh_only",
            disposition: "waiting",
            subject: { session_id: "restore-s" },
            observed_revision: {},
            prerequisites: [],
            ownership: { owner: "human", state: "recorded", binding: {} },
            control_policy: { allowed_controls: [] },
          },
        }],
      }));
    }) as typeof fetch;
    if (previewPaths.length !== 0) {
      throw new Error("restart preview was polled on render");
    }
    click("Preview restart");
    await settle();
    if (
      previewPaths.join(",") !== "/api/restart-preview" ||
      !document.body.textContent?.includes("fresh only") ||
      !document.body.textContent.includes("Cannot be resumed")
    ) {
      throw new Error(
        "explicit preview did not render its read-only classification",
      );
    }
    globalThis.fetch =
      (async (input: string | URL | Request, init?: RequestInit) => {
        if (String(input) !== "/api/operation") {
          throw new Error("resume used an unexpected route");
        }
        const request = JSON.parse(String(init?.body));
        if (request.kind !== "restart_resume" || "session_ids" in request) {
          throw new Error(
            "Resume eligible did not use its explicit bounded route",
          );
        }
        return new Response(JSON.stringify({
          result: {
            operation_id: request.operation_id,
            mode: "eligible",
            state: "queued",
            selected_ids: [],
            queued_ids: ["restore-s"],
            omitted_ids: ["restore-s-2"],
            omitted_count: 1,
            outcomes: [
              {
                session_id: "restore-s",
                state: "queued",
                reason: "serialized admission",
              },
              {
                session_id: "restore-s-2",
                state: "omitted",
                reason: "bounded batch",
              },
            ],
          },
        }));
      }) as typeof fetch;
    click("Resume eligible");
    await settle();
    if (
      !document.body.textContent?.includes(
        "1 session(s) queued to resume; 1 not resumed",
      ) ||
      !document.body.textContent.includes(
        "Manager · Existing: queued · serialized admission",
      ) ||
      !document.body.textContent.includes(
        "Implementer · Existing: omitted · bounded batch",
      ) ||
      document.body.textContent.includes("Restart resume · resumed")
    ) {
      throw new Error("bulk result hid queued or omitted work");
    }
    globalThis.fetch = fetchBeforePreview;
    if (
      !document.body.textContent.includes("Project setup session") ||
      !document.body.textContent.includes(
        "Stop or replace this session from Project setup",
      ) ||
      !document.body.textContent.includes(
        "You have keyboard control. Automatic progress waits",
      ) ||
      !document.body.textContent.includes("Ctrl-]") ||
      document.body.textContent.includes(
        "error: invalid model identifier gpt-missing",
      ) ||
      document.querySelector(".workspace-instructions")?.hasAttribute("open")
    ) {
      throw new Error(
        "workspace setup action, collapsed instructions, or exit disclosure drifted",
      );
    }
    const directTakeRow = [
      ...document.querySelectorAll(".session-tree article"),
    ]
      .find((row) =>
        row.querySelector("strong")?.textContent?.startsWith("Explorer") &&
        row.textContent?.includes("Codex")
      );
    const directTake = [...(directTakeRow?.querySelectorAll("button") || [])]
      .find((button) => button.textContent?.includes("Take control"));
    if (!directTake || (directTake as HTMLButtonElement).disabled) {
      throw new Error(
        "a running session without a surface did not expose direct Take",
      );
    }
    act(() => directTake.click());
    await settle();
    if (
      JSON.stringify(directTakeViews) !== '["direct-take-s"]' ||
      directTakeControls.length !== 1 ||
      JSON.stringify(directTakeControls[0]) !== JSON.stringify({
          sessionId: "direct-take-s",
          surfaceRouteId: "00000000-0000-0000-0000-000000000046",
          bindingRevision: 17,
          controlRevision: 23,
          action: "acquire",
        })
    ) {
      throw new Error(
        "direct Take did not View once then acquire the exact returned route and revisions",
      );
    }
    click("Open project setup controls");
    if (JSON.stringify(openedSetupProjects) !== JSON.stringify(["p1"])) {
      throw new Error("setup session did not open its project setup controls");
    }
    click("Show exit details");
    if (
      !document.body.textContent.includes(
        "error: invalid model identifier gpt-missing",
      )
    ) {
      throw new Error("exit details disclosure did not reveal the reason");
    }
    click("Hide exit details");
    if (
      document.body.textContent.includes(
        "error: invalid model identifier gpt-missing",
      )
    ) {
      throw new Error("exit details did not collapse again");
    }
    const roleResumesBeforeOutput = requests.filter((request) =>
      request.kind === "role_resume" || request.kind === "runtime_probe_resume"
    ).length;
    click("View output");
    await settle();
    if (!document.body.textContent?.includes("watch attachment unavailable")) {
      throw new Error(
        "watch request did not retain its foreground error for retry",
      );
    }
    click("View output again");
    await settle();
    click("Take control");
    await settle();
    if (
      !document.body.textContent?.includes("Exit code 1") ||
      !document.body.textContent?.includes("Discard unknown reservation")
    ) {
      throw new Error(
        "session exit reason or explicit unknown-reservation action was hidden",
      );
    }
    click("Discard unknown reservation");
    await settle();
    if (
      !document.body.textContent?.includes("cmux discard response was lost")
    ) {
      throw new Error("ambiguous discard did not retain its retry action");
    }
    click("Discard unknown reservation");
    await settle();
    const discards = requests.filter((request) =>
      request.kind === "cmux_discard_unknown" &&
      request.session_id === "restore-s"
    );
    const discard = discards.at(-1);
    if (
      JSON.stringify(taskOutputRequests) !==
        JSON.stringify(["restore-s", "restore-s", "restore-s"]) ||
      discard?.surface_route_id !== "00000000-0000-0000-0000-000000000042" ||
      discard?.session_id !== "restore-s" ||
      discards.length !== 2 ||
      discards[0].operation_id !== discards[1].operation_id ||
      !document.body.textContent?.includes("unknown reservation discarded") ||
      requests.filter((request) =>
          request.kind === "role_resume" ||
          request.kind === "runtime_probe_resume"
        ).length !== roleResumesBeforeOutput
    ) {
      throw new Error(
        "task cmux view, retry, or read-only recorded-history contract drifted",
      );
    }
    const implementerSession = [
      ...document.querySelectorAll(".session-tree article"),
    ]
      .find((row) =>
        row.querySelector("strong")?.textContent?.startsWith("Implementer") &&
        row.textContent?.includes("Codex")
      );
    const recordedView = [
      ...(implementerSession?.querySelectorAll("button") || []),
    ]
      .find((button) =>
        button.textContent?.includes("View recorded output")
      );
    const sessionMutationsBeforeHistory = requests.filter((request) =>
      !String(request.kind).startsWith("history_")
    ).length;
    act(() => recordedView!.click());
    await settle();
    const firstPage = requests.filter((request) =>
      request.kind === "history_page"
    );
    if (
      firstPage.length !== 1 || firstPage[0].session_id !== "restore-s-2" ||
      firstPage[0].transcript_epoch !== "recorded-epoch" ||
      firstPage[0].after_sequence !== 0 ||
      !document.body.textContent?.includes("More saved output is available")
    ) {
      throw new Error(
        "the stopped reader did not request its exact first page",
      );
    }
    click("Load all remaining output");
    await settle();
    if (
      !document.body.textContent?.includes("€red") ||
      !document.body.textContent?.includes("safe after controls") ||
      !document.body.textContent?.includes("safe after raw controls") ||
      !document.body.textContent?.includes("raw CSI safe") ||
      !document.body.textContent?.includes(
        "double-escape-leftdouble-escape-safe",
      ) ||
      !document.body.textContent?.includes(
        "escape-leftescape-middleescape-nextescape-safecontrol-filter-safe",
      ) ||
      document.body.textContent?.includes("Bescape-middle") ||
      document.body.textContent?.includes("0escape-next") ||
      document.body.textContent?.includes("8escape-safe") ||
      document.body.textContent?.includes("\u007f") ||
      document.body.textContent?.includes("\u0085") ||
      document.body.textContent?.includes("SECRET-") ||
      !document.body.textContent.includes("recorded output gap") ||
      !document.body.textContent.includes("final retained marker") ||
      !document.body.textContent.includes(
        "Showing all saved output. It ends at frame 14.",
      )
    ) {
      throw new Error(
        "stopped recorded output did not reach its final retained frame safely",
      );
    }
    // Reading saved output is read-only: no cmux view, keyboard lease or
    // other request is made for the stopped session.
    if (
      taskOutputRequests.includes("restore-s-2") ||
      requests.filter((request) => !String(request.kind).startsWith("history_"))
          .length !== sessionMutationsBeforeHistory ||
      [...(implementerSession?.querySelectorAll("button") || [])]
        .some((button) => button.textContent?.includes("Take control"))
    ) {
      throw new Error(
        "reading stopped output opened a live route or sent a mutation",
      );
    }
    click("Close recorded output");
    if (document.querySelector(".session-history")) {
      throw new Error("Close recorded output did not hide the reader");
    }
    const checkbox = document.querySelector<HTMLInputElement>(
      'input[type="checkbox"]',
    )!;
    act(() => checkbox.click());
    await settle();
    if (
      requests.at(-1)?.kind !== "set_auto_resume" ||
      requests.at(-1)?.expected_version !== 4 ||
      requests.at(-1)?.enabled !== true
    ) throw new Error("versioned auto-resume setting was not submitted");
    click("Open task: Existing");
    if (selectedRecoveryTask?.id !== "AJ-1") {
      throw new Error("restart candidate did not open its exact task recovery");
    }
    unmount();
    mount(
      <TaskDetail
        task={selectedRecoveryTask}
        state={restoreState}
        onClose={noop}
        onChanged={noop}
      />,
    );
    click("Resume after restart");
    await settle();
    if (
      requests.at(-1)?.kind !== "restart_resume" ||
      JSON.stringify(requests.at(-1)?.session_ids) !== '["restore-s"]'
    ) {
      throw new Error(
        "projected retained restart action did not submit its exact session ID",
      );
    }
    unmount();
    mount(
      <Workspace
        state={restoreState}
        onSelect={() => {}}
        onChanged={() => {}}
      />,
    );
    const workspaceSection = () =>
      document.querySelector(
        '[aria-label="Workspace task section"] [aria-pressed="true"]',
      )?.textContent;
    click("Completed");
    unmount();
    mount(
      <Workspace
        state={restoreState}
        onSelect={() => {}}
        onChanged={() => {}}
      />,
    );
    if (!workspaceSection()?.startsWith("Completed")) {
      throw new Error("workspace task section did not survive remount");
    }
    click("Active");
    unmount();

    const raceOpen = persistentSurface(
      "00000000-0000-0000-0000-000000000047",
      { updated_at: "2026-09-20T00:00:09Z" },
    );
    const raceState = (surface: CmuxSessionSurface) =>
      ({
        ...restoreState,
        generated_at: surface.updated_at,
        active_sessions: [{
          ...session,
          id: "workspace-race-s",
          role: "explorer",
          updated_at: surface.updated_at,
          cmux_surface: surface,
        }],
        restart_candidates: [],
      }) as AppState;
    const raceLost = {
      ...raceOpen,
      updated_at: "2026-09-20T00:00:10Z",
      surface_state: "lost" as const,
      desired_input_state: "view_only" as const,
      actual_input_state: "lost" as const,
      last_error: "fixture validated cmux loss observation",
    };
    await verifyDeferredCmuxView(
      (surface, onView) => (
        <Workspace
          state={raceState(surface)}
          onSelect={noop}
          onChanged={noop}
          onViewCmuxSession={onView}
        />
      ),
      raceOpen,
      raceLost,
    );
    unmount();

    const reviewing: Task = {
      ...task,
      lifecycle: "awaiting_review",
      active_attempt: {
        id: "a1",
        phase: "awaiting_human_review",
        status: "running",
        base_revision: "abc",
        candidate_hash: "candidate",
      },
    };
    mount(<ReviewPanel task={reviewing} onChanged={() => {}} />);
    field("Review or rework feedback", "Fix the exact edge case");
    click("Request rework");
    await settle();
    if (
      requests.at(-1)?.kind !== "human_review" ||
      requests.at(-1)?.decision !== "request_changes" ||
      requests.at(-1)?.expected_version !== 7 ||
      requests.at(-1)?.carry_plan_approval !== false
    ) throw new Error("rework target, version, or explicit carry drifted");
    unmount();
    mount(<ReviewPanel task={reviewing} onChanged={() => {}} />);
    click("Accept result");
    await settle();
    if (
      requests.at(-1)?.decision !== "accept" ||
      requests.at(-1)?.task_id !== "AJ-1" ||
      requests.at(-1)?.attempt_id !== "a1"
    ) throw new Error("accept target drifted");
    unmount();

    const state = {
      schema: 2,
      generated_at: "",
      incarnation: "fixture",
      revision: "1",
      attention: [],
      projects: [project],
      tasks: [task],
      production_role_restrictions: [],
      capabilities: [],
      active_sessions: [],
      controls: [],
      guidance: [{ id: "g1", body: "wait", state: "queued" }, {
        id: "g2",
        body: "sent",
        state: "submitted",
      }, { id: "g3", body: "seen", state: "acknowledged" }],
      check_suites: [],
      checks: [],
      switches: [],
      recovery: [],
      history: [],
      profile_sets: [],
      task_recipes: [],
      recipe_schedules: [],
      continuation_actions: [],
      decisions: [],
      instance_settings: {
        version: 1,
        auto_resume_eligible: false,
        updated_at: "",
      },
      restart_candidates: [],
      permission_requests: [],
      permission_rules: [],
      resources: {
        active_sessions: 0,
        active_controls: 0,
        queued_guidance: 1,
        running_checks: 0,
        observed_at: "",
        processes: [],
      },
    } as AppState;
    mount(
      <AttentionInbox
        state={state}
        onNavigate={() => undefined}
        onChanged={() => {}}
      />,
    );
    for (
      const label of [
        "Waiting for the agent to pause",
        "Accepted as a native turn",
        "Explicitly acknowledged",
      ]
    ) {
      if (!document.body.textContent?.includes(label)) {
        throw new Error(`${label} guidance state hidden`);
      }
    }
    rerender(
      <AttentionInbox
        state={{
          ...state,
          guidance: [{
            id: "worker-reminder",
            role_generation_id: "implementer-generation",
            body:
              "Report reminder 1 of 2. 1 of 2 reservations spent for this agent generation.",
            state: "written_awaiting_submit",
          }],
        }}
        onNavigate={() => undefined}
        onChanged={() => {}}
      />,
    );
    check(
      document.querySelector(".guidance ul")?.textContent?.includes(
        "Typed into the agent's input; waiting for native submission",
      ) && document.body.textContent?.includes("1 of 2 reservations spent"),
      "the worker reminder hid its spent reservation or implied native submission before acceptance",
    );
    rerender(
      <AttentionInbox
        state={{
          ...state,
          guidance: [{
            id: "worker-reminder",
            role_generation_id: "implementer-generation",
            body:
              "Report reminder 1 of 2. 1 of 2 reservations spent for this agent generation.",
            state: "submitted",
          }],
        }}
        onNavigate={() => undefined}
        onChanged={() => {}}
      />,
    );
    check(
      document.body.textContent?.includes("Accepted as a native turn") &&
        !document.body.textContent?.includes("Explicitly acknowledged") &&
        !document.body.textContent?.includes("not yet confirmed as accepted"),
      "an accepted worker turn still asked for manager acknowledgement or hid native acceptance",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("T19 permission inbox scopes exact actions, refreshes conflicts, and revokes", async () => {
  const requests: Record<string, unknown>[] = [];
  const selections: Array<[string, string | undefined]> = [];
  let conflict = false;
  let protocolConflict = false;
  let changed = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return protocolConflict
        ? new Response(
          JSON.stringify({
            error: "protocol mismatch",
            protocol_error: {
              reason: "incompatible_generation",
              observed_generation: 1,
              expected_generation: 2,
              guidance: "Reload the dashboard for the matching protocol.",
            },
          }),
          { status: 409 },
        )
        : conflict
        ? new Response(JSON.stringify({ error: "stale request" }), {
          status: 409,
        })
        : new Response(JSON.stringify({ result: { state: "applied" } }));
    }) as typeof fetch;
  const decidedAt = "2026-09-13T18:30:00.000Z";
  const deliveredAt = "2026-09-13T18:30:01.000Z";
  const unknownAt = "2026-09-13T18:30:02.000Z";
  const permission = {
    id: "permission-1",
    project_id: "p1",
    task_id: "AJ-1",
    attempt_id: "a1",
    session_id: "session-1",
    role_generation_id: "generation-1",
    role: "implementer",
    provider: "codex",
    native_session_id: "native-1",
    tool_name: "shell",
    input: {
      command: "./gradlew build",
      cwd: "/managed/a1",
      sandbox_permissions: "require_escalated",
    },
    requested_access: { sandbox_permissions: "require_escalated" },
    command_display: "./gradlew build",
    family_preview: {
      session: {
        lifetime: "session",
        command_family: "./gradlew with all arguments",
        arguments: "all",
        provider: "codex",
        role: "implementer",
        native_session: "native-1",
        worktree: "/managed/a1",
        coverage: "this exact managed role/native session and worktree",
        configuration_binding:
          "The complete validated frozen configuration fingerprint must remain compatible, including model and effort.",
        warning:
          "The requested rule trusts this executable family with all current and future arguments. The enforced Codex profile remains active; Codex Implementer still requires exact current native validation. Native approvals may be reused without an inbox request, and app Revoke affects app-owned rules only. This request does not itself establish provider capability or production support.",
      },
      project: {
        lifetime: "project",
        command_family: "./gradlew with all arguments",
        arguments: "all",
        provider: "codex",
        role: "implementer",
        registered_root: "/registered",
        coverage: "current and future ready engine-owned worktrees",
        configuration_binding:
          "The complete validated frozen configuration fingerprint must remain compatible, including model and effort.",
        warning:
          "The requested rule trusts this executable family with all current and future arguments. The enforced Codex profile remains active; Codex Implementer still requires exact current native validation. Native approvals may be reused without an inbox request, and app Revoke affects app-owned rules only. This request does not itself establish provider capability or production support.",
      },
    },
    created_at: new Date().toISOString(),
    deadline_at: new Date(Date.now() + 60_000).toISOString(),
    state: "pending",
    actionable: true,
    native_correlation_available: true,
    native_resolution: null,
    revision: 4,
    delivery_state: "not_reserved",
  } as const;
  const state = {
    schema: 3,
    generated_at: "",
    incarnation: "fixture",
    revision: "1",
    attention: [],
    projects: [project],
    tasks: [{ ...task, permission_waiting: true }],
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
    profile_sets: [],
    task_recipes: [],
    recipe_schedules: [],
    continuation_actions: [],
    decisions: [],
    instance_settings: {
      version: 1,
      auto_resume_eligible: false,
      updated_at: "",
    },
    restart_candidates: [],
    resources: {
      active_sessions: 1,
      active_controls: 0,
      queued_guidance: 0,
      running_checks: 0,
      observed_at: "",
      processes: [],
    },
    permission_requests: [
      permission,
      {
        ...permission,
        id: "permission-reserved",
        state: "approved_once",
        actionable: false,
        revision: 6,
        decision_kind: "approve_once",
        decision_actor: "authenticated_human",
        decision_reason: "approved for this exact action",
        decided_at: decidedAt,
        delivery_state: "reserved",
        delivery_reserved_at: decidedAt,
        reserved_behavior: "allow",
      },
      {
        ...permission,
        id: "permission-delivered",
        state: "approved_rule",
        actionable: false,
        revision: 8,
        decision_kind: "matching_rule",
        decision_actor: "human_rule",
        decision_reason: "matched active human-created command-family rule",
        decided_at: decidedAt,
        matching_rule_id: "rule-1",
        delivery_state: "delivered",
        delivery_reserved_at: decidedAt,
        reserved_behavior: "allow",
        delivered_at: deliveredAt,
        delivery_reason:
          "response bytes written and flushed to the authenticated local hook connection; native command execution is not proven",
      },
      {
        ...permission,
        id: "permission-unknown",
        state: "approved_once",
        actionable: false,
        revision: 7,
        decision_kind: "approve_once",
        decision_actor: "authenticated_human",
        decided_at: decidedAt,
        delivery_state: "unknown",
        delivery_reserved_at: decidedAt,
        reserved_behavior: "allow",
        delivery_unknown_at: unknownAt,
        delivery_reason: "socket write or flush failed; replay is prohibited",
      },
    ],
    permission_rules: [{
      id: "rule-1",
      provider: "codex",
      project_id: "p1",
      role: "implementer",
      lifetime: "session",
      session_id: "session-1",
      display_family: "./gradlew with all arguments",
      scope: {
        registered_root: "/registered",
        repository_identity: "git:/registered/.git",
        worktree: "/managed/a1",
        executable_kind: "project_relative",
        executable: "gradlew",
        policy_fingerprint: "permission-policy-v3",
        native_session: "native-1",
        coverage: "this exact managed role/native session and worktree",
        configuration_binding:
          "The complete validated frozen configuration fingerprint must remain compatible, including provider executable version, hook and security policy, launch arguments and environment keys, model, and effort.",
      },
      created_at: new Date().toISOString(),
      use_count: 2,
      revision: 3,
    }],
  } as AppState;
  try {
    mount(
      <ApprovalInbox
        state={state}
        onSelect={(selected, sessionId) =>
          selections.push([selected.id, sessionId])}
        onChanged={() => changed++}
      />,
    );
    document.querySelector<HTMLButtonElement>(".approval-request .link-button")!
      .click();
    if (
      JSON.stringify(selections) !== JSON.stringify([["AJ-1", "session-1"]])
    ) throw new Error("permission request selected the wrong task or session");
    const completeInput = [...document.querySelectorAll("details")].find((
      item,
    ) => item.textContent?.includes("Complete structured input"))!;
    completeInput.querySelector<HTMLElement>("summary")!.click();
    if (
      !completeInput.open ||
      !completeInput.textContent?.includes("sandbox_permissions") ||
      !completeInput.textContent?.includes("/managed/a1")
    ) {
      throw new Error(
        "complete structured permission input was not expandable",
      );
    }
    const actions = [...document.querySelectorAll(".approval-actions button")]
      .map((button) => button.textContent?.trim());
    if (
      JSON.stringify(actions) !== JSON.stringify([
        "Approve once",
        "Always approve matching actions",
        "Deny",
      ])
    ) {
      throw new Error(
        "permission request did not expose exactly three actions",
      );
    }
    const opener = findButton("Always approve matching actions");
    act(() => { opener.focus(); opener.click(); });
    if (requests.length !== 0) {
      throw new Error("opening the project suggestion submitted a decision");
    }
    if (
      !document.body.textContent?.includes("future ready engine-owned") ||
      !document.body.textContent?.includes("Project (recommended)") ||
      !document.body.textContent?.includes("changed filenames, counts") ||
      !document.body.textContent?.includes("/registered")
    ) throw new Error("recommended Project scope preview was not explicit");
    const scope = document.querySelector<HTMLSelectElement>(
      '[aria-label="Always approval lifetime"]',
    )!;
    if (scope.value !== "project") {
      throw new Error("Project scope was not the backend-backed default");
    }
    const dialog = scope.closest('[role="dialog"]')!;
    const last = dialog.querySelector<HTMLElement>("summary")!;
    for (const element of dialog.querySelectorAll<HTMLElement>("select, input, button, summary")) {
      Object.defineProperty(element, "getClientRects", { configurable: true, value: () => [{}] });
    }
    check(document.activeElement === scope, "approval scope did not receive initial focus");
    act(() => scope.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true })));
    check(document.activeElement === last, "Shift+Tab escaped the approval dialog");
    act(() => last.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true })));
    check(document.activeElement === scope, "Tab escaped the approval dialog");
    act(() => scope.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })));
    check(!dialog.isConnected && document.activeElement === opener && requests.length === 0,
      "Escape did not restore the approval opener or sent a decision");
    click("Always approve matching actions");
    const reopenedScope = findSelect("Lifetime");
    change(reopenedScope, "session");
    if (
      !document.body.textContent?.includes(
        "this exact managed role/native session and worktree",
      ) || !document.body.textContent?.includes("/managed/a1")
    ) throw new Error("selectable Session scope preview was not explicit");
    if (requests.length !== 0) {
      throw new Error(
        "switching scope submitted a decision before confirmation",
      );
    }
    const audit = document.body.textContent || "";
    for (
      const expected of [
        "authenticated_human",
        "human_rule",
        "rule-1",
        new Date(decidedAt).toLocaleString(),
        "response reserved",
        "response delivered",
        "response unknown",
        "does not prove the command ran",
        "provider executable version, hook and security policy",
        "used 2 times",
        "Codex Implementer still requires exact current native validation",
        "may reuse an approval it already has",
        "change the agent's own approvals",
      ]
    ) {
      if (!audit.includes(expected)) {
        throw new Error(`permission audit omitted ${expected}`);
      }
    }
    click("Confirm always approval");
    await settle();
    if (
      requests.at(-1)?.kind !== "decide_permission" ||
      requests.at(-1)?.request_id !== "permission-1" ||
      requests.at(-1)?.expected_revision !== 4 ||
      requests.at(-1)?.decision !== "always_approve" ||
      requests.at(-1)?.lifetime !== "session"
    ) throw new Error("always approval target, revision, or scope drifted");
    click("Revoke");
    await settle();
    if (
      requests.at(-1)?.kind !== "revoke_permission_rule" ||
      requests.at(-1)?.rule_id !== "rule-1" ||
      requests.at(-1)?.expected_revision !== 3
    ) throw new Error("rule revocation target drifted");
    conflict = true;
    click("Approve once");
    await settle();
    if (
      changed < 3 ||
      !document.body.textContent?.includes("State was refreshed")
    ) throw new Error("stale decision did not request a conflict refresh");
    conflict = false;
    protocolConflict = true;
    const changesBeforeProtocol = changed;
    const requestsBeforeProtocol = requests.length;
    click("Approve once");
    await settle();
    if (
      changed !== changesBeforeProtocol ||
      requests.length !== requestsBeforeProtocol + 1 ||
      !document.body.textContent?.includes(
        "Reload the dashboard for the matching protocol.",
      ) ||
      document.body.textContent?.includes("The request changed in another view")
    ) {
      throw new Error(
        "protocol refusal entered the ordinary 409 revision branch",
      );
    }
    unmount();
    protocolConflict = false;
    conflict = false;
    const serviceCheck: TripTaskVerification = {
      attempt_id: "a1",
      selected_revision: 2,
      check_id: "focused-check",
      required: true,
      candidate_hash: "candidate",
      exact_command_hash: "command-hash",
      scope_hash: "scope-hash",
      command: {
        kind: "structured_argv",
        executable: "./gradlew",
        arguments: ["test", "--tests", "Focused"],
        cwd: ".",
      },
      authorization: {
        once_available: false,
        reusable: false,
        family: false,
        authorized: false,
        action_state: "actionable",
        state: "pending",
        source: "service_check",
        family_preview: {
          source: "service_check",
          command_family: "./gradlew with all arguments",
          current_arguments: ["test", "--tests", "Focused"],
          repository_identity: "git:/registered/.git",
          worktree: "/managed/a1",
          warning:
            "Selection, candidate, inputs, freshness, and build ownership remain mandatory.",
        },
      },
    };
    const serviceState = {
      ...state,
      permission_requests: [],
      trip_checks: [{
        id: "focused-check",
        project_id: "p1",
        config_revision_id: "config-1",
        check_key: "focused",
        category: "focused",
        command_kind: "structured_argv",
        executable: "./gradlew",
        arguments: ["test", "--tests", "Focused"],
        cwd: ".",
        timeout_seconds: 60,
        acceptance_rows: ["focused behavior"],
        relevant_inputs: ["src/focused.ts"],
        invalidation: {},
        original_text: "./gradlew test --tests Focused",
        enabled: true,
      }],
      trip_task_verification: [serviceCheck, {
        ...serviceCheck,
        check_id: "planning-history-check",
        authorization: {
          ...serviceCheck.authorization,
          action_state: "inactive",
          inactive_reason: "Decisions are available only during checks.",
        },
      }, {
        ...serviceCheck,
        check_id: "fresh-check",
        authorization: {
          ...serviceCheck.authorization,
          action_state: "current_receipt",
        },
      }],
    } as AppState;
    mount(
      <ApprovalInbox
        state={serviceState}
        onSelect={() => {}}
        onChanged={() => changed++}
      />,
    );
    const serviceText = document.body.textContent || "";
    if (document.querySelectorAll(".approval-request").length !== 1) {
      throw new Error("service-check inbox included non-actionable history");
    }
    for (
      const expected of [
        "Verification check waiting to run",
        "Service-owned selected check",
        "./gradlew with all arguments",
        "git:/registered/.git",
      ]
    ) {
      if (!serviceText.includes(expected)) {
        throw new Error(`service-check inbox omitted ${expected}`);
      }
    }
    click("Always approve matching actions");
    await settle();
    if (
      requests.at(-1)?.kind !== "trip" ||
      requests.at(-1)?.action !== "authorize_check" ||
      requests.at(-1)?.decision !== "approved" ||
      requests.at(-1)?.lifetime !== "family" ||
      requests.at(-1)?.scope_hash !== "scope-hash"
    ) {
      throw new Error(
        "service-check family decision lost exact selection scope",
      );
    }
    unmount();

    const approvedState = {
      ...serviceState,
      trip_task_verification: [{
        ...serviceCheck,
        authorization: {
          ...serviceCheck.authorization,
          authorized: true,
          once_available: true,
          state: "approved_once",
        },
      }],
    } as AppState;
    mount(
      <TaskDetail
        task={task}
        state={approvedState}
        onClose={() => {}}
        onChanged={() => changed++}
      />,
    );
    click("Checks");
    const approvedButton = [
      ...document.querySelectorAll<HTMLButtonElement>("button"),
    ].find((button) => button.textContent === "Allowed for this version");
    if (!approvedButton?.disabled) {
      throw new Error(
        "recorded check approval was not visible or offered duplicate approval",
      );
    }
    const approvedRun = [...document.querySelectorAll<HTMLButtonElement>(
      ".verification-row > .button-row button",
    )][0];
    if (approvedRun.disabled) {
      throw new Error("approved current check did not enable Run");
    }
    unmount();

    const inactiveState = {
      ...serviceState,
      trip_task_verification: [{
        ...serviceCheck,
        authorization: {
          ...serviceCheck.authorization,
          family: true,
          authorized: true,
          state: "approved_family",
          action_state: "inactive",
          inactive_reason: "Decisions are available only during checks.",
        },
      }],
    } as AppState;
    mount(
      <TaskDetail
        task={task}
        state={inactiveState}
        onClose={() => {}}
        onChanged={() => changed++}
      />,
    );
    click("Checks");
    const inactiveActions = [...document.querySelectorAll<HTMLButtonElement>(
      ".service-check-permission .approval-actions button",
    )];
    if (
      inactiveActions.length !== 3 ||
      inactiveActions.some((button) => !button.disabled) ||
      !document.body.textContent?.includes(
        "Decisions are available only during checks.",
      )
    ) throw new Error("inactive service-check controls were not truthful");
    const inactiveRun = [...document.querySelectorAll<HTMLButtonElement>(
      ".verification-row > .button-row button",
    )][0];
    const inactiveRequestCount = requests.length;
    if (!inactiveRun.disabled) {
      throw new Error("inactive authorized check exposed Run");
    }
    inactiveRun.click();
    await settle();
    if (requests.length !== inactiveRequestCount) {
      throw new Error("inactive authorized Run submitted an operation");
    }
    unmount();

    const matchedState = {
      ...serviceState,
      trip_task_verification: [{
        ...serviceCheck,
        authorization: {
          ...serviceCheck.authorization,
          family: true,
          authorized: true,
          action_state: "current_receipt",
          inactive_reason:
            "A fresh successful receipt already satisfies this candidate and selection; approve again here only to rerun.",
          state: "approved_family",
          matching_rule: {
            id: "service-rule-1",
            revision: 3,
            display_family: "./gradlew with all arguments",
            source: "service_check",
          },
        },
      }],
    } as AppState;
    mount(
      <TaskDetail
        task={task}
        state={matchedState}
        onClose={() => {}}
        onChanged={() => changed++}
      />,
    );
    click("Checks");
    if (!document.body.textContent?.includes("Revoke service-check rule")) {
      throw new Error("task detail hid service-check revocation");
    }
    if (
      !document.body.textContent?.includes("Run the approved check again") ||
      !document.body.textContent?.includes("Allow one more check")
    ) throw new Error("task detail hid explicit service-check rerun controls");
    const matchedFamilyApproval = [
      ...document.querySelectorAll<HTMLButtonElement>(
        ".service-check-permission .approval-actions button",
      ),
    ].find((item) => item.textContent?.includes("Always approve"));
    if (!matchedFamilyApproval?.disabled) {
      throw new Error("covered family exposed redundant approval");
    }
    click("Revoke service-check rule");
    await settle();
    if (
      requests.at(-1)?.action !== "revoke_check_permission_rule" ||
      requests.at(-1)?.rule_id !== "service-rule-1" ||
      requests.at(-1)?.expected_revision !== 3
    ) throw new Error("service-check revocation identity drifted");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("T20 durable cmux projections fence stale View results and local control", async () => {
  localStorage.clear();
  const setupSessionId = "setup-durable-session";
  const runtimeSessionId = "runtime-durable-session";
  const setupState = (surface: CmuxSessionSurface): TripSetupState => ({
    setup_operation_id: "setup-durable-card",
    project_id: initialized.id,
    state: "discovery",
    discovery_attempt_id: "setup-durable-attempt",
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: false,
    installation_source_binding_reason: "discovery",
    selected_profiles: [],
    probe_receipts: [],
    sessions: [{
      id: setupSessionId,
      attempt_id: "setup-durable-attempt",
      role: "manager",
      provider: "codex",
      generation: 1,
      lane_id: "default",
      status: "running",
      launch_state: "started",
      readiness: "running",
      capture_state: "idle",
      has_native_session: true,
      resume_count: 0,
      updated_at: surface.updated_at,
      cmux_surface: surface,
    }],
    runtime_admissions: [],
    agents_file: {},
    created_at: "2026-09-20T00:00:00Z",
    updated_at: "2026-09-20T00:00:00Z",
  });
  const runtimeState = (surface: CmuxSessionSurface): TripSetupState => ({
    setup_operation_id: "runtime-durable-card",
    project_id: initialized.id,
    state: "activated",
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: true,
    installation_source_binding_reason: "activated",
    selected_profiles: [],
    probe_receipts: [],
    sessions: [],
    runtime_admissions: [{
      id: "runtime-durable-admission",
      scope_hash: "runtime-durable-scope",
      state: "running",
      fresh_call_count: 1,
      probes: [{
        role: "explorer",
        profile: { provider: "codex", model: "gpt-5.6-terra", effort: "max" },
        profile_hash: "runtime-durable-profile",
        project_config_revision_id: "runtime-durable-config",
        project_configuration_hash: "runtime-durable-configuration",
        adapter: "llmrelay_codex",
        adapter_hash: "runtime-durable-adapter",
        capability_key: "runtime-durable-capability",
        nonce: "not-rendered",
        state: "running",
        session_id: runtimeSessionId,
        session_status: "running",
        readiness: "running",
        has_native_session: true,
        cmux_surface: surface,
      }],
    }],
    agents_file: {},
    created_at: "2026-09-20T00:00:00Z",
    updated_at: "2026-09-20T00:00:00Z",
  });
  const durableSurface = (
    id: string,
    updatedAt: string,
    changes: Partial<CmuxSessionSurface>,
  ) =>
    persistentSurface(id, {
      desired_input_state: "control",
      actual_input_state: "control",
      control_revision: 4,
      applied_revision: 3,
      updated_at: updatedAt,
      ...changes,
    });
  const cardState = () =>
    document.querySelector(".cmux-route strong")?.textContent || "";
  const assertCardState = (expected: string) => {
    if (!cardState().includes(`Terminal connection · ${expected}`)) {
      throw new Error(
        `durable cmux card rendered ${
          JSON.stringify(cardState())
        }, expected ${expected}`,
      );
    }
  };
  const assertPendingBlocksInput = () => {
    const control = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.includes("Take control"));
    if (!control?.disabled) {
      throw new Error(
        "pending durable revision allowed local keyboard control",
      );
    }
    if (
      !document.body.textContent?.includes(
        "prior durable actual state is not treated as new local input authority",
      )
    ) {
      throw new Error(
        "pending durable revision did not explain authority hold",
      );
    }
  };
  const setupCard = (
    surface: CmuxSessionSurface,
    onViewSession: (sessionId: string) => Promise<CmuxViewOutcome> =
      cmuxFixture,
  ) => (
    <ProjectSetup
      project={initialized}
      setup={setupState(surface)}
      onChanged={noop}
      onViewSession={onViewSession}
    />
  );
  const renderSetup = async (surface: CmuxSessionSurface) => {
    mount(setupCard(surface));
    await settle();
  };
  const runtimeCard = (
    surface: CmuxSessionSurface,
    onViewSession: (sessionId: string) => Promise<CmuxViewOutcome> =
      cmuxFixture,
  ) => (
    <ProjectSetup
      project={initialized}
      setup={runtimeState(surface)}
      onChanged={noop}
      onViewSession={onViewSession}
    />
  );
  const renderRuntime = async (surface: CmuxSessionSurface) => {
    mount(runtimeCard(surface));
    await settle();
  };
  const verifyLifecycle = async (
    render: (surface: CmuxSessionSurface) => Promise<void>,
    prefix: string,
  ) => {
    const pendingControl = durableSurface(
      `00000000-0000-0000-0000-0000000000${prefix}1`,
      "2026-09-20T00:00:01Z",
      {},
    );
    await render(pendingControl);
    assertCardState("pending");
    assertPendingBlocksInput();

    await render({
      ...pendingControl,
      applied_revision: 4,
      updated_at: "2026-09-20T00:00:02Z",
    });
    assertCardState("control");
    if (!document.body.textContent?.includes("Release control")) {
      throw new Error(
        "current durable control state did not reload as releasable",
      );
    }

    const pendingBlocked = durableSurface(
      pendingControl.id,
      "2026-09-20T00:00:03Z",
      { control_revision: 5, applied_revision: 4 },
    );
    await render(pendingBlocked);
    assertCardState("pending");
    assertPendingBlocksInput();
    await render({
      ...pendingBlocked,
      actual_input_state: "blocked",
      applied_revision: 5,
      updated_at: "2026-09-20T00:00:04Z",
    });
    assertCardState("blocked");

    const pendingRelease = durableSurface(
      pendingControl.id,
      "2026-09-20T00:00:05Z",
      {
        desired_input_state: "view_only",
        actual_input_state: "control",
        control_revision: 6,
        applied_revision: 5,
      },
    );
    await render(pendingRelease);
    assertCardState("pending");
    assertPendingBlocksInput();
    await render({
      ...pendingRelease,
      actual_input_state: "view_only",
      applied_revision: 6,
      updated_at: "2026-09-20T00:00:06Z",
    });
    assertCardState("view only");
    if (document.body.textContent?.includes("Release control")) {
      throw new Error("view-only durable release still exposed local control");
    }

    const lostLive = durableSurface(
      pendingControl.id,
      "2026-09-20T00:00:07Z",
      {
        surface_state: "lost",
        attachment_state: "live",
        desired_input_state: "view_only",
        actual_input_state: "lost",
        control_revision: 6,
        applied_revision: 6,
        last_error: "fixture validated cmux loss observation",
      },
    );
    await render(lostLive);
    assertCardState("lost");
    const liveRetirementActions = ["View output", "Take control"].map(
      (label) =>
        [...document.querySelectorAll<HTMLButtonElement>("button")]
          .find((button) => button.textContent?.includes(label)),
    );
    if (
      liveRetirementActions.some((button) => !button?.disabled) ||
      document.body.textContent?.includes("View fresh view-only surface") ||
      !document.body.textContent?.includes(
        "fixture validated cmux loss observation",
      ) ||
      !document.body.textContent?.includes(
        "previous terminal connection to close",
      )
    ) {
      throw new Error(
        "live loss retirement exposed replacement or hid its causal evidence",
      );
    }

    await render({
      ...lostLive,
      attachment_state: "ended",
      updated_at: "2026-09-20T00:00:08Z",
    });
    assertCardState("lost");
    const freshView = [
      ...document.querySelectorAll<HTMLButtonElement>("button"),
    ]
      .find((button) =>
        button.textContent?.includes("View fresh view-only surface")
      );
    const retiredTake = [
      ...document.querySelectorAll<HTMLButtonElement>("button"),
    ]
      .find((button) => button.textContent?.includes("Take control"));
    if (
      !freshView || freshView.disabled || !retiredTake?.disabled ||
      !document.body.textContent?.includes(
        "earlier terminal has closed",
      )
    ) {
      throw new Error(
        "durably retired loss did not expose only fresh view-only access",
      );
    }
  };
  const verifyStaleView = async (
    card: (
      surface: CmuxSessionSurface,
      onView: (sessionId: string) => Promise<CmuxViewOutcome>,
    ) => ReactNode,
    prefix: string,
    assertLost = () => assertCardState("lost"),
  ) => {
    const open = durableSurface(
      `00000000-0000-0000-0000-0000000000${prefix}9`,
      "2026-09-20T00:00:09Z",
      {
        desired_input_state: "view_only",
        actual_input_state: "view_only",
        applied_revision: 4,
      },
    );
    const lostLive = {
      ...open,
      updated_at: "2026-09-20T00:00:10Z",
      surface_state: "lost" as const,
      desired_input_state: "view_only" as const,
      actual_input_state: "lost" as const,
      last_error: "fixture validated cmux loss observation",
    };
    await verifyDeferredCmuxView(card, open, lostLive, assertLost);
    await verifyDeferredCmuxView(
      card,
      open,
      lostLive,
      assertLost,
      { ...open, updated_at: lostLive.updated_at },
    );
  };
  try {
    await verifyLifecycle(renderSetup, "5");
    await verifyLifecycle(renderRuntime, "6");
    await verifyStaleView(setupCard, "7");
    await verifyStaleView(runtimeCard, "8");
    for (const card of [setupCard, runtimeCard]) {
      unmount();
      const opening = durableSurface("opening-route", "2026-09-20T00:00:11Z", {
        surface_state: "opening",
        attachment_state: "pending",
        desired_input_state: "view_only",
        actual_input_state: "view_only",
        control_revision: 0,
        applied_revision: 0,
      });
      const view = async (): Promise<CmuxViewOutcome> => ({
        state: "pending",
        message: "Opening",
        retry_available: false,
        surface: opening,
      });
      mount(
        card({
          ...opening,
          id: "prior-route",
          surface_state: "retired",
          attachment_state: "ended",
          updated_at: "2026-09-20T00:00:10Z",
        }, view),
      );
      click("View fresh view-only surface");
      await settle();
      rerender(
        card({
          ...opening,
          surface_state: "open",
          attachment_state: "live",
          updated_at: "2026-09-20T00:00:12Z",
        }, view),
      );
      await settle();
      assertCardState("view only");
      const take = [...document.querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent === "Take control");
      if (!take || take.disabled) {
        throw new Error(
          "completed opening response kept the live route pending",
        );
      }
    }
    unmount();
    const priorSurface = durableSurface(
      "prior-session-route",
      "2026-09-20T00:00:13Z",
      {
        desired_input_state: "view_only",
        actual_input_state: "view_only",
        applied_revision: 4,
      },
    );
    let finishPriorView: ((outcome: CmuxViewOutcome) => void) | undefined;
    const delayedView = () =>
      new Promise<CmuxViewOutcome>((resolve) => {
        finishPriorView = resolve;
      });
    mount(setupCard(priorSurface, delayedView));
    click("View output");
    await settle();
    const replacement = setupState(priorSurface);
    replacement.sessions = [{
      ...replacement.sessions[0],
      id: "replacement-session",
      cmux_surface: undefined,
    }];
    rerender(
      <ProjectSetup
        project={initialized}
        setup={replacement}
        onChanged={noop}
        onViewSession={delayedView}
      />,
    );
    await settle();
    if (document.querySelector(".cmux-route")) {
      throw new Error(
        "replacement session inherited the previous session's pending presentation",
      );
    }
    finishPriorView?.({
      state: "view_only",
      message: "Prior session",
      retry_available: false,
      surface: priorSurface,
    });
    await settle();
    if (document.querySelector(".cmux-route")) {
      throw new Error(
        "late View response attached a prior session's surface to its replacement",
      );
    }
  } finally {
    unmount();
  }
});

Deno.test("T21 ambiguous mutation transport failures preserve durable operation identity for reconciliation", async () => {
  const priorTimeout = transportTimeouts.mutation;
  const request = { kind: "retry", operation_id: "timeout-operation-id" };
  const operationIds: string[] = [];
  transportTimeouts.mutation = 5;
  globalThis.fetch =
    ((_input: string | URL | Request, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        operationIds.push(
          (JSON.parse(String(init?.body)) as { operation_id: string })
            .operation_id,
        );
        init?.signal?.addEventListener(
          "abort",
          () => reject(new Error("aborted")),
          {
            once: true,
          },
        );
      })) as typeof fetch;
  try {
    let failure: unknown;
    try {
      await command(request);
    } catch (error) {
      failure = error;
    }
    if (
      !(failure instanceof ApiError) || !failure.ambiguous ||
      failure.operationId !== request.operation_id
    ) {
      throw new Error(
        "timed-out mutation did not retain its operation identity",
      );
    }

    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        operationIds.push(
          (JSON.parse(String(init?.body)) as { operation_id: string })
            .operation_id,
        );
        return new Response(
          JSON.stringify({ result: { state: "reconciled" } }),
        );
      }) as typeof fetch;
    await command(request);
    if (
      operationIds.join(",") !== "timeout-operation-id,timeout-operation-id"
    ) {
      throw new Error(
        "reconciliation did not reuse the timed-out operation identity",
      );
    }

    const lostFetch = {
      kind: "retry",
      operation_id: "lost-fetch-operation-id",
    };
    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        operationIds.push(
          (JSON.parse(String(init?.body)) as { operation_id: string })
            .operation_id,
        );
        throw new TypeError("connection reset after mutation dispatch");
      }) as typeof fetch;
    let fetchFailure: unknown;
    try {
      await command(lostFetch);
    } catch (error) {
      fetchFailure = error;
    }
    if (
      !(fetchFailure instanceof ApiError) || !fetchFailure.ambiguous ||
      fetchFailure.operationId !== lostFetch.operation_id
    ) {
      throw new Error(
        "lost mutation fetch did not retain its operation identity",
      );
    }

    const lostResponse = {
      kind: "retry",
      operation_id: "lost-response-operation-id",
    };
    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        operationIds.push(
          (JSON.parse(String(init?.body)) as { operation_id: string })
            .operation_id,
        );
        return {
          ok: true,
          status: 200,
          statusText: "OK",
          text: async () => {
            throw new TypeError("response stream ended after server commit");
          },
        } as unknown as Response;
      }) as typeof fetch;
    let lostFailure: unknown;
    try {
      await command(lostResponse);
    } catch (error) {
      lostFailure = error;
    }
    if (
      !(lostFailure instanceof ApiError) || !lostFailure.ambiguous ||
      lostFailure.operationId !== lostResponse.operation_id
    ) {
      throw new Error(
        "lost mutation response did not retain its operation identity",
      );
    }

    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        operationIds.push(
          (JSON.parse(String(init?.body)) as { operation_id: string })
            .operation_id,
        );
        return new Response(
          JSON.stringify({ result: { state: "reconciled" } }),
        );
      }) as typeof fetch;
    await command(lostResponse);
    if (
      operationIds.join(",") !==
        "timeout-operation-id,timeout-operation-id,lost-fetch-operation-id,lost-response-operation-id,lost-response-operation-id"
    ) {
      throw new Error(
        "reconciliation did not reuse the lost-response operation identity",
      );
    }

    const functionalRequest: CapabilityRecordFunctionalProofOperation = {
      kind: "capability_record_functional_proof",
      proof: {
        qualification_contract: "functional-v2",
        operation_id: "functional-main-publication",
        session_id: "main-session",
        evidence_reference: "reviewed-native-evidence",
        main: {
          observation_request_hash: "request-hash",
          native_command: "/bin/cat -- '/owned/challenge'",
          native_session_id: "native-session",
          role_generation_id: "generation",
          observation: {
            status: "passed", binding_hash: "binding", challenge: "nonce",
            session_mode: "retained",
          },
        },
      },
    };
    const functionalBodies: string[] = [];
    globalThis.fetch = (async (_input, init) => {
      functionalBodies.push(String(init?.body));
      throw new TypeError("connection ended after functional publication dispatch");
    }) as typeof fetch;
    let functionalFailure: unknown;
    try {
      await operation(functionalRequest);
    } catch (cause) {
      functionalFailure = cause;
    }
    check(functionalFailure instanceof ApiError && functionalFailure.ambiguous &&
      functionalFailure.operationId === functionalRequest.proof.operation_id,
      "functional publication lost its authoritative nested mutation identity");
    globalThis.fetch = (async (_input, init) => {
      functionalBodies.push(String(init?.body));
      return new Response(JSON.stringify({ result: { status: "supported" } }));
    }) as typeof fetch;
    await operation(functionalRequest);
    check(functionalBodies.length === 2 && functionalBodies.every((body) =>
      body === JSON.stringify(functionalRequest)),
      "functional publication reconciliation changed its proof or request identity");

    let genericRecoveryRefreshes = 0;
    mount(
      <RecoveryPanel
        task={task}
        records={[{
          id: "settled-graceful-stop",
          attempt_id: "a1",
          state: "resolved_graceful_stop_quiescent",
          detail: {
            kind: "graceful_stop_deadline",
          },
        }]}
        onChanged={() => {
          genericRecoveryRefreshes++;
        }}
      />,
    );
    if (document.body.textContent?.includes("Recovery decision")) {
      throw new Error(
        "settled exact recovery was still rendered as actionable",
      );
    }
    unmount();
    mount(
      <RecoveryPanel
        task={task}
        records={[{
          id: "historical-control-failure",
          attempt_id: "a1",
          state: "attention_required",
          detail: {
            kind: "control_failure",
            control_id: "rejected-control",
          },
        }]}
        onChanged={() => {
          genericRecoveryRefreshes++;
        }}
      />,
    );
    if (
      document.body.textContent?.includes("Check recovery and continue") ||
      document.body.textContent?.includes("Verify and cancel")
    ) {
      throw new Error(
        "recordless historical control failure exposed guaranteed-reject recovery commands",
      );
    }
    click("Refresh to see the current state");
    if (genericRecoveryRefreshes !== 1) {
      throw new Error(
        "recordless historical control failure became actionless",
      );
    }
    unmount();
  } finally {
    transportTimeouts.mutation = priorTimeout;
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M8A protocol refusal is definitive before mutation reconciliation", async () => {
  const priorFetch = globalThis.fetch;
  let businessCalls = 0;
  let expectedGeneration = 2;
  let observedGeneration: number | null = 1;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      businessCalls++;
      const declaration = JSON.parse(
        String(new Headers(init?.headers).get("x-llmrelay-protocol")),
      );
      if (
        declaration.generation !== 1 || declaration.client_kind !== "browser" ||
        declaration.required_features[0] !== "http_operational_v1"
      ) {
        throw new Error("business request omitted the protocol declaration");
      }
      return new Response(
        JSON.stringify({
          error: "protocol mismatch",
          protocol_error: {
            reason: "incompatible_generation",
            observed_generation: observedGeneration,
            expected_generation: expectedGeneration,
            guidance: "Reload the dashboard for the matching protocol.",
          },
        }),
        { status: 409 },
      );
    }) as typeof fetch;
  try {
    let failure: unknown;
    try {
      await command({ kind: "retry", operation_id: "protocol-refused" });
    } catch (error) {
      failure = error;
    }
    if (
      !(failure instanceof ProtocolError) || failure instanceof ApiError ||
      failure.message !== "Reload the dashboard for the matching protocol." ||
      businessCalls !== 1
    ) {
      throw new Error(
        "protocol refusal became an ambiguous or replayed mutation",
      );
    }
    for (
      const [expected, observed] of [[-1, 1], [0x1_0000_0000, 1], [2, -1], [
        2,
        0x1_0000_0000,
      ]]
    ) {
      expectedGeneration = expected;
      observedGeneration = observed;
      let invalidFailure: unknown;
      try {
        await command({ kind: "retry", operation_id: "invalid-protocol-wire" });
      } catch (error) {
        invalidFailure = error;
      }
      if (
        !(invalidFailure instanceof ApiError) || invalidFailure.status !== 409
      ) {
        throw new Error(
          "out-of-range protocol generation was accepted as a structured refusal",
        );
      }
    }
    const requestCount = () => businessCalls;
    if (requestCount() !== 5) {
      throw new Error("protocol refusals triggered an automatic replay");
    }
  } finally {
    globalThis.fetch = priorFetch;
  }
});

Deno.test("M5 decision policy keeps the permitted control and explains the blocked one", async () => {
  mount(
    <WorkflowControls
      task={task}
      onChanged={() => {}}
      decision={{
        decision_schema: 1,
        reason_code: "workflow.waiting_for_exact_review",
        disposition: "waiting",
        subject: { task_id: task.id },
        observed_revision: { task_version: task.version },
        primary_blocker: {
          code: "review",
          state: "unknown",
          owner: "human",
          evidence: null,
          message: "Review evidence is not current",
        },
        prerequisites: [],
        ownership: { owner: "human", state: "awaiting_review", binding: {} },
        next_action: null,
        control_policy: { allowed_controls: ["pause_now"] },
      }}
    />,
  );
  const retry = [...document.querySelectorAll<HTMLButtonElement>("button")]
    .find((button) => button.textContent?.trim() === "Retry");
  const pause = [...document.querySelectorAll<HTMLButtonElement>("button")]
    .find((button) => button.textContent?.trim() === "Pause now");
  if (
    !retry?.disabled || pause?.disabled ||
    !document.body.textContent?.includes("Review evidence is not current")
  ) {
    throw new Error("backend policy did not disable only the refused control");
  }
  unmount();
  const requests: Record<string, unknown>[] = [];
  const priorFetch = globalThis.fetch;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(JSON.stringify({ result: { state: "ready" } }));
    }) as typeof fetch;
  try {
    const backlogTask = {
      ...task,
      lifecycle: "backlog",
      active_attempt: undefined,
    };
    const readiness: DecisionExplanation = {
      decision_schema: 1,
      reason_code: "task.backlog_readiness",
      disposition: "waiting",
      subject: { task_id: task.id },
      observed_revision: { task_version: task.version },
      primary_blocker: null,
      prerequisites: [],
      ownership: {
        owner: "human",
        state: "recorded_task_status",
        binding: { task_id: task.id, expected_task_version: task.version },
      },
      next_action: {
        operation: "make_ready",
        enabled: true,
        owner: "human",
        binding: { task_id: task.id, expected_task_version: task.version },
      },
      control_policy: { allowed_controls: ["make_ready"] },
    };
    mount(
      <WorkflowControls
        task={backlogTask}
        project={initialized}
        decision={readiness}
        onChanged={() => {}}
      />,
    );
    const ready = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.trim() === "Queue task");
    if (!ready || ready.disabled) {
      throw new Error("backend permitted Backlog action was disabled");
    }
    click("Queue task");
    await settle();
    if (
      requests.at(-1)?.kind !== "make_ready" ||
      requests.at(-1)?.task_id !== task.id ||
      requests.at(-1)?.expected_version !== task.version
    ) {
      throw new Error("Backlog action did not send exact task and version");
    }
    const single = singleAgentTask(singleAgentRun());
    const singleDraft: Task = {
      ...single,
      lifecycle: "backlog",
      active_attempt: undefined,
      workflow: { ...single.workflow!, admission_state: "draft", run: null },
    };
    mount(
      <WorkflowControls
        task={singleDraft}
        project={{ ...initialized, trip: undefined }}
        decision={{
          ...readiness,
          subject: { task_id: singleDraft.id },
          observed_revision: { task_version: singleDraft.version },
          ownership: {
            ...readiness.ownership,
            binding: {
              task_id: singleDraft.id,
              expected_task_version: singleDraft.version,
            },
          },
          next_action: {
            operation: "make_ready",
            enabled: true,
            owner: "human",
            binding: {
              task_id: singleDraft.id,
              expected_task_version: singleDraft.version,
            },
          },
        }}
        onChanged={noop}
      />,
    );
    check(
      !findButton("Queue task").disabled,
      "Single agent readiness was replaced by TRIP setup gating",
    );
    click("Queue task");
    await settle();
    check(
      requests.at(-1)?.kind === "make_ready" &&
        requests.at(-1)?.task_id === singleDraft.id &&
        requests.at(-1)?.expected_version === singleDraft.version,
      "Single agent Queue task lost its service-authoritative binding",
    );
    rerender(
      <WorkflowControls
        task={singleDraft}
        decision={{
          ...readiness,
          primary_blocker: {
            code: "task.single_agent_admission",
            state: "missing",
            owner: "human",
            evidence: null,
            message: "The selected profile is not admitted",
          },
          control_policy: {
            allowed_controls: [],
            disabled_reason_code: "task.single_agent_admission",
          },
        }}
        onChanged={noop}
      />,
    );
    check(
      findButton("Queue task").disabled,
      "a missing Single agent admission was bypassed in the UI",
    );
    unmount();
    mount(
      <WorkflowControls
        task={backlogTask}
        project={initialized}
        decision={{
          ...readiness,
          primary_blocker: {
            code: "task.six_role_settings",
            state: "missing",
            owner: "human",
            evidence: null,
            message: "Configure six app roles",
          },
          control_policy: {
            allowed_controls: [],
            disabled_reason_code: "task.six_role_settings",
          },
        }}
        onChanged={() => {}}
      />,
    );
    const blocked = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.trim() === "Queue task");
    if (!blocked?.disabled || blocked.title !== "Configure six app roles") {
      throw new Error("Backlog missing-prerequisite policy was not shown");
    }
    unmount();
    const readyTask: Task = {
      ...task,
      lifecycle: "ready",
      active_attempt: undefined,
    };
    mount(
      <WorkflowControls
        task={readyTask}
        decision={{
          ...readiness,
          reason_code: "scheduler.queue_paused",
          control_policy: { allowed_controls: ["run_next"] },
        }}
        onChanged={() => {}}
      />,
    );
    const runNext = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.trim() === "Prepare task");
    if (!runNext || runNext.disabled) {
      throw new Error("Ready Run next policy was disabled");
    }
    check(
      document.body.textContent?.includes("pauses before starting an agent"),
      "Prepare task implies immediate agent startup",
    );
    click("Prepare task");
    await settle();
    if (
      requests.at(-1)?.kind !== "control" ||
      requests.at(-1)?.action !== "run_next" ||
      requests.at(-1)?.task_id !== task.id ||
      requests.at(-1)?.expected_version !== task.version
    ) {
      throw new Error("Ready Run next lost the exact task and version");
    }
    unmount();
    mount(
      <WorkflowControls
        task={task}
        decision={{
          ...readiness,
          reason_code: "workflow.awaiting_human_plan_approval",
          control_policy: {
            allowed_controls: ["pause_after_role", "pause_now", "cancel"],
          },
        }}
        onChanged={() => {}}
      />,
    );
    click("Pause now");
    await settle();
    if (
      requests.at(-1)?.kind !== "control" ||
      requests.at(-1)?.action !== "pause_now" ||
      requests.at(-1)?.task_id !== task.id ||
      requests.at(-1)?.expected_version !== task.version
    ) {
      throw new Error("active attempt pause lost the exact task and version");
    }
    unmount();
  } finally {
    globalThis.fetch = priorFetch;
  }
});

Deno.test("T22 restore claim and freeze records submit generic recovery without a session", async () => {
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({ result: { state: "resolved_quiescent" } }),
      );
    }) as typeof fetch;
  try {
    for (
      const [kind, explanation] of [
        ["database_restore_claim", "prelaunch claim reservation"],
        ["database_restore_freeze", "interrupted local freeze"],
      ]
    ) {
      mount(
        <RecoveryPanel
          task={task}
          records={[
            {
              id: `historical-before-${kind}`,
              attempt_id: "a1",
              state: "attention_required",
              detail: { kind: "control_failure" },
            },
            {
              id: `restore-${kind}`,
              attempt_id: "a1",
              state: "attention_required",
              detail: {
                kind,
                operation_id: "restore-operation",
              },
            },
          ]}
          onChanged={() => {
            refreshes++;
          }}
        />,
      );
      if (
        !document.body.textContent?.includes(explanation) ||
        !document.body.textContent.includes(
          "Check recovery and continue",
        ) || document.body.textContent.includes("Verify and cancel")
      ) {
        throw new Error(`${kind} did not expose its generic recovery action`);
      }
      field("Recovery evidence", `operator annotation for ${kind}`);
      click("Check recovery and continue");
      await settle();
      const request = requests.at(-1);
      if (
        !request ||
        request.kind !== "resolve_recovery" ||
        request.task_id !== task.id ||
        request.attempt_id !== task.active_attempt?.id ||
        request.recovery_id !== `restore-${kind}` ||
        request.expected_version !== task.version ||
        request.decision !== "confirm_quiescent" ||
        request.evidence !== `operator annotation for ${kind}` ||
        "session_id" in request
      ) {
        throw new Error(
          `${kind} did not submit generic attempt recovery without a session`,
        );
      }
    }
    if (refreshes !== 2 || requests.length !== 2) {
      throw new Error("restore recovery actions did not refresh exactly once");
    }
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

const check = (condition: unknown, message: string) => {
  if (!condition) throw new Error(message);
};
const liveBase: AppState = {
  schema: 8,
  generated_at: "2026-09-23T00:00:00Z",
  incarnation: "service-a",
  revision: "1",
  projects: [initialized],
  tasks: [task],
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
  profile_sets: [],
  task_recipes: [],
  recipe_schedules: [],
  instance_settings: {
    version: 1,
    auto_resume_eligible: false,
    updated_at: "",
  },
  restart_candidates: [],
  permission_requests: [],
  permission_rules: [],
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
const snapshotAt = (
  incarnation: string,
  revision: string,
  overrides: Partial<AppState> = {},
): AppState => ({ ...liveBase, ...overrides, incarnation, revision });
const changedTo = (state: AppState): StateWaitResult => ({
  outcome: "state_changed",
  incarnation: state.incarnation,
  revision: state.revision,
  state,
});

Deno.test("M8A concurrent negotiation and incarnation reset fence descriptor cache", async () => {
  const priorFetch = globalThis.fetch;
  let incarnation = "m8a-reset-a";
  let businessCalls = 0;
  globalThis.fetch = (async (input: string | URL | Request) => {
    if (String(input) === "/api/state") {
      return new Response(JSON.stringify(snapshotAt(incarnation, "1")));
    }
    businessCalls++;
    return new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  try {
    await getState();
    let resolveFirst: ((response: Response) => void) | undefined;
    let descriptorCalls = 0;
    protocolFixtureResponder = () => {
      descriptorCalls++;
      return new Promise<Response>((resolve) => {
        resolveFirst = resolve;
      });
    };
    const first = command({ kind: "retry", operation_id: "m8a-first" });
    const second = command({ kind: "retry", operation_id: "m8a-second" });
    await Promise.resolve();
    check(
      descriptorCalls === 1 && businessCalls === 0,
      "concurrent operations did not share protocol discovery",
    );
    resolveFirst!(
      new Response(JSON.stringify({
        generation: 1,
        server_version: "fixture",
        instance_id: incarnation,
        supported_features: allFeatures,
      })),
    );
    await Promise.all([first, second]);
    check(
      businessCalls === 2,
      "negotiated operations did not dispatch once each",
    );
    incarnation = "m8a-reset-b";
    await getState();
    protocolFixtureResponder = () => {
      descriptorCalls++;
      return Promise.resolve(
        new Response(JSON.stringify({
          generation: 1,
          server_version: "fixture",
          instance_id: incarnation,
          supported_features: allFeatures,
        })),
      );
    };
    await command({ kind: "retry", operation_id: "m8a-third" });
    check(
      descriptorCalls === 2 && businessCalls === 3,
      "incarnation reset kept a stale descriptor or replayed a mutation",
    );
  } finally {
    protocolFixtureResponder = () => Promise.resolve(protocolFixture());
    globalThis.fetch = priorFetch;
  }
});

Deno.test("M8A a newer observed incarnation fences unresolved descriptor discovery", async () => {
  const priorFetch = globalThis.fetch;
  let stateCalls = 0;
  let businessCalls = 0;
  let resolveNewState: ((response: Response) => void) | undefined;
  let resolveOldDescriptor: ((response: Response) => void) | undefined;
  const descriptor = (instanceId: string) =>
    new Response(JSON.stringify({
      generation: 1,
      server_version: "fixture",
      instance_id: instanceId,
      supported_features: allFeatures,
    }));
  globalThis.fetch = (async (input: string | URL | Request) => {
    if (String(input) === "/api/state") {
      stateCalls++;
      if (stateCalls === 2) {
        return new Promise<Response>((resolve) => {
          resolveNewState = resolve;
        });
      }
      return new Response(JSON.stringify(snapshotAt(
        stateCalls === 1 ? "m8a-order-a" : "m8a-order-b",
        String(stateCalls),
      )));
    }
    businessCalls++;
    return new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  try {
    await getState();
    protocolFixtureResponder = () => Promise.resolve(descriptor("m8a-order-a"));
    await command({ kind: "retry", operation_id: "m8a-order-seed" });
    const newState = getState();
    await Promise.resolve();
    check(
      !!resolveNewState,
      "newer state read was not dispatched before renegotiation",
    );
    await getState();
    let descriptorCalls = 0;
    protocolFixtureResponder = () => {
      descriptorCalls++;
      return descriptorCalls === 1
        ? new Promise<Response>((resolve) => {
          resolveOldDescriptor = resolve;
        })
        : Promise.resolve(descriptor("m8a-order-c"));
    };
    const mutation = command({
      kind: "retry",
      operation_id: "m8a-order-mutation",
    });
    await Promise.resolve();
    check(
      descriptorCalls === 1 && !!resolveOldDescriptor && businessCalls === 1,
      "older descriptor discovery did not remain pending before newer state",
    );
    resolveNewState!(
      new Response(JSON.stringify(snapshotAt("m8a-order-c", "4"))),
    );
    await newState;
    resolveOldDescriptor!(descriptor("m8a-order-b"));
    await mutation;
    check(
      descriptorCalls === 2 && businessCalls === 2,
      "late older descriptor was cached or mutation replayed",
    );
    await command({ kind: "retry", operation_id: "m8a-order-next" });
    check(
      descriptorCalls === 2 && businessCalls === 3,
      "current descriptor was not cached after fenced discovery",
    );
  } finally {
    protocolFixtureResponder = () => Promise.resolve(protocolFixture());
    globalThis.fetch = priorFetch;
  }
});

Deno.test("M8A an older state observation allows bounded replacement discovery", async () => {
  const priorFetch = globalThis.fetch;
  let descriptorCalls = 0;
  let businessCalls = 0;
  globalThis.fetch = (async (input: string | URL | Request) => {
    if (String(input) === "/api/state") {
      return new Response(JSON.stringify(snapshotAt("m8a-replaced-a", "1")));
    }
    businessCalls++;
    return new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  protocolFixtureResponder = () => {
    descriptorCalls++;
    return Promise.resolve(
      new Response(JSON.stringify({
        generation: 1,
        server_version: "fixture",
        instance_id: "m8a-replaced-b",
        supported_features: allFeatures,
      })),
    );
  };
  try {
    await getState();
    descriptorCalls = 0;
    await command({ kind: "retry", operation_id: "m8a-replaced" });
    check(
      descriptorCalls === 2 && businessCalls === 1,
      "service replacement retried without a bound or dispatched a duplicate mutation",
    );
  } finally {
    protocolFixtureResponder = () => Promise.resolve(protocolFixture());
    globalThis.fetch = priorFetch;
  }
});

interface PendingRequest<T> {
  resolve: (value: T) => void;
  reject: (cause: unknown) => void;
  signal: AbortSignal;
  at: number;
}
/** Scripted transport and manual clock for the live-state lifecycle. */
function liveHarness() {
  let now = 0;
  let nextHandle = 1;
  let replyToRead: ((read: PendingRequest<AppState>) => void) | undefined;
  let replyToWait:
    | ((wait: PendingRequest<StateWaitResult>) => void)
    | undefined;
  const timers = new Map<number, { due: number; callback: () => void }>();
  const reads: PendingRequest<AppState>[] = [];
  const waits: Array<
    PendingRequest<StateWaitResult> & { cursor: StateCursor }
  > = [];
  const pending = <T,>(signal: AbortSignal) => {
    const entry: PendingRequest<T> = {
      resolve: () => {},
      reject: () => {},
      signal,
      at: now,
    };
    const promise = new Promise<T>((resolve, reject) => {
      entry.resolve = resolve;
      entry.reject = reject;
      signal.addEventListener(
        "abort",
        () => reject(new DOMException("aborted", "AbortError")),
        { once: true },
      );
    });
    return { entry, promise };
  };
  const environment: LiveEnvironment = {
    transport: {
      read: (signal) => {
        const { entry, promise } = pending<AppState>(signal);
        reads.push(entry);
        replyToRead?.(entry);
        return promise;
      },
      wait: (cursor, _timing, signal) => {
        const { entry, promise } = pending<StateWaitResult>(signal);
        waits.push({ ...entry, cursor });
        replyToWait?.(entry);
        return promise;
      },
    },
    scheduler: {
      setTimeout: (callback, delayMs) => {
        const handle = nextHandle++;
        timers.set(handle, { due: now + delayMs, callback });
        return handle;
      },
      clearTimeout: (handle) => {
        timers.delete(handle);
      },
    },
  };
  return {
    environment,
    reads,
    waits,
    /** Settles each later request immediately, or queues it when undefined. */
    replyToReads: (reply: typeof replyToRead) => {
      replyToRead = reply;
    },
    replyToWaits: (reply: typeof replyToWait) => {
      replyToWait = reply;
    },
    now: () => now,
    timerCount: () => timers.size,
    async advance(milliseconds: number) {
      const until = now + milliseconds;
      for (;;) {
        // Pending continuations must schedule their timers at the current time.
        await settle();
        const [due] = [...timers].filter(([, timer]) => timer.due <= until)
          .sort(([, left], [, right]) => left.due - right.due);
        if (!due) break;
        timers.delete(due[0]);
        now = due[1].due;
        due[1].callback();
      }
      now = until;
    },
  };
}

Deno.test("M6 live state keeps only newer snapshots, queues post-mutation reads, and fences resets", async () => {
  const live = liveHarness();
  const states: AppState[] = [];
  const controller = startLiveState({
    onState: (state) => states.push(state),
    onStatus: () => {},
  }, live.environment);
  const shown = () =>
    `${states.at(-1)?.incarnation}/${states.at(-1)?.revision}`;
  try {
    live.reads[0].resolve(snapshotAt("service-a", "9"));
    await settle();
    check(
      live.waits.length === 1 && live.waits[0].cursor.revision === "9",
      "the long poll did not start from the accepted cursor",
    );
    void controller.refresh();
    let reconciled = false;
    const afterMutation = controller.refresh().then(() => {
      reconciled = true;
    });
    void controller.refresh();
    check(
      live.reads.length === 2,
      "invalidations overlapped the in-flight read",
    );
    live.waits[0].resolve(changedTo(snapshotAt("service-a", "10")));
    await settle();
    live.reads[1].resolve(snapshotAt("service-a", "9"));
    await settle();
    check(
      shown() === "service-a/10",
      "a delayed older read replaced a newer snapshot",
    );
    check(
      live.reads.length === 3 && !reconciled,
      "the post-mutation refresh reused the read that started before it",
    );
    const rendered = states.length;
    live.waits[1].resolve(changedTo(snapshotAt("service-a", "10")));
    await settle();
    check(
      states.length === rendered,
      "a duplicated wake re-rendered its revision",
    );
    live.reads[2].resolve(snapshotAt("service-a", "10", {
      resources: { ...liveBase.resources, observed_at: "volatile" },
    }));
    await afterMutation;
    check(
      reconciled && states.at(-1)?.resources.observed_at === "volatile",
      "a same-revision read did not refresh volatile observations",
    );
    live.waits[2].resolve(
      changedTo(snapshotAt("service-a", "9007199254740993")),
    );
    await settle();
    void controller.refresh();
    live.reads[3].resolve(snapshotAt("service-a", "9007199254740992"));
    await settle();
    check(
      shown() === "service-a/9007199254740993",
      "revision order lost precision beyond Number.MAX_SAFE_INTEGER",
    );
    void controller.refresh();
    live.waits[3].resolve({
      outcome: "reset",
      incarnation: "service-b",
      revision: "2",
      state: snapshotAt("service-b", "2"),
    });
    await settle();
    live.reads[4].resolve(snapshotAt("service-a", "9007199254740999"));
    await settle();
    check(
      shown() === "service-b/2",
      "a response issued before the reset restored the retired incarnation",
    );
    check(
      live.waits.at(-1)?.cursor.incarnation === "service-b" &&
        live.waits.at(-1)?.cursor.revision === "2",
      "the long poll did not re-arm on the reset cursor",
    );
    void controller.refresh();
    live.reads[5].resolve(snapshotAt("service-a", "9223372036854775807"));
    await settle();
    check(
      shown() === "service-b/2",
      "a later answer from the retired incarnation flipped the dashboard back",
    );
    void controller.refresh();
    live.reads[6].resolve(snapshotAt("service-b", "3"));
    await settle();
    check(shown() === "service-b/3", "the retired incarnation was not fenced");
    void controller.refresh();
    live.waits[live.waits.length - 1].resolve({
      outcome: "reset",
      incarnation: "service-b",
      revision: "1",
      state: snapshotAt("service-b", "1"),
    });
    await settle();
    live.reads[7].resolve(snapshotAt("service-b", "3"));
    await settle();
    check(
      shown() === "service-b/1",
      "a read issued before a same-incarnation reset was applied",
    );
    const accepted = states.length;
    const parked = live.waits[live.waits.length - 1];
    controller.dispose();
    await controller.refresh();
    await settle();
    check(
      parked.signal.aborted && live.timerCount() === 0 &&
        live.reads.length === 8 && states.length === accepted,
      "dispose left a request, timer, or listener active",
    );
  } finally {
    controller.dispose();
  }
});

Deno.test("M6 live state backs off failures, keeps an independent watchdog, and converges without a wake", async () => {
  const live = liveHarness();
  const states: AppState[] = [];
  const statuses: LiveStatus[] = [];
  const configuredWatchdog = liveTiming.watchdogMs;
  liveTiming.watchdogMs = 300_001;
  let unboundedRejected = false;
  try {
    startLiveState({ onState: noop, onStatus: noop }, live.environment)
      .dispose();
  } catch (cause) {
    unboundedRejected = cause instanceof RangeError;
  } finally {
    liveTiming.watchdogMs = configuredWatchdog;
  }
  check(
    unboundedRejected && live.reads.length === 0,
    "an out-of-range watchdog interval was accepted",
  );
  live.replyToReads((read) =>
    read.reject(new ApiError("browser session required", 401))
  );
  const controller = startLiveState({
    onState: (state) => states.push(state),
    onStatus: (status) => statuses.push(status),
  }, live.environment);
  const latestStatus = () => statuses.at(-1);
  try {
    await live.advance(60_000);
    const readTimes = live.reads.map((read) => read.at).join(",");
    check(
      readTimes === "0,1000,3000,7000,15000,30000,31000,60000",
      `authentication failures were not bounded backoff plus watchdog: ${readTimes}`,
    );
    check(
      live.waits.length === 0 && !latestStatus()?.online &&
        latestStatus()?.error === "browser session required",
      "an unauthenticated dashboard waited or hid the failure",
    );
    live.replyToReads(undefined);
    await live.advance(1_000);
    live.reads[8].resolve(snapshotAt("service-a", "5"));
    await settle();
    check(
      latestStatus()?.online && live.waits.length === 1,
      "recovery did not resume the long poll",
    );
    live.waits[0].resolve({
      outcome: "unchanged",
      incarnation: "service-a",
      revision: "5",
    });
    await settle();
    check(
      live.waits.length === 2 && live.waits[1].cursor.revision === "5" &&
        states.length === 1,
      "a timed-out wait re-rendered or did not re-arm",
    );
    for (const revision of ["6", "7", "8"]) {
      live.waits[live.waits.length - 1].resolve(
        changedTo(snapshotAt("service-a", revision)),
      );
      await settle();
    }
    const beforeWatchdog = live.reads.length;
    await live.advance(90_000 - live.now());
    check(
      live.reads.length === beforeWatchdog + 1,
      "continuous wakes starved the watchdog",
    );
    live.reads[live.reads.length - 1].resolve(snapshotAt("service-a", "9"));
    await settle();
    check(
      states.at(-1)?.revision === "9",
      "the watchdog did not converge on an external change that sent no wake",
    );
    const offline = statuses.filter((status) => !status.online).length;
    const waits = live.waits.length;
    live.waits[waits - 1].reject(
      new ApiError("too many dashboard state waits are active", 503),
    );
    await settle();
    await live.advance(1_000);
    check(
      live.waits.length === waits + 1 &&
        live.reads.length === beforeWatchdog + 1 &&
        statuses.filter((status) => !status.online).length === offline,
      "waiter back-pressure flashed offline or triggered a read storm",
    );
    live.waits[live.waits.length - 1].reject(new TypeError("Failed to fetch"));
    await settle();
    check(
      !latestStatus()?.online && latestStatus()?.error === "Failed to fetch",
      "a lost connection was not reported",
    );
    await live.advance(2_000);
    live.reads[live.reads.length - 1].resolve(snapshotAt("service-a", "9"));
    await settle();
    check(
      latestStatus()?.online && live.waits.at(-1)?.cursor.revision === "9" &&
        live.waits.length === waits + 2,
      "reconnect did not read authoritatively before re-arming the wait",
    );
    const requests = live.reads.length + live.waits.length;
    live.replyToReads((read) => read.resolve(snapshotAt("service-a", "9")));
    live.replyToWaits((wait) => wait.reject(new ApiError("Not Found", 404)));
    live.waits[live.waits.length - 1].reject(new ApiError("Not Found", 404));
    await live.advance(60_000);
    const issued = live.reads.length + live.waits.length - requests;
    check(
      issued <= 12,
      `a service that reads but cannot wait caused a request storm: ${issued} in 60s`,
    );
  } finally {
    controller.dispose();
  }
});

const secondProject: Project = {
  ...project,
  id: "p2",
  display_name: "Second",
  trip: {
    readiness: "needs_upgrade_review",
    reason: "Upgrade review required",
    detected_installation: "compatible",
    setup_operation_id: null,
  },
};
const managerSession: Session = {
  id: "s1",
  role_generation_id: "g1",
  provider: "codex",
  status: "running",
  readiness: "idle",
  capture_state: "capturing",
  updated_at: "",
  task_id: "AJ-1",
  attempt_id: "a1",
  role: "manager",
  generation: 1,
  config_revision: 1,
  launch: {
    model: "gpt-5.6-sol",
    effort: "high",
    permission_policy: "read-only",
    security_policy: {},
  },
};
const pendingPermission: PermissionRequest = {
  id: "pr1",
  project_id: "p1",
  task_id: "AJ-1",
  attempt_id: "a1",
  session_id: "s1",
  role_generation_id: "g1",
  role: "manager",
  provider: "codex",
  native_session_id: "native-1",
  tool_name: "shell",
  input: {},
  requested_access: null,
  created_at: "2026-09-23T00:00:00Z",
  deadline_at: "2999-01-01T00:00:00Z",
  state: "pending",
  actionable: true,
  native_correlation_available: true,
  native_resolution: null,
  revision: 3,
  delivery_state: "not_reserved",
};
const railItem = (
  id: string,
  category: AttentionItem["category"],
  title: string,
  target: AttentionTarget | null,
  held_tasks: AttentionItem["held_tasks"] = [],
): AttentionItem => ({
  id,
  category,
  title,
  reason: `${title} reason`,
  target,
  held_tasks,
});
const railState = snapshotAt("service-a", "40", {
  projects: [initialized, secondProject],
  tasks: [
    {
      ...task,
      active_attempt: {
        id: "a1",
        phase: "awaiting_plan_approval",
        status: "running",
        base_revision: "abc",
        plan_hash: "plan-1",
        plan: "Reviewed plan text",
      },
    },
    {
      ...task,
      id: "AJ-2",
      title: "Recovering",
      attention: "needs_recovery",
      active_attempt: {
        id: "a2",
        phase: "implementation",
        status: "needs_recovery",
        base_revision: "abc",
      },
    },
    {
      ...task,
      id: "AJ-3",
      project_id: "p2",
      title: "Paused",
      attention: "paused",
      active_attempt: undefined,
    },
  ],
  active_sessions: [managerSession],
  recovery: ["r-first", "r-target"].map((id) => ({
    id,
    session_id: "s-other",
    attempt_id: "a2",
    state: "attention_required",
    detail: {},
  })),
  permission_requests: [pendingPermission],
  continuation_actions: [{
    kind: "wait_for_exit",
    enabled: false,
    reason: "A verified exit is required.",
    owner: "service",
    waiting_for: "verified process-group exit",
    operation: "wait_for_exit",
    binding: { task_id: "AJ-1", attempt_id: "a1", session_id: "s1" },
  }],
  attention: [
    railItem("permission_request:pr1", "permission", "AJ-1 · shell", {
      kind: "permission_request",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      session_id: "s1",
      request_id: "pr1",
      request_revision: 3,
    }),
    railItem("attempt:a1:awaiting_plan_approval", "decision", "AJ-1 plan", {
      kind: "attempt",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      phase: "awaiting_plan_approval",
      plan_hash: "plan-1",
      candidate_hash: null,
    }),
    railItem("restore_hold", "recovery", "Instance restore hold", null, [{
      project_id: "p1",
      task_id: "AJ-1",
      task_version: 7,
    }]),
    railItem("recovery_record:r-target", "recovery", "AJ-2 recovery", {
      kind: "recovery_record",
      project_id: "p1",
      task_id: "AJ-2",
      attempt_id: "a2",
      recovery_id: "r-target",
    }),
    railItem("continuation:wait_for_exit:s1", "recovery", "Waiting for exit", {
      kind: "session",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      session_id: "s1",
      role_generation_id: "g1",
    }),
    railItem("project_setup:p2", "compatibility", "Second setup", {
      kind: "project_setup",
      project_id: "p2",
      setup_operation_id: null,
    }),
    railItem("task:AJ-3:paused", "blocked", "AJ-3 · Paused", {
      kind: "task",
      project_id: "p2",
      task_id: "AJ-3",
      task_version: 7,
    }),
    railItem(
      "attempt:a-old:awaiting_human_review",
      "awaiting_acceptance",
      "AJ-2 acceptance",
      {
        kind: "attempt",
        project_id: "p1",
        task_id: "AJ-2",
        attempt_id: "a-old",
        phase: "awaiting_human_review",
        plan_hash: null,
        candidate_hash: "candidate-old",
      },
    ),
  ],
});

Deno.test("M6 attention rail groups exact items, preserves forms across snapshots, and opens only current targets", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const methods: string[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      return new Response("[]");
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const focused = () =>
    document.activeElement?.getAttribute("data-attention-target");
  const open = (selector: string) => {
    const button = document.querySelector<HTMLButtonElement>(
      selector.endsWith("button") ? selector : `${selector} button`,
    );
    if (!button) throw new Error(`attention control not found: ${selector}`);
    act(() => button.click());
  };
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(railState);
    await settle();
    const groups = [...document.querySelectorAll('.inbox [role="group"]')]
      .map((group) => group.getAttribute("aria-label")).join("|");
    check(
      groups ===
        "Waiting for your approval (1)|Waiting for your decision (1)|Manual action needed (3)|Setup needs attention (1)|Can't continue yet (1)|Ready for your review (1)",
      `attention groups drifted: ${groups}`,
    );
    check(
      document.querySelector(".inbox header span")?.textContent === "8" &&
        document.querySelector('[data-attention-id="task:AJ-3:paused"]')
          ?.textContent?.includes("Second"),
      "the rail miscounted items or hid another project's item",
    );

    open('[data-attention-id="attempt:a1:awaiting_plan_approval"]');
    await settle();
    check(
      focused() === "attempt:a1" &&
        document.activeElement?.classList.contains("review-panel"),
      `the plan decision did not focus its review panel: ${focused()}`,
    );
    const scroller = document.querySelector(".task-dialog-body");
    change(
      document.querySelector<HTMLTextAreaElement>(
        '[aria-label="Guidance message"]',
      )!,
      "Keep this draft",
    );
    change(
      document.querySelector<HTMLSelectElement>(
        '[aria-label="Guidance target"]',
      )!,
      "g1",
    );
    check(
      live.waits[0]?.cursor.incarnation === "service-a" &&
        live.waits[0].cursor.revision === "40",
      "the dashboard did not long-poll from its snapshot cursor",
    );
    live.waits[0].resolve(changedTo({ ...railState, revision: "41" }));
    await settle();
    live.waits[1].resolve({
      outcome: "unchanged",
      incarnation: "service-a",
      revision: "41",
    });
    await settle();
    check(
      document.querySelector<HTMLTextAreaElement>(
            '[aria-label="Guidance message"]',
          )?.value === "Keep this draft" &&
        document.querySelector<HTMLSelectElement>(
            '[aria-label="Guidance target"]',
          )?.value === "g1" &&
        document.querySelector(".task-dialog-body") === scroller &&
        document.querySelector('[role="dialog"]')?.getAttribute(
            "data-attention-target",
          ) === "task:AJ-1",
      "a new snapshot reset the guidance draft, target, or open task",
    );
    check(
      document.body.textContent?.includes("Connected") &&
        !document.body.textContent.includes("Service offline") &&
        !document.querySelector(".boot"),
      "live waits flashed offline or loading state",
    );

    open('[data-attention-id="recovery_record:r-target"]');
    await settle();
    check(
      focused() === "recovery_record:r-target",
      `the exact recovery record was not selected: ${focused()}`,
    );
    open('[data-attention-id="continuation:wait_for_exit:s1"]');
    await settle();
    check(
      focused() === "session:s1",
      `the session action was not focused: ${focused()}`,
    );
    open('[data-attention-id="restore_hold"] button');
    await settle();
    check(
      focused() === "task:AJ-1",
      `the held task did not open: ${focused()}`,
    );
    open('[data-attention-id="permission_request:pr1"]');
    await settle();
    check(
      focused() === "permission_request:pr1" &&
        !document.querySelector('[role="dialog"]'),
      `the permission request was not focused in the approval inbox: ${focused()}`,
    );

    const reads = live.reads.length;
    open('[data-attention-id="attempt:a-old:awaiting_human_review"]');
    await settle();
    check(
      live.reads.length === reads + 1 &&
        focused() === "permission_request:pr1" &&
        !document.querySelector('[role="dialog"]') &&
        document.querySelector(".attention-notice")?.textContent?.includes(
          "a newer attempt or decision replaced it",
        ),
      "a superseded attempt was opened, not explained, or not refreshed once",
    );
    live.reads[reads].resolve({ ...railState, revision: "41" });
    await settle();

    open('[data-attention-id="task:AJ-3:paused"]');
    await settle();
    check(
      focused() === "task:AJ-3" &&
        document.querySelector(".topbar")?.textContent?.includes("Second"),
      "the cross-project task did not switch project and open exactly",
    );
    open('[data-attention-id="project_setup:p2"]');
    await settle();
    check(
      focused() === "project_setup:p2",
      `the project setup was not focused: ${focused()}`,
    );
    check(
      methods.every((method) => method === "GET"),
      `navigation or refresh dispatched a mutation: ${methods}`,
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("M6 attention reconciliation refuses superseded bindings instead of retargeting", () => {
  const item = (id: string) => {
    const found = railState.attention.find((candidate) => candidate.id === id);
    if (!found) throw new Error(`fixture attention item missing: ${id}`);
    return found;
  };
  const problem = (id: string, latest: AppState, target = item(id).target) => {
    if (!target) throw new Error(`fixture attention item has no target: ${id}`);
    return attentionTargetProblem(latest, item(id), target);
  };
  const [plan, recovering, paused] = railState.tasks;
  const withTasks = (...tasks: Task[]) => ({ ...railState, tasks });
  const cases: Array<[string, AppState, string | undefined]> = [
    ["attempt:a1:awaiting_plan_approval", railState, undefined],
    ["recovery_record:r-target", railState, undefined],
    ["continuation:wait_for_exit:s1", railState, undefined],
    ["permission_request:pr1", railState, undefined],
    ["project_setup:p2", railState, undefined],
    ["task:AJ-3:paused", railState, undefined],
    [
      "attempt:a1:awaiting_plan_approval",
      withTasks(
        {
          ...plan,
          active_attempt: {
            id: "a9",
            phase: "awaiting_plan_approval",
            status: "running",
            base_revision: "abc",
            plan_hash: "plan-1",
          },
        },
        recovering,
        paused,
      ),
      "a newer attempt or decision replaced it.",
    ],
    [
      "continuation:wait_for_exit:s1",
      {
        ...railState,
        active_sessions: [{ ...managerSession, role_generation_id: "g2" }],
      },
      "the session was replaced.",
    ],
    [
      "permission_request:pr1",
      {
        ...railState,
        permission_requests: [{ ...pendingPermission, revision: 4 }],
      },
      "the permission request was already decided, answered in the agent, or changed.",
    ],
    [
      "permission_request:pr1",
      {
        ...railState,
        permission_requests: [{
          ...pendingPermission,
          actionable: false,
          native_resolution: {
            kind: "tool_finished",
            hook_event_id: "hook-post-1",
            tool_use_id: "tool-1",
            observed_at: "2026-09-23T00:01:00Z",
          },
        }],
      },
      "the permission request was already decided, answered in the agent, or changed.",
    ],
    [
      "recovery_record:r-target",
      {
        ...railState,
        recovery: railState.recovery.map((record) =>
          record.id === "r-target" ? { ...record, state: "resolved" } : record
        ),
      },
      "the recovery record was resolved or its attempt was superseded.",
    ],
    [
      "project_setup:p2",
      {
        ...railState,
        projects: [initialized, {
          ...secondProject,
          trip: { ...secondProject.trip!, setup_operation_id: "setup-new" },
        }],
      },
      "a different setup operation is now current.",
    ],
    [
      "task:AJ-3:paused",
      withTasks(plan, recovering, { ...paused, version: 8 }),
      "the task changed.",
    ],
    [
      "task:AJ-3:paused",
      { ...railState, attention: [] },
      "it is no longer in the attention list.",
    ],
  ];
  for (const [id, latest, expected] of cases) {
    const actual = problem(id, latest);
    check(actual === expected, `${id}: expected ${expected}, got ${actual}`);
  }
  const held: AttentionTarget = {
    kind: "task",
    project_id: "p1",
    task_id: "AJ-1",
    task_version: 7,
  };
  check(
    problem("restore_hold", railState, held) === undefined &&
      problem("restore_hold", railState, { ...held, task_id: "AJ-2" }) ===
        "its target was replaced." &&
      problem("attempt:a1:awaiting_plan_approval", railState, {
          kind: "attempt",
          project_id: "p1",
          task_id: "AJ-1",
          attempt_id: "a0",
          phase: "awaiting_plan_approval",
          plan_hash: "plan-1",
          candidate_hash: null,
        }) === "its target was replaced.",
    "a held-task or rebound target was not checked against the offered item",
  );
});

Deno.test("M6 selected recovery record keeps its own draft and fails closed when it vanishes", async () => {
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(JSON.stringify({ error: "fixture outage" }), {
        status: 503,
      });
    }) as typeof fetch;
  const panel = (selected: string, ...ids: string[]) => (
    <RecoveryPanel
      task={task}
      records={ids.map((id) => ({
        id,
        session_id: `session-${id}`,
        attempt_id: "a1",
        state: "attention_required",
        detail: {},
      }))}
      selectedRecordId={selected}
      onChanged={noop}
    />
  );
  const shown = () => ({
    marker: document.querySelector("[data-attention-target]")
      ?.getAttribute("data-attention-target"),
    evidence: document.querySelector<HTMLTextAreaElement>(
      '[aria-label="Recovery evidence"]',
    )?.value,
    error: document.querySelector(".recovery .error details pre")?.textContent,
  });
  const submit = async () => {
    click("Check recovery and continue");
    await settle();
    return requests.at(-1);
  };
  try {
    mount(panel("A", "A", "B"));
    field("Recovery evidence", "evidence for A");
    const first = await submit();
    rerender(panel("A", "A", "B"));
    check(
      shown().evidence === "evidence for A" &&
        shown().error === "fixture outage",
      "a same-record snapshot reset the draft or its error",
    );
    const retried = await submit();
    check(
      first?.recovery_id === "A" &&
        retried?.operation_id === first.operation_id,
      "a same-record snapshot dropped the retry identity",
    );
    rerender(panel("B", "A", "B"));
    check(
      shown().marker === "recovery_record:B" && shown().evidence === "" &&
        shown().error === undefined,
      "another record inherited the draft or its error",
    );
    rerender(panel("A", "A", "B"));
    check(shown().evidence === "", "the draft survived a change of record");
    field("Recovery evidence", "evidence for A");
    const reopened = await submit();
    check(
      requests.length === 3 && reopened?.recovery_id === "A" &&
        reopened.operation_id !== first?.operation_id,
      "a retry identity survived a change of record",
    );
    const sent = requests.length;
    rerender(panel("A", "B"));
    check(
      document.body.textContent?.includes("was resolved or changed") &&
        !document.querySelector("button, textarea, [data-attention-target]") &&
        requests.length === sent,
      "a vanished selection retargeted the remaining record",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("M6 attention routes fail closed when the exact record or marker is gone", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const methods: string[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      return new Response("[]");
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const open = (id: string) => {
    const button = document.querySelector<HTMLButtonElement>(
      `[data-attention-id="${id}"] button`,
    );
    if (!button) throw new Error(`attention control not found: ${id}`);
    act(() => button.click());
  };
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(railState);
    await settle();

    open("recovery_record:r-target");
    await settle();
    field("Recovery evidence", "evidence for r-target");
    live.waits[0].resolve(changedTo({
      ...railState,
      revision: "41",
      recovery: railState.recovery.map((record) =>
        record.id === "r-target" ? { ...record, state: "resolved" } : record
      ),
    }));
    await settle();
    const recovery = document.querySelector(".task-dialog .recovery");
    check(
      recovery?.textContent?.includes("was resolved or changed") &&
        !recovery.querySelector("button, textarea") &&
        !document.querySelector('[data-attention-target^="recovery_record:"]'),
      "a resolved exact record retargeted its sibling or kept its draft",
    );

    // Schema-valid, but no rendered panel carries the session's exact marker.
    const unmarked = { ...railState, revision: "42", continuation_actions: [] };
    live.waits[1].resolve(changedTo(unmarked));
    await settle();
    const reads = live.reads.length;
    open("continuation:wait_for_exit:s1");
    await settle();
    const explained = () =>
      document.querySelector("main.content > .attention-notice")?.textContent
        ?.includes("Waiting for exit could not be opened");
    check(
      live.reads.length === reads + 1 && explained() &&
        !document.querySelector('[role="dialog"]') &&
        document.activeElement?.getAttribute("data-attention-target") !==
          "task:AJ-1",
      "a missing exact marker was accepted, unexplained, or not refreshed once",
    );
    live.reads[reads].resolve(unmarked);
    await settle();
    check(
      live.reads.length === reads + 1 && explained() &&
        methods.every((method) => method === "GET"),
      `a failed route refreshed again, lost its explanation, or mutated: ${methods}`,
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("M6 direct task opens drop a stale attention selection and route notice", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const mutations: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.method !== "POST") return new Response("[]");
      mutations.push(JSON.parse(String(init.body)));
      return new Response(JSON.stringify({ error: "fixture outage" }), {
        status: 503,
      });
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const initial: AppState = {
    ...railState,
    tasks: [...railState.tasks, {
      ...task,
      id: "AJ-4",
      title: "Finished",
      lifecycle: "done",
      active_attempt: undefined,
    }],
    restart_candidates: [{
      session_id: "s-other",
      attempt_id: "a2",
      task_id: "AJ-2",
      source: "planned_shutdown",
      state: "parked",
      reason: "fixture parked session",
      result: {},
      updated_at: "now",
    }],
  };
  const resolved: AppState = {
    ...initial,
    revision: "41",
    recovery: initial.recovery.map((record) =>
      record.id === "r-target" ? { ...record, state: "resolved" } : record
    ),
  };
  const open = (id: string) => {
    const button = document.querySelector<HTMLButtonElement>(
      `[data-attention-id="${id}"] button`,
    );
    if (!button) throw new Error(`attention control not found: ${id}`);
    act(() => button.click());
  };
  const recovery = () => {
    const panel = document.querySelector(".task-dialog .recovery");
    return {
      record: panel?.getAttribute("data-attention-target"),
      stale: panel?.textContent?.includes("was resolved or changed"),
      evidence: panel?.querySelector("textarea")?.value,
      error: panel?.querySelector(".error details pre")?.textContent,
    };
  };
  const notice = () =>
    document.querySelector("main.content > .attention-notice")?.textContent;
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(initial);
    await settle();

    open("recovery_record:r-target");
    await settle();
    const routed = recovery().record;
    click("Tasks");
    click("RecoveringManual action needed");
    check(
      routed === "recovery_record:r-target" &&
        recovery().record === "recovery_record:r-first",
      `a board open kept the attention-selected record: ${routed} -> ${recovery().record}`,
    );

    click("Workspace");
    open("recovery_record:r-target");
    await settle();
    field("Recovery evidence", "evidence for r-target");
    click("Check recovery and continue");
    await settle();
    const failed = recovery().error;
    live.waits[0].resolve(changedTo(resolved));
    await settle();
    check(
      failed === "fixture outage" && recovery().stale &&
        mutations[0]?.recovery_id === "r-target",
      "the selected record did not fail closed after its failed submission",
    );
    click("Open task: Recovering");
    await settle();
    const reopened = recovery();
    check(
      !reopened.stale && reopened.record === "recovery_record:r-first" &&
        reopened.evidence === "" && reopened.error === undefined &&
        mutations.length === 1,
      `a direct open kept the stale selection, its draft, or mutated: ${
        JSON.stringify(reopened)
      }`,
    );
    field("Recovery evidence", "evidence for r-target");
    click("Check recovery and continue");
    await settle();
    check(
      mutations[1]?.recovery_id === "r-first" &&
        mutations[1].operation_id !== mutations[0].operation_id,
      "the remaining record reused the resolved record's retry identity",
    );

    // Without its continuation row the session has no exact marker.
    live.waits[1].resolve(
      changedTo({ ...resolved, revision: "42", continuation_actions: [] }),
    );
    await settle();
    open("continuation:wait_for_exit:s1");
    await settle();
    check(
      notice()?.includes("Waiting for exit could not be opened"),
      "the unmarked route was not explained",
    );
    click("History");
    click("FinishedFixture");
    check(
      notice() === undefined &&
        document.querySelector('[role="dialog"]')?.getAttribute(
            "data-attention-target",
          ) === "task:AJ-4" &&
        mutations.length === 2,
      `a history open kept the obsolete route notice or mutated: ${notice()}`,
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("User errors explain recovery while retaining collapsed diagnostics", async () => {
  const { ErrorNotice } = await import("./components/ErrorNotice");
  const cases = [
    [
      "functional qualification reported model_refusal",
      "selected agent profile did not pass functional verification",
      "different supported settings from the same provider",
    ],
    [
      "setup discovery manager must exit before profile probes are frozen",
      "agent session has not closed yet",
      "saved setup information does not need correcting",
    ],
    [
      "role capacity is full",
      "agent slots are busy",
      "Wait for an active session",
    ],
    [
      "attempt is not dispatchable",
      "earlier agent session has stopped",
      "Check recovery and continue",
    ],
    [
      "ordinary runtime probe terminal reporting invocation exited quiescently without an accepted role report; prepare corrected runtime verification for a fresh scope",
      "verification finished without an accepted report",
      "Prepare a new verification",
    ],
    [
      "ordinary runtime evidence does not match the exact authenticated native hook commands and count; prepare corrected runtime verification for a fresh scope",
      "verification did not match the required check",
      "inspect the rejected report",
    ],
    [
      "ordinary runtime probe reported observation_unavailable: model_evidence",
      "could not observe which model was running",
      "before spending another call",
    ],
    [
      "ordinary runtime probe reported observation_unavailable: authentication_observed",
      "could not confirm its authenticated session",
      "cannot publish proof",
    ],
    [
      "ordinary runtime probe reported observation_unavailable: missing observation not identified",
      "did not identify which required observation was missing",
      "cause is understood",
    ],
    [
      "ordinary runtime probe reported an observed failure",
      "recorded a failed verification",
      "affected role's explanation",
    ],
    [
      "runtime model evidence does not match the bound first-invocation provider SessionStart observation; prepare corrected runtime verification for a fresh scope",
      "reported model could not be matched",
      "Prepare a new verification",
    ],
    [
      "browser session required",
      "sign-in has expired",
      "fresh dashboard sign-in link",
    ],
    [
      "role manager lacks exact current runtime authority: exact current runtime-scoped ordinary production capability proof is missing or stale; complete runtime verification for this project, setup, fixture, configuration, adapter, profile, and prepared identity",
      "profile still needs verification",
      "runtime verification",
    ],
    [
      "authentication credentials missing",
      "agent's current sign-in",
      "Complete sign-in there",
    ],
    [
      "Provider version codex-cli 9.9 has no reviewed contract",
      "agent version has not been verified",
      "Update LLMRelay",
    ],
    [
      "request deadline exceeded; mutation may have been dispatched",
      "could not confirm",
      "do not start a second copy",
    ],
    [
      "the failed step may have started an agent action, so it cannot be retried until these have a known outcome: guidance delivery to s-1 (response timeout)",
      "outcome of its agent action is known",
      "Check the task's Activity tab, then refresh the dashboard",
    ],
    [
      "unexpected SQLite fixture failure <script>alert(1)</script>",
      "could not complete",
      "Service details",
    ],
  ];
  try {
    for (const [raw, summary, action] of cases) {
      mount(<ErrorNotice error={raw} />);
      const alert = document.querySelector('[role="alert"]');
      const details = alert?.querySelector("details");
      check(
        alert?.querySelector("strong")?.textContent?.includes(summary),
        `missing plain explanation for ${raw}`,
      );
      check(
        alert?.querySelector("p")?.textContent?.includes(action),
        `missing next step for ${raw}`,
      );
      check(
        details && !details.open &&
          details.querySelector("pre")?.textContent === raw,
        "diagnostic missing or expanded by default",
      );
      check(!document.querySelector("script"), "diagnostic rendered as HTML");
      unmount();
    }
    const requests: Record<string, unknown>[] = [];
    globalThis.fetch = async (_input, init) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({ error: "attempt is not dispatchable" }),
        { status: 409 },
      );
    };
    mount(
      <RecoveryPanel
        task={task}
        records={[{
          id: "plain-error-recovery",
          session_id: "session",
          attempt_id: "a1",
          state: "attention_required",
          detail: {},
        }]}
        onChanged={noop}
      />,
    );
    field("Recovery evidence", "Review the earlier session");
    click("Check recovery and continue");
    await settle();
    check(
      document.querySelector(".recovery .error strong")?.textContent?.includes(
        "earlier agent session",
      ),
      "real request failure bypassed the plain error presentation",
    );
    check(
      requests.length === 1,
      "displaying guidance retried the action automatically",
    );
    check(
      document.querySelector<HTMLTextAreaElement>("textarea")?.value ===
        "Review the earlier session",
      "error display discarded the user's text",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("observed usage shows partial provenance, zero and unavailable without sending actions", () => {
  const actions: string[] = [];
  const zero: ObservedUsage = {
    status: "observed",
    partial: true,
    counters: {
      input_tokens: 0,
      cached_input_tokens: 0,
      cache_write_input_tokens: null,
      output_tokens: 0,
      reasoning_output_tokens: 0,
      total_tokens: 0,
    },
    observed_responses: 1,
    source: "Codex 0.157.1 response records",
    last_observed_at: "2026-10-05T21:00:00Z",
    reason: null,
  };
  const unavailable: ObservedUsage = {
    ...zero,
    status: "unavailable",
    counters: null,
    observed_responses: 0,
    last_observed_at: null,
    source: "Claude usage unavailable",
    reason: "Observed usage is not supported for Claude yet.",
  };
  const access = {
    routes: {},
    discarding: {},
    routeFor: () => undefined,
    view: (id: string) => {
      actions.push(`view:${id}`);
      return Promise.resolve({
        state: "pending" as const,
        message: "fixture",
        retry_available: false,
      });
    },
    take: (id: string) => {
      actions.push(`take:${id}`);
      return Promise.resolve();
    },
    release: (id: string) => {
      actions.push(`release:${id}`);
      return Promise.resolve();
    },
    discard: () => Promise.resolve(),
    close: noop,
    refresh: noop,
  };
  const render = (usage: ObservedUsage) => (
    <SessionTree
      sessions={[
        {
          ...managerSession,
          observed_usage: { current_turn: usage, session: usage },
        },
        {
          ...managerSession,
          id: "claude-session",
          provider: "claude",
          observed_usage: { current_turn: unavailable, session: unavailable },
        },
      ]}
      access={access}
      setupProjectId={() => undefined}
      onOpenSetup={noop}
    />
  );
  const nativeFetch = globalThis.fetch;
  const requests: string[] = [];
  globalThis.fetch = async (input) => {
    requests.push(String(input));
    throw new Error("unexpected usage display request");
  };
  try {
    mount(render(zero));
    check(
      document.querySelector(".session-metadata")?.textContent?.includes(
        "Observed usage (partial): 0 tokens",
      ),
      "observed zero became unavailable",
    );
    const details = document.querySelector<HTMLDetailsElement>(
      ".session-metadata .technical-details",
    );
    check(
      !!details && !details.open,
      "session counters should start collapsed",
    );
    act(() => details?.querySelector("summary")?.click());
    check(details?.open === true, "session details did not expand");
    check(
      details?.textContent?.includes(
        "Current accepted turn — observed usage (partial)",
      ),
      "current-turn usage is missing",
    );
    check(
      details?.textContent?.includes("Session — observed usage (partial)"),
      "session usage is missing",
    );
    check(
      details?.textContent?.includes("Cache write: Unavailable"),
      "missing cache writes were displayed as measured zero",
    );
    check(
      details?.textContent?.includes("included in input") &&
        details?.textContent?.includes("included in output"),
      "subset categories lost their inclusion labels",
    );
    check(
      details?.textContent?.includes("1 observed responses") &&
        details?.textContent?.includes("Last observation:"),
      "response count or observation time is missing",
    );
    check(
      document.body.textContent?.includes("not supported for Claude yet"),
      "Claude usage is presented as available",
    );
    rerender(
      render({
        ...zero,
        status: "invalid",
        reason: "Conflicting response observations.",
      }),
    );
    check(
      !document.querySelector(".session-metadata")?.textContent?.includes(
        "0 tokens",
      ) &&
        document.querySelector(".session-metadata")?.textContent?.includes(
          "Usage unavailable",
        ),
      "invalid counters remained in the compact total",
    );
    check(
      document.body.textContent?.includes("Conflicting response observations."),
      "invalid provenance is not explained",
    );
    const observedTask: Task = {
      ...task,
      active_attempt: undefined,
      observed_usage: {
        ...zero,
        counters: { ...zero.counters!, input_tokens: 1234, total_tokens: 1234 },
        observed_responses: 4,
      },
    };
    mount(
      <TaskDetail
        task={observedTask}
        state={{ ...liveBase, tasks: [observedTask], active_sessions: [] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    const taskUsage = document.querySelector('[aria-label="Task"]');
    check(
      taskUsage?.textContent?.includes((1234).toLocaleString()),
      "task total depended on displayed historical session rows",
    );
    check(
      taskUsage?.textContent?.includes("4 observed responses") &&
        taskUsage?.textContent?.includes("Codex 0.157.1"),
      "task provenance is missing",
    );
    check(
      actions.length === 0 && requests.length === 0,
      "usage display emitted an agent action or request",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("session startup notice follows current readiness and preserves explicit console control", () => {
  const actions: string[] = [];
  const outcome: CmuxViewOutcome = {
    state: "pending",
    message: "fixture",
    retry_available: false,
  };
  const access = {
    routes: {},
    discarding: {},
    routeFor: () => undefined,
    view: (id: string) => {
      actions.push(`view:${id}`);
      return Promise.resolve(outcome);
    },
    take: (id: string) => {
      actions.push(`take:${id}`);
      return Promise.resolve();
    },
    release: (id: string) => {
      actions.push(`release:${id}`);
      return Promise.resolve();
    },
    discard: () => Promise.resolve(),
    close: () => {},
    refresh: () => {},
  };
  const renderSession = (overrides: Partial<Session> = {}) => (
    <SessionTree
      sessions={[{ ...managerSession, readiness: "unknown", ...overrides }]}
      access={access}
      setupProjectId={() => undefined}
      onOpenSetup={() => {}}
    />
  );
  try {
    mount(renderSession());
    const notice = () => document.querySelector(".session-startup-notice");
    check(
      notice()?.getAttribute("role") === "status",
      "startup wait is not announced",
    );
    check(
      document.querySelector(".session-metadata .session-state")?.textContent
        ?.includes("Waiting for startup"),
      "primary status still implies active work",
    );
    check(
      !document.querySelector(".session-metadata .technical-details")
        ?.hasAttribute("open"),
      "process diagnostics are not collapsed",
    );
    check(
      notice()?.textContent?.includes("has not confirmed"),
      "process start was treated as readiness",
    );
    check(
      notice()?.textContent?.includes("If Codex shows"),
      "hook trust was asserted without evidence",
    );
    check(
      notice()?.textContent?.includes("Release control"),
      "recovery omits releasing input",
    );
    check(
      document.body.textContent?.includes(
        "Closing the output does not stop the agent",
      ),
      "output help omits that closing does not stop work",
    );
    check(actions.length === 0, "startup notice automatically took control");
    click("View output");
    click("Take control");
    check(
      actions.join(",") === "view:s1,take:s1",
      "startup actions targeted the wrong session",
    );
    rerender(renderSession({ readiness: "busy" }));
    check(!notice(), "startup notice remained after native work began");
    rerender(renderSession({ readiness: "idle_candidate" }));
    check(!notice(), "ready idle session is presented as startup blocked");
    rerender(renderSession({ transcript_epoch: "resumed-invocation" }));
    check(
      !!notice(),
      "same-session resume retained previous readiness presentation",
    );
    rerender(
      renderSession({ id: "replacement", generation: 2, provider: "claude" }),
    );
    check(
      !!notice() && !notice()?.textContent?.includes("Codex"),
      "replacement inherited provider-specific advice",
    );
    click("View output");
    check(
      actions.at(-1) === "view:replacement",
      "replacement opened the previous session",
    );
    rerender(renderSession({ status: "exited" }));
    check(!notice(), "exited session still asks for startup input");
    check(
      ![...document.querySelectorAll("button")].some((button) =>
        button.textContent === "Take control"
      ),
      "exited session offers keyboard input",
    );
  } finally {
    unmount();
  }
});

Deno.test("Task details open as a modal that closes by keyboard and returns focus", async () => {
  const waiting: Task = { ...task, attention: "needs_input" };
  const state: AppState = {
    ...liveBase,
    tasks: [waiting],
    active_sessions: [managerSession],
    attention: [{
      id: "task:AJ-1:needs_input",
      category: "decision",
      title: "Needs your input",
      reason: "Manager needs your input before it can continue.",
      task_title: "Existing",
      role: null,
      action: { kind: "answer_question", label: "Answer question" },
      target: {
        kind: "session",
        project_id: "p1",
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "s1",
        role_generation_id: "g1",
      },
      held_tasks: [],
    }],
  };
  const Harness = () => {
    const [open, setOpen] = useState(false);
    const [filter, setFilter] = useState("");
    return (
      <>
        <div id="board" style={{ overflow: "auto" }}>
          <input
            id="filter"
            value={filter}
            onChange={(event) => setFilter(event.currentTarget.value)}
          />
        </div>
        <button id="opener" onClick={() => setOpen(true)}>Open details</button>
        {open && (
          <TaskDetail
            task={waiting}
            state={state}
            onClose={() => setOpen(false)}
            onChanged={noop}
          />
        )}
      </>
    );
  };
  globalThis.fetch =
    (async () => new Response("{}", { status: 404 })) as typeof fetch;
  try {
    mount(<Harness />);
    change(document.getElementById("filter") as HTMLInputElement, "migration");
    const board = document.getElementById("board")!;
    board.scrollTop = 120;
    const opener = document.getElementById("opener") as HTMLButtonElement;
    act(() => opener.focus());
    click("Open details");
    await settle();
    const dialog = document.querySelector('[role="dialog"]');
    check(
      dialog?.getAttribute("aria-modal") === "true",
      "details are not a modal dialog",
    );
    const title = document.getElementById(
      dialog?.getAttribute("aria-labelledby") || "",
    );
    check(
      title?.textContent === "Existing",
      "dialog is not named by the task title",
    );
    const close = document.querySelector<HTMLButtonElement>(
      '[aria-label="Close task details"]',
    );
    check(close?.textContent?.trim() === "×", "close is not icon-only");
    check(
      document.activeElement === close,
      "focus did not move into the dialog",
    );
    check(
      dialog!.querySelectorAll('[aria-label="Close task details"]').length ===
          1 &&
        ![...dialog!.querySelectorAll("button")].some((button) =>
          /back/i.test(button.textContent || "")
        ),
      "narrow view replaces the icon-only close with another control",
    );
    const tab = (name: string) =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((
        item,
      ) => item.textContent === name)!;
    check(
      tab("Overview").getAttribute("aria-selected") === "true",
      "Overview is not the first tab",
    );
    act(() => {
      tab("Overview").focus();
      tab("Overview").dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }),
      );
    });
    check(
      tab("Changes").getAttribute("aria-selected") === "true" &&
        document.activeElement === tab("Changes"),
      "arrow keys did not move between tabs",
    );
    const press = (from: string, key: string) =>
      act(() => {
        tab(from).dispatchEvent(
          new KeyboardEvent("keydown", { key, bubbles: true }),
        );
      });
    const selected = (name: string) =>
      tab(name).getAttribute("aria-selected") === "true" &&
      document.activeElement === tab(name) &&
      document.querySelector('[role="tabpanel"]')?.getAttribute(
          "aria-labelledby",
        ) ===
        tab(name).id;
    press("Changes", "End");
    check(selected("Activity"), "End did not select and show the last tab");
    press("Activity", "ArrowRight");
    check(
      selected("Overview"),
      "ArrowRight did not wrap from the last tab to the first",
    );
    press("Overview", "ArrowLeft");
    check(
      selected("Activity"),
      "ArrowLeft did not wrap from the first tab to the last",
    );
    press("Activity", "Home");
    check(selected("Overview"), "Home did not select and show the first tab");
    click("Overview");
    const reply = document.querySelector<HTMLTextAreaElement>("textarea");
    check(!!reply, "a waiting task with a running manager offers no reply");
    change(reply!, "Use the smaller migration");
    act(() => {
      reply!.focus();
      reply!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    await settle();
    check(
      !document.querySelector('[role="dialog"]'),
      "one Escape in a text field did not close the dialog",
    );
    check(
      document.activeElement === opener,
      "focus did not return to what opened the dialog",
    );
    check(
      (document.getElementById("filter") as HTMLInputElement).value ===
          "migration" &&
        board.scrollTop === 120,
      "closing the dialog lost the page filter or scroll position",
    );
    click("Open details");
    await settle();
    act(() => {
      const handled = new KeyboardEvent("keydown", {
        key: "Escape",
        bubbles: true,
        cancelable: true,
      });
      handled.preventDefault();
      document.querySelector<HTMLTextAreaElement>("textarea")!.dispatchEvent(
        handled,
      );
    });
    check(
      !!document.querySelector('[role="dialog"]'),
      "an Escape already handled inside the dialog closed it",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Markdown renders readable structure and never executes or links unsafe content", () => {
  const text = [
    "# Plan heading",
    "",
    "Paragraph with [safe](https://example.com/docs), [bad](javascript:alert(1)),",
    "[data](data:text/html;base64,PHNjcmlwdD4=), [other host](//evil.example/x) and [relative](docs/WORKFLOWS.md).",
    "",
    "<script>globalThis.pwned = true</script>",
    '<img src="x" onerror="globalThis.pwned = true">',
    "",
    "| Step | Result |",
    "| --- | --- |",
    "| build | passed |",
    "",
    "- [x] done",
    "- [ ] pending",
    "",
    "```ts",
    "const value = 1;",
    "```",
  ].join("\n");
  try {
    mount(<MarkdownContent text={text} />);
    const root = document.querySelector(".markdown-content")!;
    check(
      root.querySelector("h1")?.textContent === "Plan heading",
      "heading was not rendered",
    );
    const links = [...root.querySelectorAll<HTMLAnchorElement>("a")];
    check(
      links.map((link) => link.getAttribute("href")).join("|") ===
        "https://example.com/docs|docs/WORKFLOWS.md",
      `unsafe links stayed clickable: ${
        links.map((link) => link.getAttribute("href"))
      }`,
    );
    check(
      links[0].getAttribute("rel")?.includes("noopener") &&
        links[0].getAttribute("target") === "_blank",
      "external links do not isolate the dashboard",
    );
    check(
      [...root.querySelectorAll(".markdown-inert-link")].map((item) =>
        item.textContent
      )
        .join("|") === "bad|data|other host",
      "unsafe links lost their visible text",
    );
    check(
      !root.querySelector("script, img, iframe") &&
        !("pwned" in globalThis),
      "raw HTML was rendered",
    );
    check(
      !!root.querySelector(".markdown-table table td"),
      "GFM table was not rendered",
    );
    check(
      root.querySelectorAll('input[type="checkbox"]').length === 2,
      "task list items were not rendered",
    );
    check(
      root.querySelector("pre code")?.textContent?.includes("const value = 1;"),
      "fenced code was not rendered",
    );
    check(
      safeMarkdownUrl("mailto:team@example.com") ===
          "mailto:team@example.com" &&
        safeMarkdownUrl(" JavaScript:alert(1)") === "" &&
        safeMarkdownUrl("vbscript:x") === "",
      "URL policy drifted",
    );
  } finally {
    unmount();
  }
});

Deno.test("Active and Completed work stay separate and Ready means queued", () => {
  const done: Task = {
    ...task,
    id: "AJ-done",
    title: "Shipped",
    lifecycle: "done",
    active_attempt: undefined,
  };
  const ready: Task = {
    ...task,
    id: "AJ-ready",
    title: "Queued work",
    lifecycle: "ready",
    active_attempt: undefined,
  };
  const recovering: Task = {
    ...task,
    id: "AJ-rec",
    title: "Recovering",
    attention: "needs_recovery",
  };
  try {
    mount(
      <TaskBoard
        tasks={[ready, done, recovering]}
        projects={[initialized]}
        onOpen={noop}
        onEdit={noop}
        onChanged={noop}
      />,
    );
    const text = () => document.body.textContent || "";
    check(
      text().includes("Queued work") && !text().includes("Shipped") &&
        text().includes("Active2") && text().includes("Completed1"),
      "completed work crowded the active board or counts drifted",
    );
    click("Completed");
    check(
      text().includes("Shipped") && !text().includes("Queued work"),
      "Completed did not show finished work",
    );
    click("Active");
    const readyStatus = taskStatus(ready, { project: initialized });
    check(
      readyStatus.label === "Queued" &&
        readyStatus.detail.includes("Queued and eligible to start") &&
        !/review/i.test(readyStatus.label + readyStatus.detail),
      "Ready was described as ready for review",
    );
    check(
      taskStatus(ready, { project: { ...initialized, queue_paused: true } })
        .detail
        .includes("queue is paused"),
      "a paused queue was not explained",
    );
    check(
      taskStatus(recovering).label === "Manual action needed",
      "recovery was not named plainly",
    );
    check(
      taskStatus(done).label === "Completed" && taskStatus(done).completed,
      "done work was not completed",
    );
    check(
      taskStatus({ ...task, attention: "resume_failed" }).label ===
        "Resume needs recovery",
      "a failed resume was shown as implementing",
    );
    const frozen: Task = {
      ...task,
      attention: "none",
      active_attempt: {
        ...task.active_attempt!,
        phase: "implementation",
        candidate_hash: "frozen",
      },
    };
    check(
      taskStatus(frozen).label === "Waiting for code review" &&
        taskStatus(frozen).detail.includes("manager must now request a code review"),
      "a frozen candidate was shown as actively implementing",
    );
    check(
      taskStatus(frozen, {
        sessions: [{
          ...managerSession,
          role: "implementer",
          attempt_id: frozen.active_attempt!.id,
        }],
      }).label === "Implementing",
      "an active writer was shown as a finished handoff",
    );
    check(
      taskStatus(task, {
        sessions: [{
          ...managerSession,
          attempt_id: "a1",
          readiness: "unknown",
        }],
      }).label === "Waiting for startup",
      "a starting agent was shown as working",
    );
    unmount();
    mount(
      <Workspace
        state={{ ...liveBase, tasks: [] }}
        onSelect={noop}
        onChanged={noop}
      />,
    );
    check(
      text().includes("Nothing is waiting for you.") &&
        text().includes("No approvals are waiting.") &&
        text().includes("No active tasks."),
      "empty workspace states were not explained",
    );
  } finally {
    unmount();
  }
});

Deno.test("Recovery names the affected role and errors explain the setup baseline", () => {
  const implementer: Session = {
    ...managerSession,
    id: "s-impl",
    role: "implementer",
  };
  try {
    mount(
      <RecoveryPanel
        task={task}
        sessions={[implementer]}
        records={[{
          id: "r1",
          session_id: "s-impl",
          attempt_id: "a1",
          state: "attention_required",
          detail: {},
        }]}
        onChanged={noop}
      />,
    );
    const text = document.body.textContent || "";
    check(
      text.includes("Manual action needed: Implementer"),
      "recovery did not name the role",
    );
    check(
      text.includes("the implementer has fully stopped"),
      "recovery reason is not plain",
    );
    check(
      !/human/i.test(text.replace(/Technical details[\s\S]*/, "")),
      "primary recovery copy mentions a human",
    );
    const baseline = explainError(
      "Files that new tasks need were changed after commit abc123 and are not committed: AGENTS.md.",
    );
    check(
      baseline.summary.includes("uncommitted changes") &&
        baseline.nextStep.includes("Validate and relink"),
      "baseline error guidance drifted",
    );
    const moved = explainError(
      "The project folder is now at commit abc, but LLMRelay starts new tasks from commit def.",
    );
    check(
      moved.nextStep.includes("Validate and relink"),
      "moved commit guidance drifted",
    );
  } finally {
    unmount();
  }
});

Deno.test("Role settings edit fields keep visible labels and save all six roles with either provider", async () => {
  const configured: Task = {
    ...task,
    role_settings: ROLES.map((role): Task["role_settings"][number] => ({
      id: `rs-${role}`,
      role,
      revision: 1,
      config: { provider: "codex", model: "gpt-5.6-sol", effort: "high" },
    })),
  };
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input, init) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return new Response(JSON.stringify({ result: { state: "requested" } }));
  }) as typeof fetch;
  try {
    mount(
      <RoleSettings
        task={configured}
        project={initialized}
        sessions={[]}
        onChanged={noop}
      />,
    );
    await settle();
    click("Edit");
    check(
      findSelect("Provider").value === "codex",
      "provider has no visible label",
    );
    check(findSelect("Effort").value === "high", "effort has no visible label");
    check(
      !!document.querySelector(".role-edit-fields .model-selector"),
      "model field is not in the labelled grid",
    );
    click("Cancel");
    check(
      !document.querySelector(".role-edit-fields"),
      "Cancel did not leave editing",
    );
    for (const provider of ["codex", "claude"] as const) {
      for (const role of ROLES) {
        const row = [...document.querySelectorAll(".role-settings article")]
          .find((item) => item.querySelector("strong")?.textContent === roleLabel(role));
        const edit = [...(row?.querySelectorAll("button") ?? [])]
          .find((button) => button.textContent === "Edit");
        if (!edit) throw new Error(`${role} has no individual provider selector`);
        act(() => edit.click());
        change(findSelect("Provider"), provider);
        field(`${roleLabel(role)} exact model`, `${provider}-fixture-model`);
        click("Save request");
        await settle();
        const request = requests.at(-1);
        check(request?.kind === "set_role_settings" && request.role === role &&
          request.task_id === configured.id && request.expected_version === configured.version &&
          JSON.stringify(request.config) === JSON.stringify({
            provider, model: `${provider}-fixture-model`, effort: "high",
          }), `${role} did not save the exact ${provider} profile`);
      }
    }
    check(requests.length === ROLES.length * 2 &&
      !requests.some((request) => request.kind === "runtime_probe_launch"),
      "saving six role choices started work or duplicated a save");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

const saveManagerEffort = async (effort: string) => {
  click("Edit");
  change(findSelect("Effort"), effort);
  click("Save request");
  await settle();
};

Deno.test("Role requests settle only their own saved entry and replay uncertain ones exactly after remount", async () => {
  localStorage.clear();
  const key = `llmrelay.role.operations.${task.id}`;
  const pending: Array<{
    body: Record<string, unknown>;
    resolve: (response: Response) => void;
    reject: (reason: unknown) => void;
  }> = [];
  globalThis.fetch = (async (_input, init) => {
    if (!init?.body) return new Response("[]");
    const body = JSON.parse(String(init.body)) as Record<string, unknown>;
    return await new Promise<Response>((resolve, reject) =>
      pending.push({ body, resolve, reject })
    );
  }) as typeof fetch;
  const resumable: Task = {
    ...task,
    role_settings: [{
      id: "rs-manager",
      role: "manager",
      revision: 1,
      config: { provider: "codex", model: "gpt-5.6-sol", effort: "high" },
      effective_generation_id: "g1",
    }],
  };
  const resume: ContinuationAction = {
    kind: "exact_resume",
    enabled: true,
    owner: "human",
    operation: "role_resume",
    reason: "The stopped session can continue.",
    binding: { session_id: managerSession.id },
  };
  const card = (value = resumable) => (
    <RoleSettings
      task={value}
      project={initialized}
      sessions={[managerSession]}
      actions={[resume]}
      onChanged={noop}
    />
  );
  const savedIds = () =>
    (JSON.parse(localStorage.getItem(key) ?? "[]") as Array<
      [string, { id: string }]
    >).map(([, identity]) => identity.id).sort().join();
  const ids = (...requests: Record<string, unknown>[]) =>
    requests.map((request) => String(request.operation_id)).sort().join();
  try {
    mount(card());
    await settle();
    await saveManagerEffort("high");
    // Remounting stands in for a reload while the first save is pending.
    mount(card());
    await settle();
    click("Resume the stopped session");
    await settle();
    await saveManagerEffort("low");
    const [first, resumed, replacement] = pending.map((entry) => entry.body);
    check(
      pending.length === 3 && first.kind === "set_role_settings" &&
        resumed.kind === "role_resume" &&
        replacement.kind === "set_role_settings" &&
        first.operation_id !== replacement.operation_id &&
        savedIds() === ids(resumed, replacement),
      "the remounted panel did not save its own requests over the pending one",
    );
    pending[0].resolve(
      new Response(JSON.stringify({ result: { state: "requested" } })),
    );
    await settle();
    check(
      savedIds() === ids(resumed, replacement),
      "an earlier panel's settlement removed a newer saved request",
    );
    pending[1].reject(new TypeError("Connection lost"));
    pending[2].reject(new TypeError("Connection lost"));
    await settle();
    check(
      savedIds() === ids(resumed, replacement),
      "an uncertain request lost its saved identity",
    );

    mount(card({ ...resumable, version: resumable.version + 1 }));
    await settle();
    click("Resume the stopped session");
    await settle();
    await saveManagerEffort("low");
    const [resumedAgain, replacementAgain] = pending.slice(3).map((entry) =>
      entry.body
    );
    check(
      pending.length === 5 &&
        JSON.stringify(resumedAgain) === JSON.stringify(resumed) &&
        JSON.stringify(replacementAgain) === JSON.stringify(replacement) &&
        replacementAgain.expected_version === resumable.version,
      "a retry after remount did not resend the exact uncertain request",
    );
    pending[3].resolve(
      new Response(JSON.stringify({ result: { status: "running_resumed" } })),
    );
    pending[4].resolve(
      new Response(
        JSON.stringify({ error: "The requested settings were refused." }),
        { status: 400 },
      ),
    );
    await settle();
    check(
      localStorage.getItem(key) === "[]",
      "a confirmed or refused request kept its saved identity",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Role requests send nothing and keep saved requests that cannot be read, coordinated or saved", async () => {
  const realStorage = localStorage;
  realStorage.clear();
  const key = `llmrelay.role.operations.${task.id}`;
  const requests: Record<string, unknown>[] = [];
  let respond = () =>
    Promise.resolve(
      new Response(JSON.stringify({ result: { state: "requested" } })),
    );
  globalThis.fetch = (async (_input, init) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return await respond();
  }) as typeof fetch;
  let refreshes = 0;
  const card = () => (
    <RoleSettings
      task={task}
      project={initialized}
      sessions={[]}
      onChanged={() => refreshes++}
    />
  );
  const refusedLocks = {
    request: () =>
      Promise.reject(new DOMException("lock request refused", "SecurityError")),
  };
  const quotaStorage = {
    getItem: (name: string) => realStorage.getItem(name),
    setItem: () => {
      throw new DOMException("quota exceeded", "QuotaExceededError");
    },
    removeItem: (name: string) => realStorage.removeItem(name),
    key: (index: number) => realStorage.key(index),
    get length() {
      return realStorage.length;
    },
  };
  const useStorage = (value: unknown) =>
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value,
    });
  const saved = {
    body: JSON.stringify({ kind: "role_resume", session_id: "s1", prompt: "" }),
    id: "saved-resume",
  };
  const valid = JSON.stringify([["role-resume:s1", saved]]);
  const cases: Array<
    { stored: string; failure?: "missing" | "refused" | "quota"; expected: string }
  > = [
    ...[
      "{",
      "{}",
      JSON.stringify([["role-resume:s1", saved], ["role-resume:s1", saved]]),
      JSON.stringify([["role-resume:s1", { ...saved, id: " " }]]),
      JSON.stringify([["role-resume:s1", { ...saved, body: "[]" }]]),
      JSON.stringify([["role-resume:s1", { ...saved, body: '{"kind":""}' }]]),
    ].map((stored) => ({ stored, expected: "could not be read safely" })),
    {
      stored: valid,
      failure: "missing",
      expected: "could not coordinate browser storage",
    },
    {
      stored: valid,
      failure: "refused",
      expected: "could not coordinate browser storage",
    },
    { stored: valid, failure: "quota", expected: "could not be saved for recovery" },
  ];
  try {
    for (const { stored, failure, expected } of cases) {
      realStorage.clear();
      realStorage.setItem(key, stored);
      if (failure === "missing") installStorageLocks(undefined);
      if (failure === "refused") installStorageLocks(refusedLocks);
      if (failure === "quota") useStorage(quotaStorage);
      try {
        mount(card());
        await settle();
        await saveManagerEffort("low");
      } finally {
        installStorageLocks(storageLocks);
        useStorage(realStorage);
      }
      check(
        requests.length === 0 && realStorage.getItem(key) === stored &&
          document.body.textContent?.includes(expected),
        `${failure ?? stored} sent a request, changed saved requests, or gave no recovery guidance`,
      );
      unmount();
    }

    realStorage.clear();
    let finish!: (response: Response) => void;
    respond = () =>
      new Promise<Response>((resolve) => {
        finish = resolve;
      });
    mount(card());
    await settle();
    await saveManagerEffort("low");
    installStorageLocks(refusedLocks);
    finish(new Response(JSON.stringify({ result: { state: "requested" } })));
    await settle();
    installStorageLocks(storageLocks);
    check(
      requests.length === 1 && refreshes === 1 &&
        !document.querySelector(".role-edit-fields") &&
        !document.querySelector(".error-notice") &&
        realStorage.getItem(key)?.includes(String(requests[0].operation_id)),
      "a confirmed save was shown as failed or lost its saved identity when cleanup could not coordinate",
    );
  } finally {
    unmount();
    installStorageLocks(storageLocks);
    useStorage(realStorage);
    realStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Open agent output routes to the task's Activity tab and its exact session", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  globalThis.fetch = (async () => new Response("[]")) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const state = snapshotAt("service-a", "50", {
    tasks: [{ ...task, title: "Starting task" }],
    active_sessions: [{ ...managerSession, readiness: "unknown" }],
    attention: [{
      id: "continuation:wait_for_service:s1",
      category: "blocked",
      title: "Waiting for LLMRelay to be ready",
      reason: "Waiting.",
      task_title: "Starting task",
      role: "manager",
      action: { kind: "open_agent_output", label: "Open agent output" },
      target: {
        kind: "session",
        project_id: "p1",
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "s1",
        role_generation_id: "g1",
      },
      held_tasks: [],
    }],
  });
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(state);
    await settle();
    const item = document.querySelector(
      '[data-attention-id="continuation:wait_for_service:s1"]',
    );
    check(
      item?.textContent?.includes("Starting task") &&
        item.querySelector("button")?.textContent?.startsWith(
          "Open agent output",
        ),
      "attention item lacks its task title or action label",
    );
    act(() => item!.querySelector("button")!.click());
    await settle();
    const selected = document.querySelector(
      '[role="tab"][aria-selected="true"]',
    );
    check(
      selected?.textContent === "Activity",
      `output route opened ${selected?.textContent}`,
    );
    check(
      document.activeElement?.getAttribute("data-attention-target") ===
          "session:s1" &&
        !!document.activeElement?.closest('[role="dialog"]'),
      "the exact session inside the dialog was not focused",
    );
    check(
      document.querySelector("main.content")?.hasAttribute("inert") &&
        document.querySelector("aside.sidebar")?.hasAttribute("inert"),
      "the page behind the dialog stayed interactive",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Board cards and the task header offer the host's next step and open its exact target", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  globalThis.fetch = (async () => new Response("[]")) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "board");
  const itemId = "continuation:wait_for_service:s1";
  const state = snapshotAt("service-a", "50", {
    tasks: [{ ...task, title: "Starting task" }],
    active_sessions: [{ ...managerSession, readiness: "unknown" }],
    attention: [{
      id: itemId,
      category: "blocked",
      title: "Waiting for LLMRelay to be ready",
      reason: "Waiting.",
      task_title: "Starting task",
      role: "manager",
      action: { kind: "open_agent_output", label: "Open agent output" },
      target: {
        kind: "session",
        project_id: "p1",
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "s1",
        role_generation_id: "g1",
      },
      held_tasks: [],
    }],
    task_actions: [{
      task_id: "AJ-1",
      item_id: itemId,
      action: { kind: "open_agent_output", label: "Open agent output" },
      item_ids: [itemId, "task:AJ-1:blocked"],
    }],
  });
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(state);
    await settle();
    const next = document.querySelector<HTMLButtonElement>(
      ".task-card .task-next-action",
    );
    check(
      next?.textContent === "Open agent output: Starting task +1 more",
      `card action reads ${next?.textContent}`,
    );
    // The card names the task by title; its ID is only in Technical details.
    const cardText = document.querySelector(".task-card")?.textContent ?? "";
    check(
      cardText.includes("Starting task") && !cardText.includes("AJ-1"),
      `board card shows a raw task ID: ${cardText}`,
    );
    act(() => next!.click());
    await settle();
    const dialog = document.querySelector('[role="dialog"]');
    check(!!dialog, "the card action did not open the task");
    const selected = dialog!.querySelector(
      '[role="tab"][aria-selected="true"]',
    );
    check(
      selected?.textContent === "Activity",
      `card action opened ${selected?.textContent}`,
    );
    check(
      document.activeElement?.getAttribute("data-attention-target") ===
        "session:s1",
      "the card action did not focus the exact session",
    );
    const header = dialog!.querySelector(".task-dialog-next");
    check(
      header?.querySelector("button")?.textContent === "Open agent output" &&
        header.textContent?.includes("2 items need you"),
      `header action reads ${header?.textContent}`,
    );
    // The header repeats the route after the user moves elsewhere.
    const overview = [
      ...dialog!.querySelectorAll<HTMLButtonElement>('[role="tab"]'),
    ]
      .find((tab) => tab.textContent === "Overview");
    act(() => overview!.click());
    await settle();
    act(() => header!.querySelector("button")!.click());
    await settle();
    check(
      document.querySelector(
        '[role="dialog"] [role="tab"][aria-selected="true"]',
      )?.textContent === "Activity",
      "the header action did not return to the exact target",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("A generic wait never offers a reply; only the Answer question item does", async () => {
  const waiting: Task = { ...task, attention: "needs_input" };
  globalThis.fetch =
    (async () => new Response("{}", { status: 404 })) as typeof fetch;
  try {
    mount(
      <TaskDetail
        task={waiting}
        state={{
          ...liveBase,
          tasks: [waiting],
          active_sessions: [managerSession],
          attention: [],
        }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      !document.querySelector(".next-step textarea"),
      "a generic wait offered a reply",
    );
    check(
      document.body.textContent?.includes(
        "not a question the manager can take a reply",
      ),
      "the generic wait does not explain why there is no reply",
    );
    unmount();
    // A question whose exact session is gone is explained, not answered elsewhere.
    mount(
      <TaskDetail
        task={waiting}
        state={{
          ...liveBase,
          tasks: [waiting],
          active_sessions: [{
            ...managerSession,
            id: "s2",
            role_generation_id: "g2",
          }],
          attention: [{
            id: "task:AJ-1:needs_input",
            category: "decision",
            title: "Needs your input",
            reason: "Manager needs your input before it can continue.",
            task_title: "Existing",
            role: null,
            action: { kind: "answer_question", label: "Answer question" },
            target: {
              kind: "session",
              project_id: "p1",
              task_id: "AJ-1",
              attempt_id: "a1",
              session_id: "s1",
              role_generation_id: "g1",
            },
            held_tasks: [],
          }],
        }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      !document.querySelector(".next-step textarea"),
      "a reply was offered to a replaced manager",
    );
    check(
      document.body.textContent?.includes("no longer running"),
      "the replaced manager is not explained",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Board and header actions open every destination kind exactly, list every item, and refuse stale bindings", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const mutations: string[] = [];
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (init?.method && init.method !== "GET") mutations.push(String(input));
      return new Response("[]");
    }) as typeof fetch;
  const settingsItem: AttentionItem = {
    ...railItem(
      "task:AJ-1:decision",
      "blocked",
      "New agent settings need verifying",
      {
        kind: "role_settings",
        project_id: "p1",
        task_id: "AJ-1",
        role: "plan_reviewer",
        settings_revision: 2,
      },
    ),
    action: { kind: "open_agent_settings", label: "Open agent settings" },
  };
  const questionItem: AttentionItem = {
    ...railItem("task:AJ-1:needs_input", "decision", "Needs your input", {
      kind: "session",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      session_id: "s1",
      role_generation_id: "g1",
    }),
    action: { kind: "answer_question", label: "Answer question" },
  };
  const staleItem: AttentionItem = {
    ...railItem("attempt:a1:stale_plan", "decision", "Old plan", {
      kind: "attempt",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      phase: "awaiting_plan_approval",
      plan_hash: "plan-0",
      candidate_hash: null,
    }),
    action: { kind: "review_plan", label: "Review plan" },
  };
  const labelled = (
    item: AttentionItem,
    kind: AttentionActionKind,
    label: string,
  ) => ({
    ...item,
    action: { kind, label },
  });
  const base = {
    ...railState,
    tasks: railState.tasks.map((item) =>
      item.id === "AJ-1"
        ? {
          ...item,
          role_settings: [{
            id: "rs-2",
            role: "plan_reviewer" as const,
            revision: 2,
            config: {
              provider: "claude" as const,
              model: "fable",
              effort: "high",
            },
          }],
        }
        : item
    ),
    attention: [
      ...railState.attention.map((item) =>
        item.id === "permission_request:pr1"
          ? labelled(item, "review_request", "Review request")
          : item.id === "attempt:a1:awaiting_plan_approval"
          ? labelled(item, "review_plan", "Review plan")
          : item.id === "recovery_record:r-target"
          ? labelled(item, "resolve_issue", "Resolve issue")
          : item
      ),
      settingsItem,
      questionItem,
      staleItem,
    ],
  };
  const cases: Array<{
    name: string;
    task: string;
    primary: string;
    rest?: string[];
    marker: string;
    dialog: boolean;
  }> = [
    {
      name: "Review plan",
      task: "AJ-1",
      primary: "attempt:a1:awaiting_plan_approval",
      rest: ["task:AJ-1:decision"],
      marker: "attempt:a1",
      dialog: true,
    },
    {
      name: "Review request",
      task: "AJ-1",
      primary: "permission_request:pr1",
      marker: "permission_request:pr1",
      dialog: false,
    },
    {
      name: "Answer question",
      task: "AJ-1",
      primary: "task:AJ-1:needs_input",
      marker: "session:s1",
      dialog: true,
    },
    {
      name: "Resolve issue",
      task: "AJ-2",
      primary: "recovery_record:r-target",
      marker: "recovery_record:r-target",
      dialog: true,
    },
    {
      name: "Open agent settings",
      task: "AJ-1",
      primary: "task:AJ-1:decision",
      marker: "role_settings:AJ-1:plan_reviewer",
      dialog: true,
    },
  ];
  const cardAction = (title: string) =>
    [...document.querySelectorAll<HTMLButtonElement>(
      ".task-card .task-next-action",
    )]
      .find((button) => button.textContent?.includes(title));
  const focused = () =>
    document.activeElement?.getAttribute("data-attention-target");
  try {
    for (const item of cases) {
      const live = liveHarness();
      liveEnvironment.transport = live.environment.transport;
      liveEnvironment.scheduler = live.environment.scheduler;
      localStorage.clear();
      localStorage.setItem("agenticjira.page", "board");
      const ids = [item.primary, ...(item.rest ?? [])];
      const state = snapshotAt("service-a", "60", {
        ...base,
        task_actions: [{
          task_id: item.task,
          item_id: item.primary,
          action: base.attention.find((entry) => entry.id === item.primary)!
            .action!,
          item_ids: ids,
        }],
      });
      mount(<App />);
      await settle();
      live.reads[0].resolve(state);
      await settle();
      const title = state.tasks.find((entry) => entry.id === item.task)!.title;
      const button = cardAction(title);
      check(
        button?.textContent?.startsWith(item.name),
        `${item.name}: card reads ${button?.textContent}`,
      );
      if (ids.length > 1) {
        check(
          button!.textContent!.includes(`+${ids.length - 1} more`),
          `${item.name}: count missing`,
        );
      }
      act(() => button!.click());
      await settle();
      check(
        !!document.querySelector('[role="dialog"]') === item.dialog,
        `${item.name}: dialog state is wrong`,
      );
      check(focused() === item.marker, `${item.name}: focused ${focused()}`);
      if (item.name === "Open agent settings") {
        check(
          document.querySelector(
                '[role="dialog"] [role="tab"][aria-selected="true"]',
              )
                ?.textContent === "Roles" &&
            !!document.activeElement?.closest('[role="tabpanel"]'),
          "the role settings route did not open the Roles tab at the affected role",
        );
        check(mutations.length === 0, "opening role settings sent a mutation");
      }
      if (item.dialog) {
        const header = document.querySelector(".task-dialog-next");
        check(
          header?.querySelector("button")?.textContent === item.name,
          `${item.name}: header reads ${header?.textContent}`,
        );
        // Every other item for the task is listed and opens its own target.
        for (const rest of item.rest ?? []) {
          const entry = base.attention.find((candidate) =>
            candidate.id === rest
          )!;
          const other = [
            ...header!.querySelectorAll<HTMLButtonElement>(
              ".task-dialog-more button",
            ),
          ]
            .find((candidate) => candidate.textContent?.includes(entry.title));
          check(!!other, `${item.name}: ${entry.title} is not listed`);
          act(() => other!.click());
          await settle();
          check(
            focused() === "role_settings:AJ-1:plan_reviewer",
            `${item.name}: the listed item focused ${focused()}`,
          );
        }
      }
      unmount();
    }

    // A card whose item was replaced refuses and refreshes instead of retargeting.
    const live = liveHarness();
    liveEnvironment.transport = live.environment.transport;
    liveEnvironment.scheduler = live.environment.scheduler;
    localStorage.clear();
    localStorage.setItem("agenticjira.page", "board");
    mount(<App />);
    await settle();
    live.reads[0].resolve(snapshotAt("service-a", "61", {
      ...base,
      task_actions: [{
        task_id: "AJ-1",
        item_id: "attempt:a1:stale_plan",
        action: { kind: "review_plan", label: "Review plan" },
        item_ids: ["attempt:a1:stale_plan"],
      }],
    }));
    await settle();
    const reads = live.reads.length;
    act(() => cardAction("Existing")!.click());
    await settle();
    check(
      !document.querySelector('[role="dialog"]'),
      "a stale binding opened the task",
    );
    check(
      document.body.textContent?.includes("changed before it could open"),
      "the stale binding was not explained",
    );
    check(
      live.reads.length > reads,
      "the stale binding did not request the latest state",
    );
    unmount();

    // Open plan opens the decision's exact plan over its panel, decides
    // nothing, and refuses a request for a replaced plan.
    const planLive = liveHarness();
    liveEnvironment.transport = planLive.environment.transport;
    liveEnvironment.scheduler = planLive.environment.scheduler;
    localStorage.clear();
    localStorage.setItem("agenticjira.page", "workspace");
    mount(<App />);
    await settle();
    planLive.reads[0].resolve(
      snapshotAt("service-a", "63", { ...base, task_actions: [] }),
    );
    await settle();
    const openPlanFor = (itemId: string) =>
      [
        ...(document.querySelector(`[data-attention-id="${itemId}"]`)
          ?.querySelectorAll("button") ?? []),
      ]
        .find((candidate) => candidate.textContent?.startsWith("Open plan"));
    const viewer = () => document.querySelector(".plan-viewer");
    const mutationsBefore = mutations.length;
    for (const round of ["first", "repeated"]) {
      act(() => openPlanFor("attempt:a1:awaiting_plan_approval")!.click());
      await settle();
      await settle();
      check(
        viewer()?.textContent?.includes("Reviewed plan text") &&
          viewer()!.textContent!.includes(
            "Opened for: Review the plan for “Existing”",
          ) &&
          document.activeElement?.getAttribute("aria-label") === "Close plan",
        `${round} Open plan did not open the exact plan as the focused window`,
      );
      act(() =>
        document.querySelector<HTMLButtonElement>('[aria-label="Close plan"]')!
          .click()
      );
      check(
        !viewer() && focused() === "attempt:a1",
        `${round} closing the plan did not return to its decision; focused ${focused()}`,
      );
      act(() =>
        document.querySelector<HTMLButtonElement>(
          '[aria-label="Close task details"]',
        )!.click()
      );
      await settle();
    }
    const planReads = planLive.reads.length;
    act(() => openPlanFor("attempt:a1:stale_plan")!.click());
    await settle();
    check(
      !viewer() && !document.querySelector('[role="dialog"]') &&
        document.body.textContent?.includes("changed before it could open") &&
        planLive.reads.length > planReads,
      "a request for a replaced plan opened a plan or was not refused",
    );
    check(
      mutations.length === mutationsBefore,
      "opening a plan sent a mutation",
    );
    unmount();

    // An item with no current destination offers Refresh, never a false route.
    const refreshLive = liveHarness();
    liveEnvironment.transport = refreshLive.environment.transport;
    liveEnvironment.scheduler = refreshLive.environment.scheduler;
    localStorage.clear();
    localStorage.setItem("agenticjira.page", "workspace");
    mount(<App />);
    await settle();
    refreshLive.reads[0].resolve(snapshotAt("service-a", "62", {
      ...base,
      attention: [railItem("unbound", "blocked", "Unbound item", null)],
      task_actions: [],
    }));
    await settle();
    const unbound = document.querySelector('[data-attention-id="unbound"]');
    check(
      !unbound?.textContent?.includes("earlier attempt"),
      "a targetless item claimed to be historical",
    );
    const refresh = [...(unbound?.querySelectorAll("button") ?? [])]
      .find((candidate) => candidate.textContent?.startsWith("Refresh"));
    check(!!refresh, "a targetless item offers no refresh");
    const before = refreshLive.reads.length;
    act(() => refresh!.click());
    await settle();
    check(
      refreshLive.reads.length > before,
      "Refresh did not request the latest state",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Progress facts and paused-service notices keep raw causes in technical details", async () => {
  const priorEnvironment = { ...liveEnvironment };
  globalThis.fetch = (async (url) =>
    String(url) === "/api/diagnostics/runtime-bindings"
      ? knowledgeJson({ error: "Not found" }, 404)
      : knowledgeJson({
        events: [{
          timestamp: "2026-01-01T00:00:00Z",
          severity: "warn",
          event_code: "coordinator.tick",
          component: "coordinator",
          outcome: "deferred",
          detail: { cause: "sqlite busy at 0xdeadbeef" },
        }],
      })) as typeof fetch;
  const progressing: Task = {
    ...task,
    progress: {
      reason_code: "workflow.current_manager_plan_pending",
      waiting_reason: "The manager is writing the plan.",
      responsible: "agent",
      responsible_role: "manager",
      next_operation: null,
      next_target: null,
      waiting_since: "2026-01-01T00:02:00Z",
      last_meaningful_at: "2026-01-01T00:02:00Z",
      last_meaningful_event: "report_needs_input",
      last_agent_activity_at: "2026-01-01T00:05:00Z",
      activity: "agent_active_without_progress",
    },
  };
  try {
    mount(
      <TaskDetail
        task={progressing}
        state={{ ...liveBase, tasks: [progressing], attention: [] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    const facts = document.querySelector(".progress-facts")?.textContent ?? "";
    check(
      facts.includes("Waiting on") && facts.includes("Manager"),
      `facts read ${facts}`,
    );
    check(
      document.body.textContent?.includes(
        "An agent is running and producing activity; no newer workflow step is recorded.",
      ),
      "activity without progress is not explained",
    );
    check(
      !document.body.textContent?.includes("has done nothing new"),
      "missing hooks were presented as proof of inactivity",
    );
    check(
      !facts.includes("Next step"),
      "a next step was shown when the host named none",
    );
    unmount();

    const live = liveHarness();
    liveEnvironment.transport = live.environment.transport;
    liveEnvironment.scheduler = live.environment.scheduler;
    localStorage.clear();
    localStorage.setItem("agenticjira.page", "workspace");
    mount(<App />);
    await settle();
    live.reads[0].resolve(snapshotAt("service-a", "70", {
      tasks: [task],
      attention: [{
        id: "coordinator_deferred",
        category: "blocked",
        title: "Automatic progress is paused",
        reason:
          "A service step failed on every try, so waiting work is not advancing.",
        task_title: null,
        role: null,
        action: { kind: "open_diagnostics", label: "Open service details" },
        target: { kind: "diagnostics" },
        held_tasks: [],
        details:
          "Failing since 2026-01-01T00:00:00Z: sqlite busy at 0xdeadbeef",
      }],
    }));
    await settle();
    const item = document.querySelector(
      '[data-attention-id="coordinator_deferred"]',
    );
    const copy = item?.querySelector(".attention-copy > p")?.textContent ?? "";
    check(!copy.includes("0xdeadbeef"), "the raw cause is primary copy");
    check(
      item?.querySelector("details")?.textContent?.includes("0xdeadbeef"),
      "the raw cause is not under Technical details",
    );
    const open = [...(item?.querySelectorAll("button") ?? [])]
      .find((button) => button.textContent?.startsWith("Open service details"));
    act(() => open!.click());
    await settle();
    check(
      document.activeElement?.getAttribute("data-attention-target") ===
        "diagnostics",
      "Open service details did not open the Diagnostics page",
    );
    await settle();
    // The durable paused step is shown from the service state, plainly.
    const current = document.querySelector(
      '[data-diagnostic-id="coordinator_deferred"]',
    );
    check(
      current?.querySelector("strong")?.textContent ===
        "Automatic progress is paused",
      "Diagnostics does not show the recorded paused step",
    );
    check(
      ![...current!.querySelectorAll(":scope > p, :scope > strong")]
        .some((node) => node.textContent?.includes("0xdeadbeef")) &&
        current!.querySelector("details")?.textContent?.includes("0xdeadbeef"),
      "the paused step's raw cause is not confined to Technical details",
    );
    // Logged events read plainly; their code and JSON stay collapsed.
    const logged = document.querySelector(".diagnostic-list article");
    check(
      logged?.querySelector("strong")?.textContent ===
        "A workflow step failed and is being retried",
      `logged event reads ${logged?.querySelector("strong")?.textContent}`,
    );
    check(
      ![...logged!.querySelectorAll(":scope > strong, :scope > p")]
        .some((node) => node.textContent?.includes("coordinator.tick")) &&
        logged!.querySelector("details")?.textContent?.includes(
          "coordinator.tick",
        ),
      "the event code is primary copy",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Activity reports show a truthful empty state before any attempt and keep real loading afterwards", async () => {
  const draft: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
  };
  let requests = 0;
  globalThis.fetch = (async (input: string | URL | Request) => {
    const url = typeof input === "string"
      ? input
      : input instanceof URL
      ? input.href
      : input.url;
    if (url.includes("/content")) requests += 1;
    return await new Promise<Response>(() => {});
  }) as typeof fetch;
  try {
    mount(
      <TaskDetail
        task={draft}
        state={{ ...liveBase, tasks: [draft], attention: [] }}
        tab="activity"
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    const text = document.querySelector("[role=dialog]")?.textContent ?? "";
    check(
      !text.includes("Loading reports"),
      "a draft shows a report load that never happens",
    );
    check(
      text.includes("No agent has worked on this task yet"),
      "a draft does not explain why there are no reports",
    );
    check(requests === 0, "a draft requested task content");
    unmount();
    // A task with an attempt still shows the real loading state while fetching.
    mount(
      <TaskDetail
        task={task}
        state={{ ...liveBase, tasks: [task], attention: [] }}
        tab="activity"
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      document.querySelector("[role=dialog]")?.textContent?.includes(
        "Loading reports",
      ),
      "an attempted task lost its loading state",
    );
    check(requests > 0, "an attempted task did not request its content");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task content shows only the current revision when responses arrive out of order", async () => {
  const pending: Array<{
    resolve: (value: Response) => void;
    reject: (cause: unknown) => void;
  }> = [];
  globalThis.fetch = (async (input: string | URL | Request) => {
    const url = typeof input === "string"
      ? input
      : input instanceof URL
      ? input.href
      : input.url;
    if (!url.includes("/content")) return new Response("[]");
    return await new Promise<Response>((resolve, reject) =>
      pending.push({ resolve, reject })
    );
  }) as typeof fetch;
  const content = (revision: string, summary: string) =>
    new Response(JSON.stringify({
      task_id: "AJ-1",
      attempt_id: "a1",
      content_revision: revision,
      truncated: false,
      records: [{
        kind: "report",
        id: `report-${revision}`,
        created_at: "2026-01-01T00:00:00Z",
        summary,
        role: "manager",
        outcome: "plan_ready",
      }],
    }));
  const at = (revision: string): Task => ({
    ...task,
    active_attempt: { ...task.active_attempt!, content_revision: revision },
  });
  const view = (revision: string) => (
    <TaskDetail
      task={at(revision)}
      state={{ ...liveBase, tasks: [at(revision)], attention: [] }}
      tab="activity"
      onClose={noop}
      onChanged={noop}
    />
  );
  const shown = () =>
    document.querySelector("[role=dialog]")?.textContent ?? "";
  try {
    mount(view("r1"));
    await settle();
    rerender(view("r2"));
    await settle();
    check(
      pending.length === 2,
      `expected two content requests, saw ${pending.length}`,
    );
    // The newer request answers first; the older one arrives afterwards.
    pending[1].resolve(content("r2", "Newer report"));
    await settle();
    pending[0].resolve(content("r1", "Older report"));
    await settle();
    check(
      shown().includes("Newer report"),
      "the current revision is not shown",
    );
    check(
      !shown().includes("Older report"),
      "an older revision replaced the current one",
    );
    // A response for another revision of the same attempt is never shown.
    rerender(view("r3"));
    await settle();
    check(
      !shown().includes("Newer report"),
      "content of a replaced revision stayed visible",
    );
    pending[2].resolve(content("r2", "Mismatched report"));
    await settle();
    check(
      !shown().includes("Mismatched report"),
      "a response for another revision was shown",
    );
    check(
      shown().includes("Loading reports"),
      "the current revision is not being loaded",
    );
    // A superseded request that fails does not show an error for current content.
    rerender(view("r4"));
    await settle();
    rerender(view("r5"));
    await settle();
    pending[3].reject(new Error("Stale failure from an older request"));
    pending[4].resolve(content("r5", "Current report"));
    await settle();
    check(
      !shown().includes("Stale failure"),
      "an error from an older request was shown",
    );
    check(
      shown().includes("Current report"),
      "the current report was not shown",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

const heldQuestion = {
  kind: "report" as const,
  id: "r-question",
  created_at: "2026-10-11T00:00:00Z",
  role: "implementer" as const,
  outcome: "needs_input",
  summary: "Should the migration keep the **old column**?",
  plan: null,
  review_kind: null,
  superseded_by_native_turn: null,
};
const heldSource = {
  attempt_id: "a1",
  kind: "question",
  role: "implementer",
  result_id: "r-question",
  role_generation_id: "g-impl",
  state: "available",
  report: heldQuestion,
};

Deno.test("Task content accepts only a current-input source bound to its exact report and attempt", async () => {
  let body: unknown;
  globalThis.fetch =
    (async () => new Response(JSON.stringify(body))) as typeof fetch;
  const content = (currentInput?: unknown) => ({
    task_id: "AJ-1",
    attempt_id: "a1",
    content_revision: "c1",
    truncated: false,
    records: [],
    ...(currentInput === undefined ? {} : { current_input: currentInput }),
  });
  try {
    body = content();
    check(
      (await getTaskContent("AJ-1")).current_input === undefined,
      "content from an older service without a source was refused",
    );
    body = content(heldSource);
    check(
      (await getTaskContent("AJ-1")).current_input?.state === "available",
      "an exact source was refused",
    );
    body = content({
      attempt_id: "a1",
      kind: "question",
      role: null,
      result_id: null,
      role_generation_id: null,
      state: "unavailable",
      unavailable_reason: "not_recorded",
    });
    check(
      (await getTaskContent("AJ-1")).current_input?.state === "unavailable",
      "an unavailable source was refused",
    );
    const malformed: Array<[string, unknown]> = [
      ["another report", {
        ...heldSource,
        report: { ...heldQuestion, id: "r-later" },
      }],
      ["another attempt", { ...heldSource, attempt_id: "a0" }],
      ["another outcome", { ...heldSource, kind: "blocked" }],
      ["another author", {
        ...heldSource,
        report: { ...heldQuestion, role: "manager" },
      }],
      ["a report retired by a later turn", {
        ...heldSource,
        report: {
          ...heldQuestion,
          superseded_by_native_turn: {
            hook_event_id: "h1",
            superseded_at: "2026-10-11T00:01:00Z",
          },
        },
      }],
      ["an unknown reason", {
        ...heldSource,
        state: "unavailable",
        report: undefined,
        unavailable_reason: "expired",
      }],
      ["an unknown state", { ...heldSource, state: "pending" }],
    ];
    for (const [name, value] of malformed) {
      body = content(value);
      let refused = false;
      try {
        await getTaskContent("AJ-1");
      } catch (cause) {
        refused = cause instanceof Error &&
          cause.message.includes("unsupported task content");
      }
      check(refused, `a source naming ${name} was accepted`);
    }
  } finally {
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("A waiting task shows only the exact report behind its hold and keeps reply, plan and history separate", async () => {
  localStorage.clear();
  const sent: Record<string, unknown>[] = [];
  let currentInput: unknown = heldSource;
  let revision = "c1";
  let contentRequests = 0;
  const later = {
    ...heldQuestion,
    id: "r-later",
    created_at: "2026-10-11T00:05:00Z",
    role: "plan_reviewer",
    outcome: "blocked",
    summary: "Unrelated later blocker",
  };
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes("/content")) {
        contentRequests += 1;
        return new Response(JSON.stringify({
          task_id: "AJ-1",
          attempt_id: "a1",
          content_revision: revision,
          truncated: false,
          records: [heldQuestion, later],
          ...(currentInput === undefined
            ? {}
            : { current_input: currentInput }),
        }));
      }
      if (init?.method === "POST") sent.push(JSON.parse(String(init.body)));
      return new Response(JSON.stringify({ result: {} }));
    }) as typeof fetch;
  const waitingAt = (contentRevision: string, attemptId = "a1"): Task => ({
    ...task,
    attention: "needs_input",
    active_attempt: {
      ...task.active_attempt!,
      id: attemptId,
      plan: "# Plan\n- Keep existing data",
      plan_hash: "plan-1",
      content_revision: contentRevision,
    },
  });
  const waiting = waitingAt("c1");
  const state: AppState = {
    ...liveBase,
    tasks: [waiting],
    active_sessions: [managerSession],
    attention: [{
      id: "task:AJ-1:needs_input",
      category: "decision",
      title: "Needs your input",
      reason:
        "The implementer asked a question and is waiting for your answer.",
      task_title: "Existing",
      role: null,
      action: { kind: "answer_question", label: "Answer question" },
      target: {
        kind: "session",
        project_id: "p1",
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "s1",
        role_generation_id: "g1",
      },
      held_tasks: [],
    }],
  };
  const detail = (value: Task, projection: AppState = state) => (
    <TaskDetail
      task={value}
      state={{ ...projection, tasks: [value] }}
      onClose={noop}
      onChanged={noop}
    />
  );
  const title = () =>
    document.getElementById("task-question-title")?.textContent;
  const panel = () =>
    document.querySelector('[aria-labelledby="task-question-title"]')
      ?.textContent ?? "";
  try {
    mount(detail(waiting));
    await settle();
    await settle();
    check(
      title() === "The implementer needs a decision",
      `question heading reads ${title()}`,
    );
    check(
      panel().includes("old column") &&
        !panel().includes("Unrelated later blocker"),
      "the question area did not show exactly the report behind the hold",
    );
    check(
      panel().includes(
        "Replies go to the manager, not directly to the implementer",
      ) &&
        panel().includes("Retry is not available right now"),
      "the reply does not say who receives it or what still continues the work",
    );

    change(
      document.querySelector<HTMLTextAreaElement>(".next-step textarea")!,
      "Keep it for one release",
    );
    click("Send reply");
    await settle();
    check(
      sent.length === 1 && sent[0].kind === "guidance" &&
        sent[0].role_generation_id === "g1" &&
        sent[0].body === "Keep it for one release",
      `the reply sent ${
        JSON.stringify(sent)
      } instead of only guidance to the manager`,
    );

    click("Activity");
    await settle();
    const reports = document.querySelector(".report-list")?.textContent ?? "";
    check(
      reports.includes("old column") &&
        reports.includes("Unrelated later blocker"),
      "report history lost a record",
    );
    click("Overview");

    // A later native turn retires the report; the service's content revision moves.
    currentInput = {
      ...heldSource,
      state: "unavailable",
      report: undefined,
      unavailable_reason: "superseded",
    };
    revision = "c2";
    const superseded = waitingAt("c2");
    rerender(detail(superseded));
    await settle();
    await settle();
    check(
      title() === "The agent's question is not available" &&
        panel().includes("continued working") &&
        panel().includes("No other report is shown") &&
        !panel().includes("old column") &&
        !panel().includes("Unrelated later blocker"),
      "an unavailable source was replaced by another report",
    );

    currentInput = undefined;
    const before = contentRequests;
    click("Refresh");
    await settle();
    await settle();
    check(
      contentRequests > before,
      "Refresh did not reload the task's reports",
    );
    check(
      panel().includes("does not identify which report") &&
        !panel().includes("Unrelated later blocker"),
      "an older service's content was presented as a known question",
    );
    click("Open Activity");
    check(
      document.getElementById("task-tab-activity")?.getAttribute(
        "aria-selected",
      ) === "true",
      "Open Activity did not open the report history",
    );
    click("Overview");

    currentInput = heldSource;
    click("Refresh");
    await settle();
    await settle();
    check(
      panel().includes("cannot tell which plan this report refers to"),
      "the question area implied it knows which plan the report means",
    );
    click("Open the task's current plan");
    const viewer = () =>
      document.querySelector(".plan-viewer")?.textContent ?? "";
    check(
      viewer().includes("Keep existing data") &&
        viewer().includes("shown as context") &&
        !viewer().includes("Opened for"),
      "the current plan was presented as the plan the question refers to",
    );
    rerender(detail(waitingAt("c2", "a2")));
    check(
      !viewer().includes("Keep existing data") &&
        viewer().includes("This plan changed after you opened it"),
      "a plan opened for one attempt stayed visible under another",
    );
    const pendingCheck: TripTaskVerification = {
      attempt_id: "a1",
      selected_revision: 1,
      check_id: "focused-check",
      required: true,
      candidate_hash: "candidate",
      exact_command_hash: "command",
      scope_hash: "scope",
      command: {
        kind: "structured_argv",
        executable: "./check",
        arguments: [],
        cwd: ".",
      },
      authorization: {
        once_available: false,
        reusable: false,
        family: false,
        authorized: false,
        action_state: "actionable",
        state: "pending",
        source: "service_check",
      },
    };
    const checksTask: Task = {
      ...waiting,
      active_attempt: {
        ...waiting.active_attempt!,
        phase: "checks",
        candidate_hash: "candidate",
        content_revision: "c3",
      },
    };
    const checkState: AppState = {
      ...state,
      attention: [],
      trip_task_verification: [pendingCheck],
    };
    currentInput = null;
    revision = "c3";
    mount(detail(checksTask, checkState));
    await settle();
    await settle();
    check(
      !document.getElementById("task-question-title") &&
        !document.body.textContent?.includes(
          "cannot tell which plan this report refers to",
        ),
      "a known check approval was presented as a missing question or uncertain plan",
    );
    click("Open Checks");
    const approval = [
      ...document.querySelectorAll<HTMLButtonElement>(
        ".verification-row button",
      ),
    ]
      .find((button) => button.textContent === "Allow one check");
    check(
      document.getElementById("task-tab-checks")?.getAttribute(
            "aria-selected",
          ) === "true" &&
        approval && !approval.disabled,
      "the known approval wait did not retain its actionable Checks route",
    );
    click("Overview");
    currentInput = heldSource;
    revision = "c4";
    const withReport: Task = {
      ...checksTask,
      active_attempt: {
        ...checksTask.active_attempt!,
        content_revision: revision,
      },
    };
    rerender(detail(withReport, checkState));
    await settle();
    await settle();
    check(
      panel().includes("old column") &&
        !document.querySelector(".next-step textarea"),
      "a pending check hid a linked report or created a reply without an Answer question item",
    );
    currentInput = null;
    revision = "c5";
    const missingReport: Task = {
      ...checksTask,
      active_attempt: {
        ...checksTask.active_attempt!,
        content_revision: revision,
      },
    };
    rerender(
      detail(missingReport, { ...checkState, attention: state.attention }),
    );
    await settle();
    await settle();
    check(
      title() === "No question is linked to this wait" &&
        document.querySelector(".next-step textarea"),
      "an actionable check hid the current Answer question item when its report was missing",
    );
    rerender(
      detail(missingReport, {
        ...checkState,
        trip_task_verification: [{
          ...pendingCheck,
          attempt_id: "other-attempt",
        }],
      }),
    );
    await settle();
    await settle();
    check(
      title() === "No question is linked to this wait" &&
        panel().includes("cannot tell which plan this report refers to"),
      "another attempt's pending check suppressed an unknown input wait",
    );
    check(sent.length === 1, "reading the question or plan sent a request");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Allow file changes is offered only for the plan shown and opens that approved plan", async () => {
  localStorage.clear();
  const sent: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.method === "POST") sent.push(JSON.parse(String(init.body)));
      return new Response(JSON.stringify({ result: {} }));
    }) as typeof fetch;
  const ready: Task = {
    ...task,
    active_attempt: {
      id: "a1",
      phase: "awaiting_implementation_authorization",
      status: "running",
      base_revision: "abc",
      plan_hash: "plan-2",
      content_revision: "content-2",
      plan: "# Approved plan\n- Add the index",
    },
  };
  const detail = (attemptId: string, planHash: string) => (
    <TaskDetail
      task={ready}
      state={{
        ...liveBase,
        tasks: [ready],
        trip_lanes: ["a1", "earlier-attempt"].map((id) => ({
          id, attempt_id: id, lane_key: "Docs", state: "admitted", required: true,
          owned_paths: [id === "a1" ? "guide.md" : "old-plan.md"], protected_paths: ["config/"],
          shared_paths: [], dependencies: [], frozen_seams_hash: "seams", source_hashes: {}, receipt: {},
        })),
        continuation_actions: [{
          kind: "authorize_implementation",
          enabled: true,
          reason: "The approved plan is waiting for your permission.",
          owner: "human",
          operation: "authorize_implementation",
          binding: {
            task_id: "AJ-1",
            attempt_id: attemptId,
            plan_hash: planHash,
          },
        }],
      }}
      onClose={noop}
      onChanged={noop}
    />
  );
  const decision = () =>
    document.querySelector(".review-panel")?.textContent ?? "";
  const viewer = () =>
    document.querySelector(".plan-viewer")?.textContent ?? "";
  const closePlan = () =>
    act(() =>
      document.querySelector<HTMLButtonElement>('[aria-label="Close plan"]')!
        .click()
    );
  try {
    // Another plan, or the same plan hash for another attempt: the shown plan
    // is offered only as context, never as the plan this request authorizes.
    for (const [attemptId, planHash] of [["a1", "plan-1"], ["a0", "plan-2"]]) {
      mount(detail(attemptId, planHash));
      await settle();
      check(
        findButton("Allow file changes").disabled &&
          decision().includes("not for the task and plan shown here") &&
          !decision().includes("Open approved plan"),
        `a request for ${attemptId}/${planHash} was offered or opened as this plan's decision`,
      );
      click("Open the task's current plan");
      check(
        viewer().includes("Add the index") &&
          viewer().includes("shown as context") &&
          !viewer().includes("Opened for"),
        `a request for ${attemptId}/${planHash} labelled the shown plan as its own`,
      );
      closePlan();
      unmount();
    }

    mount(detail("a1", "plan-2"));
    await settle();
    check(decision().includes("guide.md") && decision().includes("Protected filesconfig/") &&
      !decision().includes("old-plan.md"), "file permission included the wrong attempt's scope");
    click("Open approved plan");
    check(
      viewer().includes("Opened for: Allow file changes for “Existing”") &&
        viewer().includes("Add the index"),
      "Open approved plan did not show the exact plan with its decision",
    );
    closePlan();
    check(
      !findButton("Allow file changes").disabled &&
        !decision().includes("not for the task"),
      "Allow file changes stayed refused for the plan shown",
    );
    click("Allow file changes");
    await settle();
    check(
      sent.length === 1 && sent[0].action === "authorize_implementation" &&
        sent[0].plan_hash === "plan-2",
      `implementation was authorized with ${JSON.stringify(sent)}`,
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("A held Single agent run shows its own report and answers only through Resume agent", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  const heldRun = singleAgentRun({
    stage: "needs_action",
    stage_reason: "The agent is waiting for you.",
    result: null,
    available_actions: ["resume_run", "cancel"],
    resume: {
      session_id: "sa-session",
      transcript_epoch: "epoch-1",
      resume_count: 0,
      available: true,
      reason: null,
    },
  });
  const held = singleAgentTask(heldRun, { attention: "needs_input" });
  const report = {
    ...heldQuestion,
    id: "r-blocked",
    role: "single_agent",
    outcome: "blocked",
    summary: "The fixture database is missing.",
  };
  let currentInput: unknown = {
    attempt_id: "sa-attempt",
    kind: "blocked",
    role: "single_agent",
    result_id: "r-blocked",
    role_generation_id: "g-sa",
    state: "available",
    report,
  };
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes("/content")) {
        return new Response(JSON.stringify({
          task_id: "SA-1",
          attempt_id: "sa-attempt",
          content_revision: "c1",
          truncated: false,
          records: [report],
          current_input: currentInput,
        }));
      }
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      bodies.push(body);
      return workflowResult(body);
    }) as typeof fetch;
  try {
    mount(
      <TaskDetail
        task={held}
        state={{ ...liveBase, tasks: [held] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    await settle();
    const panel = document.querySelector(
      '[aria-labelledby="task-question-title"]',
    );
    check(
      document.getElementById("task-question-title")?.textContent ===
          "The agent is blocked" &&
        panel?.textContent?.includes("fixture database is missing") &&
        panel.textContent.includes("Resume agent is available now") &&
        !panel.querySelector("textarea"),
      "the held run did not show its report and its actual answer route",
    );
    field("Your answer for the agent", "Use the seeded copy");
    click("Resume agent");
    await settle();
    const commands = workflowCommands(bodies);
    check(
      commands.length === 1 && commands[0].kind === "resume_run" &&
        commands[0].message === "Use the seeded copy",
      `the answer was sent as ${JSON.stringify(commands)}`,
    );

    const shown = async () => {
      mount(
        <TaskDetail
          task={held}
          state={{ ...liveBase, tasks: [held] }}
          onClose={noop}
          onChanged={noop}
        />,
      );
      await settle();
      await settle();
      return {
        title: document.getElementById("task-question-title")?.textContent,
        text: document.querySelector('[aria-labelledby="task-question-title"]')
          ?.textContent ?? "",
      };
    };
    // A legacy hold recorded before holds named their report.
    currentInput = {
      attempt_id: "sa-attempt",
      kind: "question",
      role: null,
      result_id: null,
      role_generation_id: null,
      state: "unavailable",
      unavailable_reason: "not_recorded",
    };
    const legacy = await shown();
    check(
      legacy.title === "The agent's question is not available" &&
        legacy.text.includes("recorded before LLMRelay linked requests") &&
        legacy.text.includes("No other report is shown") &&
        !legacy.text.includes("fixture database is missing"),
      "a source-less legacy hold was not explained, or another report stood in for it",
    );
    // A wait with no linked report makes no claim about whether a question exists.
    currentInput = null;
    const unlinked = await shown();
    check(
      unlinked.title === "No question is linked to this wait" &&
        unlinked.text.includes("Why it is waiting") &&
        !unlinked.text.includes("fixture database is missing"),
      `an unlinked wait read ${unlinked.title}`,
    );
    const unavailable = singleAgentTask(
      singleAgentRun({
        ...heldRun,
        available_actions: ["cancel"],
        resume: {
          session_id: "sa-session",
          transcript_epoch: "epoch-1",
          resume_count: 0,
          available: false,
          reason: "Native identity is missing",
        },
      }),
      { attention: "needs_input" },
    );
    mount(
      <TaskDetail
        task={unavailable}
        state={{ ...liveBase, tasks: [unavailable] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      document.getElementById("task-question-title") &&
        document.querySelector(".single-agent-run")?.textContent?.includes(
          "Resume agent is not available",
        ) &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent?.trim() === "Resume agent"
        ),
      "an unknown input wait hid its unavailable resume recovery or offered an unsafe resume",
    );
    const failedProbe = singleAgentTask(
      singleAgentRun({
        stage: "blocked",
        stage_reason:
          "The probe did not prove the profile: the probe's hooks never named its native conversation",
        probe_admission_id: "adm-1",
        available_actions: ["cancel"],
        resume: {
          session_id: "sa-session",
          transcript_epoch: "epoch-1",
          resume_count: 0,
          available: false,
          reason: "The task is not in progress",
        },
      }),
      { attention: "needs_input", lifecycle: "awaiting_review" },
    );
    mount(
      <TaskDetail
        task={failedProbe}
        state={{ ...liveBase, tasks: [failedProbe] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      !document.getElementById("task-question-title") &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent?.trim() === "Resume agent"
        ) &&
        !document.body.textContent?.includes("Resume agent is not available") &&
        document.querySelector(".single-agent-run")?.textContent?.includes(
          "Review and trust",
        ) &&
        document.querySelector(".single-agent-run details")?.textContent
          ?.includes("hooks never named"),
      "a failed admission probe was routed as a question or hid its recorded reason",
    );
    click("Cancel");
    await settle();
    check(
      bodies.at(-1)?.kind === "control" && bodies.at(-1)?.action === "cancel" &&
        bodies.at(-1)?.task_id === failedProbe.id &&
        bodies.at(-1)?.expected_version === failedProbe.version,
      "probe recovery did not send the supported Cancel with its current task binding",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Setup installation review explains the files and steps plainly and keeps exact bindings", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      return setupReceipt(request, "trip_setup", request.setup_operation_id,
        request.action === "authorize_installation" ? "installation_authorized" : "installation_finalized",
        null, { proposal_hash: request.proposal_hash });
    }) as typeof fetch;
  const fresh: Project = {
    ...initialized,
    trip: {
      ...initialized.trip!,
      readiness: "setup_in_progress",
      detected_installation: "absent",
    },
  };
  const profiles: Record<string, TripSetupProfile> = Object.fromEntries(
    ROLES.filter((role) => role !== "manager").map((role) => [role, {
      adapter: "llmrelay_codex",
      provider: "codex",
      model: "model",
      effort: "high",
      authority: role === "implementer" ? "workspace-write" : "read-only",
      session: role === "final_verifier" ? "fresh" : "retained",
    }]),
  );
  const finalized: TripSetupState = {
    setup_operation_id: "install-review",
    project_id: fresh.id,
    state: "finalized",
    proposal_hash: "proposal-hash-1",
    approved_preimages_hash: "preimages-hash-1",
    final_source_set_hash: "source-set-hash-1",
    target_inventory: {},
    destination_preview: [{
      relative_path: "AGENTS.md",
      source_sha256: "source-sha",
      preimage_sha256: "preimage-sha",
    }],
    final_files: [{
      relative_path: "AGENTS.md",
      source_sha256: "source-sha",
      preimage_sha256: "preimage-sha",
      content: "# New workflow guidance",
      preimage_content: "# Old guidance",
    }],
    installation_source_binding_complete: true,
    installation_source_binding_reason:
      "Exact post-preflight bytes and destination preimages are frozen",
    selected_profiles: ROLES.map((role) => ({
      role,
      selection_state: "selected",
      profile_hash: role,
      current_adapter_hash: "adapter",
      profile: role === "manager"
        ? { provider: "codex", model: "model", effort: "high" }
        : profiles[role],
      compatibility: {
        status: "evidence_stale",
        observed_version: null,
        pack_id: null,
        pack_revision: null,
        contract_id: null,
        contract_revision: null,
        short_hash: null,
        predicate_id: null,
        missing_evidence: ["exact_selected_profile_observation"],
        action: "requalify_exact_profile",
        message:
          "Newer agent evidence replaced the verification recorded for this profile, so it must be verified again before starting work.",
      },
    })),
    probe_receipts: ROLES.map((role) => ({
      id: `receipt-${role}`,
      profile_id: role === "manager" ? "host_manager" : role,
      profile_hash: role,
      provider: "codex" as const,
      role,
      authority: role === "implementer"
        ? "workspace-write" as const
        : "read-only" as const,
      session_mode: role === "final_verifier"
        ? "fresh" as const
        : "retained" as const,
      generation_id: `generation-${role}`,
      result: "success",
      model_evidence: "fixture",
      evidence: {
        session_mode_observed: role === "final_verifier" ? "fresh" : "retained",
      },
      created_at: "2026-01-01T00:00:00Z",
      capability_key: `capability-${role}`,
      adapter_hash: "adapter",
    })),
    sessions: [],
    runtime_admissions: [],
    agents_file: {},
    created_at: "",
    updated_at: "",
  };
  const step = () =>
    [...document.querySelectorAll("fieldset.setup-step")].find((fieldset) =>
      fieldset.querySelector("legend")?.textContent ===
        "Review the files setup will write"
    );
  try {
    mount(
      <ProjectSetup
        project={fresh}
        setup={finalized}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const verification = document.querySelector(
      '[aria-label="Agent verification"]',
    );
    const primaryVerification = [...verification!.querySelectorAll("p")]
      .filter((node) => !node.closest("details"))
      .map((node) => node.textContent).join(" ");
    check(
      verification?.querySelectorAll("p.success").length === 6 &&
        primaryVerification.includes("6/6") &&
        primaryVerification.includes("runtime verification is separate") &&
        !primaryVerification.includes("Newer agent evidence replaced") &&
        !document.querySelector(".trip-setup > p.warning"),
      "exact setup receipts without runtime capability rows were presented as failed setup verification",
    );
    check(!!step(), "the installation review is not shown");
    const primary = [
      ...step()!.querySelectorAll("legend, p, small, summary, button"),
    ]
      .filter((node) => !node.closest(".technical-details"))
      .map((node) => node.textContent).join(" ");
    check(
      primary.includes(fresh.repository_path) &&
        primary.includes("Apply staged authorized installation") &&
        !/hash-1|preimage-sha|source-sha/.test(primary),
      `the review's primary copy is not plain: ${primary}`,
    );
    check(
      step()!.textContent?.includes("# Old guidance") &&
        step()!.textContent?.includes("# New workflow guidance") &&
        step()!.querySelector(".technical-details")?.textContent?.includes(
          "preimages-hash-1",
        ),
      "the review lost the exact before/after content or its diagnostics",
    );
    click("Approve installation");
    await settle();
    check(
      requests.at(-1)?.action === "authorize_installation" &&
        requests.at(-1)?.proposal_hash === "proposal-hash-1" &&
        requests.at(-1)?.approved_preimages_hash === "preimages-hash-1" &&
        requests.at(-1)?.final_source_set_hash === "source-set-hash-1",
      `approval lost its exact binding: ${JSON.stringify(requests.at(-1))}`,
    );
    unmount();

    localStorage.clear();
    mount(
      <ProjectSetup
        project={initialized}
        setup={{ ...finalized, state: "activated" }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      document.querySelector('[aria-label="Agent verification"]')
            ?.querySelectorAll("p.success").length === 6 &&
        !document.querySelector('.trip-setup > p[role="status"]') &&
        document.body.textContent?.includes(
          "Setup receipts remain installation history and cannot grant runtime authority.",
        ),
      "activation turned successful installation records into a review warning or runtime permission",
    );
    check(
      !findButton("Prepare exact runtime verification").disabled,
      "successful setup records blocked separate runtime preparation",
    );
    rerender(
      <ProjectSetup
        project={initialized}
        setup={{
          ...finalized,
          state: "activated",
          selected_profiles: finalized.selected_profiles.map((selection) =>
            selection.role === "implementer"
              ? {
                ...selection,
                compatibility: {
                  ...selection.compatibility!,
                  status: "unknown_version",
                  observed_version: "unsupported-cli",
                  missing_evidence: ["reviewed_exact_version_predicate"],
                  action: "update_llmrelay_release",
                },
              }
              : selection
          ),
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      document.querySelector('[aria-label="Agent verification"]')
            ?.querySelectorAll("p.success").length === 6 &&
        findButton("Prepare exact runtime verification").disabled &&
        [...document.querySelectorAll("fieldset.setup-step")].some((fieldset) =>
          fieldset.textContent?.includes("Runtime capability readiness") &&
          fieldset.textContent.includes(
            "Update LLMRelay to a release that supports this agent version",
          )
        ),
      "successful setup receipts hid an unsupported executable or granted runtime preparation",
    );
    unmount();

    mount(
      <ProjectSetup
        project={fresh}
        setup={{
          ...finalized,
          selected_profiles: finalized.selected_profiles.map((selection) =>
            selection.role === "manager"
              ? { ...selection, profile_hash: "changed-manager" }
              : selection
          ),
          probe_receipts: [
            {
              ...finalized.probe_receipts.find((receipt) =>
                receipt.role === "plan_reviewer"
              )!,
              id: "failed-reviewer",
              result: "failure",
              created_at: "2026-01-02T00:00:00Z",
            },
            ...finalized.probe_receipts.filter((receipt) =>
              receipt.role !== "explorer"
            ).map((receipt) =>
              receipt.role === "implementer"
                ? { ...receipt, adapter_hash: "prior-adapter" }
                : receipt.role === "code_reviewer"
                ? { ...receipt, provider: "claude" as const }
                : receipt.role === "final_verifier"
                ? { ...receipt, session_mode: "retained" as const }
                : receipt
            ),
          ],
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    const unverified = document.querySelector(
      '[aria-label="Agent verification"]',
    );
    check(
      unverified?.querySelectorAll("p.success").length === 0 &&
        unverified.textContent?.includes("0/6") &&
        unverified.textContent.includes("not been checked for setup yet") &&
        unverified.textContent.includes(
          "latest setup check for this profile did not succeed",
        ) &&
        unverified.textContent.includes(
          "does not match the selected profile",
        ) &&
        unverified.textContent.includes(
          "current profile and adapter bindings are unverified",
        ),
      "missing, changed, failed, or incorrectly bound setup records were presented as successful",
    );
    unmount();

    mount(
      <ProjectSetup
        project={fresh}
        setup={{
          ...finalized,
          selected_profiles: finalized.selected_profiles.map((selection) =>
            selection.role === "code_reviewer"
              ? { ...selection, current_adapter_hash: null }
              : selection
          ),
          probe_receipts: finalized.probe_receipts.map((receipt) =>
            receipt.role === "plan_reviewer"
              ? { ...receipt, capability_key: null }
              : receipt
          ),
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      document.querySelector('[aria-label="Agent verification"]')
            ?.querySelectorAll("p.success").length === 4 &&
        document.querySelector('.trip-setup > p[role="status"]')?.textContent
          ?.includes("Code Reviewer") &&
        document.querySelector('.trip-setup > p[role="status"]')?.textContent
          ?.includes("Plan Reviewer"),
      "an unavailable adapter binding or historical unbound receipt was treated as verified",
    );
    unmount();

    localStorage.clear();
    mount(
      <ProjectSetup
        project={fresh}
        setup={{
          ...finalized,
          state: "preflight_complete",
          approved_preimages_hash: null,
          final_source_set_hash: null,
          final_files: [],
          installation_source_binding_complete: false,
          installation_source_binding_reason:
            "Finalize the post-preflight installation bytes before human approval",
        }}
        onChanged={noop}
        onViewSession={cmuxFixture}
      />,
    );
    check(
      findButton("Approve installation").disabled &&
        step()?.textContent?.includes(
          "becomes available after the final preview is prepared",
        ),
      "approval was offered, or left unexplained, before the preview exists",
    );
    const sent = requests.length;
    click("Prepare final file preview");
    await settle();
    check(
      requests.length === sent + 1 &&
        requests.at(-1)?.action === "finalize_installation" &&
        requests.at(-1)?.proposal_hash === "proposal-hash-1",
      "preparing the preview did not request only the exact finalization",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Waiting after restart lists only current sessions with an enabled step", () => {
  const unfinished = (id: string, attempt: string, title: string): Task => ({
    ...task,
    id,
    title,
    active_attempt: { ...task.active_attempt!, id: attempt },
  });
  const tasks: Task[] = [
    unfinished("AJ-1", "a1", "Resumable task"),
    unfinished("AJ-2", "a2", "Fresh continuation task"),
    { ...unfinished("AJ-3", "a3", "Completed task"), lifecycle: "done" },
  ];
  const row = (session: string, attempt: string, taskId: string) => ({
    session_id: session,
    attempt_id: attempt,
    task_id: taskId,
    source: "planned_shutdown",
    state: "parked",
    reason: "fixture",
    result: {},
    updated_at: "now",
  });
  const action = (
    session: string,
    attempt: string,
    taskId: string,
    kind: ContinuationAction["kind"],
    operation: string,
    enabled = true,
  ): ContinuationAction => ({
    kind,
    enabled,
    reason: `Step for ${session}`,
    owner: "human",
    operation,
    binding: { session_id: session, attempt_id: attempt, task_id: taskId },
  });
  const restartState = (
    rows: ReturnType<typeof row>[],
    actions: ContinuationAction[],
  ): AppState => ({
    ...liveBase,
    tasks,
    attention: [],
    restart_candidates: rows,
    continuation_actions: actions,
  });
  const allRows = [
    row("s-resume", "a1", "AJ-1"),
    row("s-fresh", "a2", "AJ-2"),
    row("s-completed", "a3", "AJ-3"),
    row("s-stale", "a-old", "AJ-1"),
    row("s-missing-task", "a9", "AJ-404"),
    row("s-no-action", "a2", "AJ-2"),
    row("s-waiting", "a1", "AJ-1"),
  ];
  const allActions = [
    action("s-resume", "a1", "AJ-1", "exact_resume", "restart_resume"),
    action("s-fresh", "a2", "AJ-2", "continue_fresh_dispatch", "continue"),
    action("s-completed", "a3", "AJ-3", "exact_resume", "restart_resume"),
    action("s-stale", "a-old", "AJ-1", "exact_resume", "restart_resume"),
    action("s-missing-task", "a9", "AJ-404", "exact_resume", "restart_resume"),
    action(
      "s-waiting",
      "a1",
      "AJ-1",
      "wait_for_capacity",
      "wait_for_capacity",
      false,
    ),
  ];
  const bulk = () =>
    [...document.querySelectorAll<HTMLButtonElement>(".restart-tools button")]
      .find((button) =>
        button.textContent?.startsWith("Resume eligible sessions")
      );
  try {
    mount(
      <Workspace
        state={restartState(allRows, allActions)}
        onSelect={noop}
        onChanged={noop}
      />,
    );
    const urgent = document.querySelector(".restart-candidates");
    const urgentRows = [
      ...(urgent?.querySelectorAll(".restart-candidate") ?? []),
    ];
    check(
      urgentRows.length === 2,
      `expected two current restart rows, saw ${urgentRows.length}`,
    );
    check(
      urgentRows[0].textContent?.includes("Resumable task") &&
        urgentRows[0].textContent.includes(
          "Can resume the same conversation",
        ) &&
        urgentRows[1].textContent?.includes("Fresh continuation task") &&
        urgentRows[1].textContent.includes("Can continue with a new session"),
      "current rows do not name their projected step",
    );
    check(
      !urgent?.textContent?.includes("resume it or let it continue"),
      "the section still promises resume to every session",
    );
    const history = document.querySelector(".restart-history");
    check(
      history?.querySelector("summary")?.textContent ===
        "Earlier restart sessions (5)",
      `history reads ${history?.querySelector("summary")?.textContent}`,
    );
    check(
      !history?.textContent?.includes("Can resume the same conversation"),
      "a non-current row offered resume",
    );
    check(
      !!bulk() && !bulk()!.disabled,
      "bulk resume is not offered for an exact resume",
    );
    unmount();
    // Fresh continuation alone never enables bulk resume.
    mount(
      <Workspace
        state={restartState([row("s-fresh", "a2", "AJ-2")], [
          action(
            "s-fresh",
            "a2",
            "AJ-2",
            "continue_fresh_dispatch",
            "continue",
          ),
        ])}
        onSelect={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelectorAll(".restart-candidates .restart-candidate")
        .length === 1,
      "the fresh continuation row is not current",
    );
    check(
      !!bulk() && bulk()!.disabled,
      "bulk resume was enabled for a fresh continuation",
    );
    unmount();
    // Only historical rows: no urgent section at all.
    mount(
      <Workspace
        state={restartState([row("s-completed", "a3", "AJ-3")], [
          action("s-completed", "a3", "AJ-3", "exact_resume", "restart_resume"),
        ])}
        onSelect={noop}
        onChanged={noop}
      />,
    );
    check(
      !document.querySelector(".restart-candidates"),
      "a completed task was shown as urgent recovery",
    );
    check(
      !!bulk() && bulk()!.disabled,
      "bulk resume was enabled for a completed task",
    );
  } finally {
    unmount();
  }
});

async function mountLiveApp(page: string, state: AppState) {
  const live = liveHarness();
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.setItem("agenticjira.page", page);
  mount(<App />);
  await settle();
  live.reads[0].resolve(state);
  await settle();
  return live;
}
const answeredNatively: PermissionRequest["native_resolution"] = {
  kind: "tool_finished",
  hook_event_id: "hook-post-1",
  tool_use_id: "tool-1",
  observed_at: "2026-09-23T00:01:00Z",
};
const permissionItem = railItem(
  "permission_request:pr1",
  "permission",
  "Manager · shell",
  {
    kind: "permission_request",
    project_id: "p1",
    task_id: "AJ-1",
    attempt_id: "a1",
    session_id: "s1",
    request_id: "pr1",
    request_revision: 3,
  },
);

Deno.test("A permission wait stays visible beside an independent hold and opens its exact request", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const methods: string[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      return new Response("[]");
    }) as typeof fetch;
  const recoveryItem = railItem(
    "recovery_record:r1",
    "recovery",
    "Recovery needed",
    {
      kind: "recovery_record",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      recovery_id: "r1",
    },
  );
  const held: Task = {
    ...task,
    attention: "needs_recovery",
    permission_waiting: true,
  };
  const permissionSession: Session = {
    ...managerSession,
    native_prompt: {
      hook_event_id: "hook-permission",
      kind: "permission_prompt",
      observed_at: "2026-09-23T00:00:00Z",
      dismissed: false,
    },
  };
  const answered: PermissionRequest = {
    ...pendingPermission,
    id: "pr-native",
    tool_name: "python",
    actionable: false,
    native_resolution: answeredNatively,
  };
  const heldState = (
    revision: string,
    requests: PermissionRequest[],
    sessions = [permissionSession],
  ) =>
    snapshotAt("service-a", revision, {
      tasks: [held],
      active_sessions: sessions,
      recovery: [{
        id: "r1",
        session_id: "s1",
        attempt_id: "a1",
        state: "attention_required",
        detail: {},
      }],
      permission_requests: requests,
      attention: [
        recoveryItem,
        ...(requests.some((request) => request.actionable)
          ? [permissionItem]
          : []),
      ],
      task_actions: [{
        task_id: "AJ-1",
        item_id: recoveryItem.id,
        action: { kind: "resolve_issue", label: "Resolve issue" },
        item_ids: [recoveryItem.id, permissionItem.id],
      }],
    });
  const focused = () =>
    document.activeElement?.getAttribute("data-attention-target");
  localStorage.clear();
  try {
    const live = await mountLiveApp(
      "board",
      heldState("70", [pendingPermission, answered]),
    );
    const card = document.querySelector(".task-card");
    const permission = card?.querySelector<HTMLButtonElement>(
      ".task-permission-action",
    );
    check(
      card?.querySelector(".status-badge")?.textContent ===
          "Manual action needed" &&
        card.querySelector(".task-next-action")?.textContent?.startsWith(
          "Resolve issue",
        ) &&
        permission?.textContent?.includes("Manager wants to use shell"),
      `the card hid the permission wait or the independent hold: ${card?.textContent}`,
    );
    const approvals = [...document.querySelectorAll(".waiting-link")]
      .find((link) => link.textContent?.startsWith("Approvals"));
    check(
      approvals?.querySelector(".count")?.textContent === "1" &&
        document.querySelectorAll(".wait-notices li").length === 1 &&
        document.querySelector(".wait-notices button")?.textContent?.startsWith(
          "Review approval request:",
        ) &&
        !document.querySelector(".wait-notices")?.textContent?.includes(
          "LLMRelay cannot answer it",
        ),
      "an answered request or duplicate terminal-only permission notice was announced as waiting",
    );
    act(() => permission!.click());
    await settle();
    check(
      focused() === "permission_request:pr1" &&
        !document.querySelector('[role="dialog"]'),
      `the card did not open its exact request: ${focused()}`,
    );
    const inbox = document.querySelector("#workspace-approvals")!;
    check(
      inbox.querySelectorAll(".approval-actions").length === 1 &&
        inbox.textContent?.includes("Answered in the agent (1)") &&
        inbox.textContent.includes("the agent reported the tool finished"),
      "native resolution was not kept as separate, non-actionable history",
    );
    const sessionArticle = () =>
      document.querySelector('[data-attention-target="session:s1"]');
    check(
      sessionArticle()?.textContent?.includes("Open Approvals") &&
        !sessionArticle()?.querySelector(".session-native-prompt"),
      "SessionTree contradicted the actionable app approval with a terminal-only permission notice",
    );
    act(() => document.querySelector<HTMLButtonElement>(".task-row")!.click());
    await settle();
    const header = document.querySelector(
      '[role="dialog"] .task-dialog-permission',
    );
    check(
      header?.textContent?.includes("Manager wants to use shell") &&
        document.querySelector('[role="dialog"] .task-dialog-next button')
            ?.textContent === "Resolve issue",
      `the header dropped the permission wait or the hold: ${header?.textContent}`,
    );
    act(() => header!.querySelector("button")!.click());
    await settle();
    check(
      !document.querySelector('[role="dialog"]') &&
        focused() === "permission_request:pr1",
      `the header did not open its exact request: ${focused()}`,
    );
    const independent: Session = {
      ...permissionSession,
      id: "s-other",
      role_generation_id: "g-other",
      role: "implementer",
    };
    const failed: Session = {
      ...permissionSession,
      native_turn: {
        accepted_hook_event_id: "hook-accept",
        accepted_at: "2026-09-23T00:00:00Z",
        failure: {
          hook_event_id: "hook-failure",
          kind: "rate_limit",
          provider_error: "rate_limit",
          details: null,
          observed_at: "2026-09-23T00:01:00Z",
        },
      },
    };
    live.waits.at(-1)!.resolve(
      changedTo(
        heldState("71", [pendingPermission, answered], [failed, independent]),
      ),
    );
    await settle();
    check(
      document.querySelectorAll(".wait-notices li").length === 3 &&
        document.querySelector(".wait-notices")?.textContent?.includes(
          "latest turn stopped: a rate or usage limit was reached",
        ) &&
        document.querySelector(".wait-notices")?.textContent?.includes(
          "LLMRelay cannot answer it",
        ) &&
        sessionArticle()?.querySelector(".session-turn-failure strong")
            ?.textContent === "Its latest turn stopped: a rate or usage limit was reached" &&
        !sessionArticle()?.querySelector(".session-native-prompt") &&
        document.querySelector(
          '[data-attention-target="session:s-other"] .session-native-prompt',
        ),
      "approval priority hid an independent failure or another session's native permission prompt",
    );
    live.waits.at(-1)!.resolve(changedTo(heldState("72", [
      {
        ...pendingPermission,
        actionable: false,
        native_resolution: answeredNatively,
      },
      answered,
    ])));
    await settle();
    check(
      document.querySelectorAll(".wait-notices li").length === 1 &&
        document.querySelector(".wait-notices")?.textContent?.includes(
          "LLMRelay cannot answer it",
        ) &&
        sessionArticle()?.querySelector(".session-native-prompt") &&
        !document.querySelector(".task-permission-action") &&
        !document.querySelector("#workspace-approvals .approval-actions") &&
        document.querySelector("#workspace-approvals")?.textContent?.includes(
          "Answered in the agent (2)",
        ),
      "an answered request stayed actionable or its tool outcome incorrectly retired the standing native prompt",
    );
    check(
      methods.every((method) => method === "GET"),
      `navigation dispatched a mutation: ${methods}`,
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("An uncertain approval refreshes and is never resent automatically", async () => {
  const bodies: Array<Record<string, unknown>> = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)));
      throw new TypeError("Load failed");
    }) as typeof fetch;
  let refreshed = 0;
  localStorage.clear();
  try {
    mount(
      <ApprovalInbox
        state={{ ...liveBase, permission_requests: [pendingPermission] }}
        onSelect={noop}
        onChanged={() => refreshed++}
      />,
    );
    click("Approve once");
    await settle();
    await settle();
    check(
      bodies.length === 1 && bodies[0].kind === "decide_permission" &&
        bodies[0].request_id === "pr1" && refreshed === 1,
      `an uncertain decision was resent or not refreshed: ${bodies.length}/${refreshed}`,
    );
    check(
      document.body.textContent?.includes("it was not sent again"),
      "the uncertain decision did not explain that nothing was resent",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Browser notifications need this page's opt-in, announce each new wait once, and never replay or act", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const priorHasFocus = document.hasFocus;
  const methods: string[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      return new Response("[]");
    }) as typeof fetch;
  class FakeNotification {
    static permission: NotificationPermission = "default";
    static answer: NotificationPermission = "granted";
    static requestPermission() {
      FakeNotification.permission = FakeNotification.answer;
      return Promise.resolve(FakeNotification.answer);
    }
    onclick: (() => void) | null = null;
    constructor(
      readonly title: string,
      readonly options?: NotificationOptions,
    ) {
      shown.push(this);
    }
    close() {}
  }
  const shown: FakeNotification[] = [];
  let pageFocused = false;
  document.hasFocus = () => pageFocused;
  const request = (id: string, tool: string): PermissionRequest => ({
    ...pendingPermission,
    id,
    tool_name: tool,
  });
  const failed: Session = {
    ...managerSession,
    id: "s-fail",
    role: "final_verifier",
    native_turn: {
      accepted_hook_event_id: "hook-accept",
      accepted_at: "2026-09-29T17:00:00Z",
      failure: {
        hook_event_id: "hook-fail-1",
        kind: "overloaded",
        provider_error: "Selected model is at capacity.",
        details: null,
        observed_at: "2026-09-29T17:11:27Z",
      },
    },
  };
  const at = (
    incarnation: string,
    revision: string,
    requests: PermissionRequest[],
    sessions: Session[] = [managerSession],
  ) =>
    snapshotAt(incarnation, revision, {
      permission_requests: requests,
      active_sessions: sessions,
    });
  const listed = () =>
    document.querySelector(".wait-notices")?.textContent ?? "";
  const focused = () =>
    document.activeElement?.getAttribute("data-attention-target");
  const advance =
    (live: ReturnType<typeof liveHarness>) => (state: AppState) => {
      live.waits.at(-1)!.resolve(changedTo(state));
      return settle();
    };
  const hasEnable = () =>
    [...document.querySelectorAll("button")].some((button) =>
      button.textContent === "Enable browser notifications"
    );
  localStorage.clear();
  try {
    await mountLiveApp(
      "board",
      at("service-a", "1", [request("pr1", "shell")]),
    );
    check(
      document.body.textContent?.includes("cannot show notifications here") &&
        listed().includes("wants to use shell"),
      "an unavailable Notification API hid the in-page wait or its fallback",
    );
    unmount();

    Object.defineProperty(window, "Notification", {
      configurable: true,
      writable: true,
      value: FakeNotification,
    });
    // Blocked for the origin: the page still lists and opens every exact wait.
    FakeNotification.permission = "denied";
    const blocked = await mountLiveApp(
      "board",
      at("service-a", "1", [request("pr1", "shell")]),
    );
    await advance(blocked)(
      at("service-a", "2", [request("pr1", "shell"), request("pr2", "python")]),
    );
    check(
      document.body.textContent?.includes("blocked for this site") &&
        !hasEnable() &&
        shown.length === 0 && listed().includes("wants to use python"),
      "a blocked origin offered Enable, raised an alert, or hid the in-page wait",
    );
    const pythonWait = [...document.querySelectorAll(".wait-notices li")]
      .find((item) => item.textContent?.includes("wants to use python"));
    act(() => pythonWait!.querySelector("button")!.click());
    await settle();
    check(
      focused() === "permission_request:pr2" &&
        !document.querySelector('[role="dialog"]'),
      `a blocked origin lost exact navigation: ${focused()}`,
    );
    unmount();

    // Denied when asked: the same in-page fallback, still no alert.
    FakeNotification.permission = "default";
    FakeNotification.answer = "denied";
    const refused = await mountLiveApp(
      "board",
      at("service-a", "1", [request("pr1", "shell")]),
    );
    click("Enable browser notifications");
    await settle();
    await advance(refused)(
      at("service-a", "2", [request("pr1", "shell"), request("pr2", "python")]),
    );
    check(
      document.body.textContent?.includes("blocked for this site") &&
        !hasEnable() &&
        shown.length === 0 && listed().includes("wants to use python"),
      "a denied request raised an alert or hid the in-page wait",
    );
    unmount();

    // Permission granted to the origin earlier is not this page's opt-in.
    FakeNotification.permission = "granted";
    FakeNotification.answer = "granted";
    const live = await mountLiveApp(
      "board",
      at("service-a", "10", [request("pr1", "shell")]),
    );
    const next = advance(live);
    check(
      document.body.textContent?.includes(
        "Browser notifications are optional",
      ) && hasEnable(),
      "a previously granted origin switched alerts on without Enable",
    );
    await next(
      at("service-a", "11", [
        request("pr1", "shell"),
        request("pr2", "python"),
      ]),
    );
    check(
      shown.length === 0 && listed().includes("wants to use python"),
      "a granted origin alerted before the page opted in",
    );
    click("Enable browser notifications");
    await settle();
    check(
      document.body.textContent?.includes("Browser notifications are on") &&
        shown.length === 0,
      "enabling notifications replayed waits that were already listed",
    );
    const current = [
      request("pr1", "shell"),
      request("pr2", "python"),
      request("pr3", "npm"),
    ];
    await next(at("service-a", "12", current));
    check(
      shown.length === 1 &&
        shown[0].options?.tag === "llmrelay:service-a:permission:pr3" &&
        !!shown[0].options?.body?.includes("does not approve or run anything"),
      `a new wait was not announced exactly once: ${
        shown.map((item) => item.options?.tag)
      }`,
    );
    await next(at("service-a", "13", current, [managerSession, failed]));
    await next(at("service-a", "14", current, [managerSession, failed]));
    check(
      shown.length === 2 && shown[1].title.includes("latest turn stopped") &&
        shown[1].options?.tag ===
          "llmrelay:service-a:turn_failure:s-fail:hook-fail-1" &&
        listed().includes("model is overloaded or at capacity"),
      "a failed turn was not announced once with its plain failure explanation",
    );
    act(() => shown[0].onclick?.());
    await settle();
    check(
      focused() === "permission_request:pr3",
      `the notification opened ${focused()}`,
    );

    pageFocused = true;
    await next(
      at("service-a", "15", [...current, request("pr4", "cargo")], [
        managerSession,
        failed,
      ]),
    );
    check(
      shown.length === 2 && listed().includes("wants to use cargo"),
      "a focused page raised a browser notification instead of the in-page notice",
    );
    pageFocused = false;
    live.waits.at(-1)!.resolve({
      outcome: "reset",
      incarnation: "service-b",
      revision: "1",
      state: at("service-b", "1", [
        request("pr3", "npm"),
        request("pr5", "make"),
      ]),
    });
    await settle();
    check(
      shown.length === 2 && listed().includes("wants to use make"),
      "a reconnected service replayed alerts or hid its current waits",
    );
    await next(at("service-b", "2", [
      {
        ...request("pr3", "npm"),
        actionable: false,
        native_resolution: answeredNatively,
      },
      request("pr5", "make"),
      request("pr6", "gradle"),
    ]));
    check(
      shown.length === 3 &&
        shown[2].options?.tag === "llmrelay:service-b:permission:pr6" &&
        !listed().includes("wants to use npm"),
      `the new incarnation's alert lost its identity or an answered wait stayed: ${
        shown[2]?.options?.tag
      }`,
    );
    const prompted: Session = {
      ...managerSession,
      native_prompt: {
        hook_event_id: "displayed-notice",
        kind: "agent_needs_input",
        observed_at: "2026-10-01T00:00:00Z",
        dismissed: false,
      },
    };
    await next(at("service-b", "3", [request("pr6", "gradle")], [prompted]));
    const noticeAlert = shown.at(-1)!;
    check(
      noticeAlert.options?.tag?.endsWith(":displayed-notice") &&
        listed().includes("waiting for your input"),
      "a generic notice did not surface",
    );
    const dismissed: Session = {
      ...prompted,
      native_prompt: { ...prompted.native_prompt!, dismissed: true },
    };
    const dismissedSnapshot = at("service-b", "4", [request("pr6", "gradle")], [
      dismissed,
    ]);
    await next(dismissedSnapshot);
    check(
      !listed().includes("waiting for your input") &&
        listed().includes("wants to use gradle"),
      "dismissal hid an exact approval or kept the generic notification",
    );
    const readsBeforeDismissedClick = live.reads.length;
    act(() => noticeAlert.onclick?.());
    await settle();
    check(
      live.reads.length === readsBeforeDismissedClick + 1 &&
        document.body.textContent?.includes(
          "this notice changed or was dismissed",
        ),
      "a dismissed browser alert acted on stale presentation",
    );
    live.reads.at(-1)!.resolve(dismissedSnapshot);
    await settle();
    const countBeforeLaterNotice = shown.length;
    await next(
      at("service-b", "5", [request("pr6", "gradle")], [{
        ...prompted,
        native_prompt: {
          ...prompted.native_prompt!,
          hook_event_id: "later-same-turn-notice",
        },
      }]),
    );
    check(
      shown.length === countBeforeLaterNotice + 1 &&
        shown.at(-1)?.options?.tag?.endsWith(":later-same-turn-notice"),
      "a later same-turn notification was swallowed by dismissal",
    );
    const reads = live.reads.length;
    act(() => shown[0].onclick?.());
    await settle();
    check(
      document.body.textContent?.includes(
        "this notice changed or was dismissed",
      ) &&
        live.reads.length === reads + 1 &&
        focused() !== "permission_request:pr3",
      "a stale notification opened a resolved request or did not refresh",
    );
    check(
      methods.every((method) => method === "GET"),
      `notifications dispatched a mutation: ${methods}`,
    );
  } finally {
    unmount();
    Reflect.deleteProperty(window, "Notification");
    document.hasFocus = priorHasFocus;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Session Access keeps the open process apart from reports, accepted turns, failed turns and native prompts", () => {
  const access = {
    routes: {},
    discarding: {},
    routeFor: () => undefined,
    view: () =>
      Promise.resolve<CmuxViewOutcome>({
        state: "pending",
        message: "",
        retry_available: false,
      }),
    take: () => Promise.resolve(),
    release: () => Promise.resolve(),
    discard: () => Promise.resolve(),
    close: () => {},
    refresh: () => {},
  };
  const acceptedAt = "2026-09-30T10:00:00Z";
  const reported: Session = {
    ...managerSession,
    id: "s-report",
    role: "implementer",
    readiness: "busy",
    reported_in_latest_invocation: true,
    native_turn: {
      accepted_hook_event_id: "hook-accept",
      accepted_at: acceptedAt,
      failure: null,
    },
  };
  const failed: Session = {
    ...managerSession,
    id: "s-fail",
    role: "final_verifier",
    native_turn: {
      accepted_hook_event_id: "hook-accept-2",
      accepted_at: acceptedAt,
      failure: {
        hook_event_id: "hook-fail",
        kind: "overloaded",
        provider_error:
          "Selected model is at capacity. Please try a different model.",
        details: null,
        observed_at: "2026-09-30T10:05:00Z",
      },
    },
  };
  const prompted: Session = {
    ...managerSession,
    id: "s-prompt",
    native_prompt: {
      hook_event_id: "hook-prompt",
      kind: "elicitation_dialog",
      observed_at: acceptedAt,
    },
  };
  const waiting: Session = {
    ...managerSession,
    id: "s-perm",
    native_prompt: {
      hook_event_id: "hook-app-permission",
      kind: "permission_prompt",
      observed_at: acceptedAt,
    },
  };
  const candidate = (
    consumedAt: string | null,
    createdAt = "2026-09-30T10:10:00Z",
  ) => ({
    id: "report-1",
    outcome: "candidate_ready",
    created_at: createdAt,
    consumed_at: consumedAt,
  });
  const pendingCandidate: Session = {
    ...reported,
    id: "s-candidate",
    latest_invocation_report: candidate(null),
  };
  const processedCandidate: Session = {
    ...reported,
    id: "s-processed",
    latest_invocation_report: candidate("2026-09-30T10:11:00Z"),
  };
  const movedOn: Session = {
    ...reported,
    id: "s-moved-on",
    latest_invocation_report: candidate(null, "2026-09-30T09:00:00Z"),
  };
  const failedWithReport: Session = {
    ...failed,
    id: "s-fail-report",
    latest_invocation_report: candidate(null),
  };
  // A supported prompt observed after the StopFailure of the same accepted turn.
  const failedThenPrompted: Session = {
    ...failed,
    id: "s-fail-prompt",
    native_prompt: {
      hook_event_id: "hook-prompt-after-failure",
      kind: "permission_prompt",
      observed_at: "2026-09-30T10:06:00Z",
    },
  };
  try {
    mount(
      <SessionTree
        sessions={[
          reported,
          failed,
          prompted,
          waiting,
          pendingCandidate,
          processedCandidate,
          movedOn,
          failedWithReport,
          failedThenPrompted,
        ]}
        access={access}
        permissionRequests={[
          { ...pendingPermission, session_id: "s-perm" },
          {
            ...pendingPermission,
            id: "pr-elicitation",
            session_id: "s-prompt",
          },
        ]}
        setupProjectId={() => undefined}
        onOpenSetup={noop}
      />,
    );
    const article = (id: string) =>
      document.querySelector(`[data-attention-target="session:${id}"]`)!;
    const label = (id: string) =>
      article(id).querySelector(".session-state")?.textContent;
    const text = (id: string) => article(id).textContent ?? "";
    check(
      label("s-report") === "Report submitted" &&
        text("s-report").includes("Session open") &&
        text("s-report").includes(
          `Latest turn accepted by the agent ${
            new Date(acceptedAt).toLocaleString()
          }`,
        ) && text("s-report").includes("does not mean the task is complete"),
      `a submitted report read as active work or completion: ${
        text("s-report")
      }`,
    );
    check(
      label("s-fail") === "Turn stopped with an error" &&
        text("s-fail").includes("Session open") &&
        text("s-fail").includes("the model is overloaded or at capacity") &&
        text("s-fail").includes(
          "Selected model is at capacity. Please try a different model.",
        ) &&
        text("s-fail").includes(
          "does not retry or switch models in response to this notice",
        ),
      `a failed turn was not explained apart from its open process: ${
        text("s-fail")
      }`,
    );
    const promptButtons = [...article("s-prompt").querySelectorAll("button")]
      .map((button) => button.textContent ?? "");
    check(
      label("s-prompt") === "Waiting for your approval" &&
        text("s-prompt").includes("LLMRelay cannot answer this prompt") &&
        promptButtons.includes("Take control") &&
        !promptButtons.some((button) => /Approve|Deny/.test(button)),
      `a native prompt offered an app decision: ${promptButtons}`,
    );
    check(
      label("s-perm") === "Waiting for your approval",
      `permission wait reads ${label("s-perm")}`,
    );
    check(
      text("s-perm").includes("Open Approvals") &&
        !article("s-perm").querySelector(".session-native-prompt"),
      "a generic permission notification contradicted the app's actionable approval",
    );
    check(
      label("s-candidate") ===
          "Implementation submitted — awaiting processing" &&
        label("s-processed") ===
          "Implementation submitted — awaiting verification" &&
        text("s-processed").includes("Session open") &&
        text("s-processed").includes("does not mean the task is complete"),
      `candidate submission read as ${label("s-candidate")} / ${
        label("s-processed")
      }`,
    );
    check(
      label("s-moved-on") === "Running" &&
        text("s-moved-on").includes(
          "is history: the agent accepted a newer turn",
        ) &&
        !text("s-moved-on").includes("Implementation submitted"),
      `a report older than the accepted turn still set the state: ${
        label("s-moved-on")
      }`,
    );
    check(
      label("s-fail-report") === "Turn stopped with an error",
      `a pending candidate report hid the failed turn: ${
        label("s-fail-report")
      }`,
    );
    const bothButtons = [...article("s-fail-prompt").querySelectorAll("button")]
      .map((button) => button.textContent ?? "");
    check(
      label("s-fail-prompt") === "Turn stopped with an error" &&
        text("s-fail-prompt").includes("Session open") &&
        text("s-fail-prompt").includes(
          "does not retry or switch models in response to this notice",
        ) &&
        text("s-fail-prompt").includes("LLMRelay cannot answer this prompt") &&
        !text("s-fail-prompt").includes("Implementation submitted") &&
        !text("s-fail-prompt").includes("Finished its turn") &&
        bothButtons.includes("Take control") &&
        !bothButtons.some((button) =>
          /Approve|Deny|Retry|Switch model/.test(button)
        ),
      `a later prompt replaced the failed turn or dropped its output route: ${
        text("s-fail-prompt")
      }`,
    );
    const verifying: Task = {
      ...task,
      active_attempt: { ...task.active_attempt!, phase: "final_review" },
    };
    const stopped = taskStatus(verifying, {
      sessions: [{ ...failed, attempt_id: "a1" }],
    });
    check(
      stopped.label === "Agent turn stopped" && stopped.tone === "danger" &&
        stopped.detail.includes("Its session is still open"),
      `a failed turn still read as verification: ${stopped.label}`,
    );
    check(
      taskStatus({ ...verifying, attention: "needs_recovery" }, {
        sessions: [failed],
      }).label ===
        "Manual action needed",
      "a failed turn replaced an independent hold",
    );
    const stoppedThenPrompted = taskStatus(verifying, {
      sessions: [failedThenPrompted],
    });
    check(
      stoppedThenPrompted.label === "Agent turn stopped" &&
        stoppedThenPrompted.tone === "danger" &&
        stoppedThenPrompted.detail.includes(
          "LLMRelay does not retry or switch models in response to this notice.",
        ) &&
        stoppedThenPrompted.detail.includes(
          "asking for permission in its own terminal",
        ) &&
        !stoppedThenPrompted.completed,
      `a later prompt hid the failed turn on the task: ${stoppedThenPrompted.label}`,
    );
    check(
      taskStatus({ ...verifying, permission_waiting: true }, {
            sessions: [failedThenPrompted],
          })
            .label === "Waiting for your approval" &&
        taskStatus({ ...verifying, attention: "needs_recovery" }, {
            sessions: [failedThenPrompted],
          })
            .label === "Manual action needed",
      "failed-turn precedence displaced a permission wait or an independent hold",
    );
  } finally {
    unmount();
  }
});

Deno.test("Failed session stop and native notice dismissal keep exact requests and honest refreshed state", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  let output = "";
  let fail: (error: Error) => void = noop;
  let respond: () => Response | Promise<Response> = () =>
    new Promise((_resolve, reject) => {
      fail = reject;
    });
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return respond();
    }) as typeof fetch;
  const stopped: Session = {
    ...managerSession,
    readiness: "busy",
    native_turn: {
      accepted_hook_event_id: "accepted",
      accepted_at: "2026-10-01T00:00:00Z",
      failure: {
        hook_event_id: "failure",
        kind: "overloaded",
        provider_error: "raw-provider-error",
        details: null,
        observed_at: "2026-10-01T00:00:01Z",
      },
    },
    failed_session_stop: {
      task_id: "AJ-1",
      attempt_id: "a1",
      expected_task_version: 7,
      session_id: managerSession.id,
      role_generation_id: managerSession.role_generation_id,
      transcript_epoch: "epoch",
      process_identity: {
        pid: 42,
        process_group_id: 42,
        native_start_marker: "start",
        observed_started_at: "2026-10-01T00:00:00Z",
      },
      accepted_hook_event_id: "accepted",
      failure_source: {
        source: "failure_hook",
        failure_hook_event_id: "failure",
      },
    },
  };
  const prompted: Session = {
    ...managerSession,
    id: "prompt-session",
    role_generation_id: "prompt-generation",
    native_prompt: {
      hook_event_id: "notice-1",
      kind: "agent_needs_input",
      observed_at: "2026-10-01T00:00:00Z",
      dismissed: false,
      dismissal: {
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "prompt-session",
        role_generation_id: "prompt-generation",
        transcript_epoch: "prompt-epoch",
        accepted_hook_event_id: "prompt-turn",
        raw_wait_start_hook_event_id: "prompt-turn",
        displayed_boundary_hook_event_id: "notice-2",
      },
    },
  };
  const access = {
    routes: {},
    discarding: {},
    routeFor: () => undefined,
    view: (id: string) => {
      output = id;
      return Promise.resolve<CmuxViewOutcome>({
        state: "pending",
        message: "",
        retry_available: false,
      });
    },
    take: () => Promise.resolve(),
    release: () => Promise.resolve(),
    discard: () => Promise.resolve(),
    close: noop,
    refresh: () => {
      refreshes += 1;
    },
  };
  const render = (failed: Session, notice: Session) => (
    <SessionTree
      sessions={[failed, notice]}
      access={access}
      permissionRequests={[{ ...pendingPermission, session_id: notice.id }]}
      setupProjectId={() => undefined}
      onOpenSetup={noop}
    />
  );
  const article = (id: string) =>
    document.querySelector(`[data-attention-target="session:${id}"]`)!;
  const receipt = (state: string) =>
    new Response(JSON.stringify({
      result: {
        operation_id: requests.at(-1)?.operation_id,
        entity_kind: "session",
        entity_id: requests.at(-1)?.session_id,
        version: null,
        state,
        detail: {},
      },
    }));
  try {
    mount(render(stopped, prompted));
    act(() => {
      findButton("Stop failed session and pause task").click();
      findButton("Stop failed session and pause task").click();
    });
    await settle();
    const pending = [...article(stopped.id).querySelectorAll("button")].find((
      button,
    ) => button.textContent === "Checking stop and exit…");
    check(
      pending?.disabled && requests.length === 1,
      "the pending stop allowed a second click",
    );
    const { operation_id: stopId, kind, ...binding } = requests[0];
    check(
      kind === "stop_failed_session" && typeof stopId === "string" &&
        JSON.stringify(binding) === JSON.stringify(stopped.failed_session_stop),
      "the stop did not submit its projected exact binding",
    );
    fail(new TypeError("connection ended after dispatch"));
    await settle();
    check(
      article(stopped.id).textContent?.includes("outcome is uncertain") &&
        refreshes > 0,
      "unknown stop delivery was presented as success",
    );
    const stopping = {
      ...stopped,
      status: "interrupt_requested",
      failed_session_stop: null,
      failure_stop_pause: { control_id: "pause", state: "requested" },
    };
    unmount();
    mount(render(stopping, prompted));
    check(requests.length === 1, "reconnect replayed a stop without a click");
    const stopStorageKey = `llmrelay.failure.stop.${stopped.id}`;
    const savedStop = localStorage.getItem(stopStorageKey);
    respond = () => new Response(JSON.stringify({ error: "stop authority changed" }), { status: 409 });
    click("Check previous stop request");
    await settle();
    check(!!savedStop && localStorage.getItem(stopStorageKey) === savedStop &&
      JSON.stringify(requests[1]) === JSON.stringify(requests[0]),
    "a refusal on stop replay settled the earlier uncertain request");
    respond = () => receipt("stop_recovery_required");
    click("Check previous stop request");
    await settle();
    check(
      JSON.stringify(requests[2]) === JSON.stringify(requests[0]) &&
        localStorage.getItem(stopStorageKey) === null,
      "stop reconciliation invented new authority or an operation ID",
    );
    const paused = {
      ...stopping,
      status: "exited",
      failure_stop_pause: { control_id: "pause", state: "finished" },
    };
    rerender(render(paused, prompted));
    check(
      article(stopped.id).textContent?.includes("task is paused") &&
        article(stopped.id).textContent?.includes("Continue or Run next"),
      "verified exit lost the persistent task pause",
    );
    check(
      ![...article(stopped.id).querySelectorAll("button")].some((button) =>
        button.textContent?.includes("Stop failed")
      ),
      "a paused exited session offered another stop",
    );
    respond = () => receipt("native_prompt_dismissed");
    click("Dismiss notice");
    await settle();
    const { operation_id: dismissId, kind: dismissKind, ...dismissal } =
      requests[3];
    check(
      dismissKind === "dismiss_native_prompt" && dismissId !== stopId &&
        JSON.stringify(dismissal) ===
          JSON.stringify(prompted.native_prompt?.dismissal),
      "dismissal did not bind the displayed frontier",
    );
    const dismissed = {
      ...prompted,
      native_prompt: { ...prompted.native_prompt!, dismissed: true },
    };
    rerender(render(paused, dismissed));
    check(
      article(prompted.id).textContent?.includes(
        "Notice dismissed; native status unknown",
      ) &&
        article(prompted.id).textContent?.includes("Waiting for your approval"),
      "dismissal claimed resolution or hid an actionable approval",
    );
    const view = [...article(prompted.id).querySelectorAll("button")].find((
      button,
    ) => button.textContent === "View output")!;
    act(() => view.click());
    await settle();
    check(
      output === prompted.id,
      "dismissal lost the exact session output action",
    );
    check(
      taskStatus(task, { sessions: [dismissed] }).label !==
        "Waiting in the agent's terminal",
      "board still promoted the dismissed wait",
    );
    const later = {
      ...dismissed,
      native_prompt: {
        ...dismissed.native_prompt,
        dismissed: false,
        hook_event_id: "notice-3",
        dismissal: {
          ...prompted.native_prompt!.dismissal!,
          displayed_boundary_hook_event_id: "notice-3",
        },
      },
    };
    rerender(render(paused, later));
    click("Dismiss notice");
    await settle();
    check(
      requests[4].displayed_boundary_hook_event_id === "notice-3" &&
        requests[4].operation_id !== dismissId,
      "a later same-turn notice reused the old dismissal frontier",
    );
    const historyStopped: Session = {
      ...stopped,
      provider: "codex",
      native_turn: { ...stopped.native_turn!, failure: null },
      failed_session_stop: {
        ...stopped.failed_session_stop!,
        failure_source: {
          source: "codex_history",
          history_observation_id: "audit-failure",
        },
      },
    };
    rerender(render(historyStopped, later));
    respond = () => receipt("stop_requested");
    click("Stop failed session and pause task");
    await settle();
    const { operation_id: historyStopId, kind: historyKind, ...historyBinding } =
      requests[5];
    check(
      historyKind === "stop_failed_session" && historyStopId !== stopId &&
        JSON.stringify(historyBinding) ===
          JSON.stringify(historyStopped.failed_session_stop) &&
        !("failure_hook_event_id" in historyBinding),
      "a history-origin stop lost its tagged source or manufactured a failure hook",
    );
    check(
      requests.every((request) =>
        ["stop_failed_session", "dismiss_native_prompt"].includes(
          String(request.kind),
        )
      ),
      "a presentation control issued downstream work",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("A provider failure hold shows on exited and running sessions and Release provider hold posts its exact binding", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  let respond: () => Response | Promise<Response> = () =>
    new Response(JSON.stringify({
      result: {
        operation_id: requests.at(-1)?.operation_id,
        entity_kind: "provider_failure_hold",
        entity_id: "hold-billing",
        version: 8,
        state: "released",
        detail: {},
      },
    }));
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return respond();
    }) as typeof fetch;
  const access = {
    routes: {},
    discarding: {},
    routeFor: () => undefined,
    view: () =>
      Promise.resolve<CmuxViewOutcome>({
        state: "pending",
        message: "",
        retry_available: false,
      }),
    take: () => Promise.resolve(),
    release: () => Promise.resolve(),
    discard: () => Promise.resolve(),
    close: () => {},
    refresh: () => {
      refreshes += 1;
    },
  };
  const hold = (
    id: string,
    sessionId: string,
    overrides: Partial<Extract<ProviderFailureHold, { source: "failure_hook" }>> = {},
  ): Extract<ProviderFailureHold, { source: "failure_hook" }> => ({
    id,
    task_id: "AJ-1",
    task_version: 7,
    attempt_id: "a1",
    session_id: sessionId,
    role_generation_id: "g1",
    transcript_epoch: "epoch-1",
    accepted_hook_event_id: null,
    source: "failure_hook",
    failure_hook_event_id: `hook-${id}`,
    kind: "billing_error",
    cause: "the account's usage limit was reached",
    remedy: "Check the provider account's usage and billing.",
    attribution: "startup_invocation",
    created_at: "2026-10-01T15:00:00Z",
    expires_at: null,
    ...overrides,
  });
  const exited: Session = {
    ...managerSession,
    id: "s-exited",
    status: "exited",
    process_group_quiescent: true,
    provider_failure_holds: [hold("hold-billing", "s-exited")],
  };
  const cooling: Session = {
    ...managerSession,
    id: "s-cooling",
    provider: "claude",
    role: "implementer",
    role_generation_id: "g2",
    provider_failure_holds: [
      hold("hold-rate", "s-cooling", {
        role_generation_id: "g2",
        kind: "rate_limit",
        cause: "a rate or usage limit was reached",
        remedy: "Check the provider account's limits and usage allowance. This signal does not identify the specific limit or its reset time.",
        attribution: "prompt_id_matched",
        accepted_hook_event_id: "hook-accept",
        expires_at: "2026-10-01T15:01:00Z",
      }),
    ],
  };
  const usage: Session = {
    ...managerSession,
    id: "s-usage",
    provider: "codex",
    provider_failure_holds: [{
      id: "hold-usage",
      task_id: "AJ-1",
      task_version: 7,
      attempt_id: "a1",
      session_id: "s-usage",
      role_generation_id: "g1",
      transcript_epoch: "epoch-1",
      accepted_hook_event_id: "hook-usage-accept",
      source: "codex_history",
      history_observation_id: "audit-usage",
      kind: "usage_limit_exceeded",
      cause: "the usage allowance or plan access does not permit this request",
      remedy: "Check the provider account's usage allowance and plan access.",
      attribution: "accepted_turn_history",
      created_at: "2026-10-01T15:00:00Z",
      expires_at: null,
    }],
  };
  const render = (sessions: Session[]) => (
    <SessionTree
      sessions={sessions}
      access={access}
      setupProjectId={() => undefined}
      onOpenSetup={noop}
    />
  );
  const notice = (sessionId: string) =>
    document.querySelector(
      `[data-attention-target="session:${sessionId}"] .session-provider-hold`,
    );
  const primary = (sessionId: string) =>
    [...notice(sessionId)!.children]
      .filter((element) =>
        element.tagName === "STRONG" || element.tagName === "P"
      )
      .map((element) => element.textContent ?? "").join(" ");
  const releaseButton = (sessionId: string) =>
    [...notice(sessionId)!.querySelectorAll("button")].find((button) =>
      button.textContent?.includes("provider hold") || button.textContent === "Check previous release request"
    ) as HTMLButtonElement;
  try {
    mount(render([exited, cooling, usage]));
    check(
      primary("s-exited").includes(
        "Manager is on hold after a provider error",
      ) &&
        primary("s-exited").includes(
          "The provider reported a failure: the account's usage limit was reached",
        ) &&
        primary("s-exited").includes("This needs your action") &&
        primary("s-exited").includes("will not start, resume or send input") &&
        primary("s-exited").includes("does not restart the agent") &&
        !primary("s-exited").includes("ended"),
      `a startup-attributed hold claimed an ended turn or lost its plain explanation: ${
        primary("s-exited")
      }`,
    );
    check(
      primary("s-cooling").includes(
        "The provider reported a failure: a rate or usage limit was reached",
      ) &&
        primary("s-cooling").includes("Claude") &&
        primary("s-cooling").includes(
          "Check the provider account's limits and usage allowance. This signal does not identify the specific limit or its reset time.",
        ) &&
        primary("s-cooling").includes("short cooldown of its own") &&
        primary("s-cooling").includes("not the provider's reset time") &&
        !primary("s-cooling").includes("will not start") &&
        !primary("s-cooling").includes("ended"),
      `a cooldown claimed an ended turn, a provider reset or human-only release: ${
        primary("s-cooling")
      }`,
    );
    check(
      primary("s-usage").includes("usage allowance or plan access") &&
        primary("s-usage").includes("This needs your action") &&
        !primary("s-usage").includes("cooldown") &&
        !primary("s-usage").includes("reset") &&
        !primary("s-usage").includes("ended"),
      `usage classification promised a reset or completion, or lost plan access: ${primary("s-usage")}`,
    );
    const details = notice("s-exited")!.querySelector("details")!;
    check(
      !details.open &&
        details.textContent?.includes("startup_invocation attribution") &&
        details.textContent.includes("no app cooldown; needs your action") &&
        !details.textContent.includes("only by release") &&
        details.textContent.includes("hold-billing") &&
        details.textContent.includes("failure hook hook-hold-billing") &&
        !primary("s-exited").includes("hold-billing") &&
        !primary("s-exited").includes("startup_invocation"),
      "hold identity or attribution was primary copy, details claimed release is the only end, or expanded by default",
    );
    const usageDetails = notice("s-usage")!.querySelector("details")!;
    check(
      !usageDetails.open &&
        usageDetails.textContent?.includes("history observation audit-usage") &&
        usageDetails.textContent.includes("accepted_turn_history attribution") &&
        !usageDetails.textContent.includes("failure hook") &&
        !primary("s-usage").includes("audit-usage") && requests.length === 0,
      "history identity was presented as a hook, promoted to primary copy, or caused a request",
    );
    check(releaseButton("s-cooling").disabled && releaseButton("s-usage").disabled,
      "an open invocation offered a new release without exit confirmation");
    act(() => releaseButton("s-cooling").click());
    check(requests.length === 0, "a disabled release issued a command");

    for (const failure of [
      {
        kind: "overloaded" as const,
        cause: "the model was overloaded",
        remedy: "Check the provider's service status or choose another verified model when replacement is available.",
        expires_at: "2026-10-01T15:01:00Z",
      },
      {
        kind: "authentication_failed" as const,
        cause: "the provider could not authenticate the session",
        remedy: "Sign this computer in to the provider again.",
        expires_at: null,
      },
      {
        kind: "account_on_hold" as const,
        cause: "the provider account needs attention",
        remedy: "Resolve the account or verification issue with the provider.",
        expires_at: null,
      },
      {
        kind: "unknown" as const,
        cause: "the provider did not say why",
        remedy: "Open agent output to see the error and choose the next step.",
        expires_at: null,
      },
    ]) {
      const failed: Session = {
        ...cooling,
        id: "s-cause",
        provider_failure_holds: [hold("hold-cause", "s-cause", { ...failure, role_generation_id: cooling.role_generation_id })],
      };
      rerender(render([exited, cooling, usage, failed]));
      check(primary(failed.id).includes(failure.cause) &&
        primary(failed.id).includes(failure.remedy) &&
        primary(failed.id).includes("Invocation still open") &&
        primary(failed.id).includes("checkpoints are retained") &&
        releaseButton(failed.id).disabled,
        `${failure.kind} lost its projected correction or offered release on an open invocation`);
      act(() => releaseButton(failed.id).click());
      check(requests.length === 0, `${failure.kind} dispatched from a disabled recovery action`);
    }
    rerender(render([exited, cooling, usage]));
    act(() => {
      releaseButton("s-exited").click();
      releaseButton("s-exited").click();
    });
    await settle();
    check(
      requests.length === 1 &&
        requests[0].kind === "release_provider_failure_hold" &&
        typeof requests[0].operation_id === "string" &&
        requests[0].task_id === "AJ-1" && requests[0].attempt_id === "a1" &&
        requests[0].session_id === "s-exited" &&
        requests[0].hold_id === "hold-billing" &&
        requests[0].expected_task_version === 7,
      `Release provider hold posted ${JSON.stringify(requests)}`,
    );
    check(
      refreshes === 1 && primary("s-exited").includes("Hold released") &&
        primary("s-exited").includes("not restarted or sent anything") &&
        !releaseButton("s-exited"),
      `a release was not confirmed without restarting work: ${
        primary("s-exited")
      }`,
    );
    rerender(render([exited, { ...cooling, status: "interrupt_requested" }, usage]));
    check(releaseButton("s-cooling").disabled && requests.length === 1,
      "stopping was treated as confirmed stopped or refresh chained a release");
    const settledCooling: Session = { ...cooling, status: "exited", process_group_quiescent: true };
    rerender(render([exited, settledCooling, usage]));

    respond = () =>
      new Response(JSON.stringify({ error: "task version is stale", operation_id: requests.at(-1)?.operation_id }), {
        status: 409,
      });
    act(() => releaseButton("s-cooling").click());
    await settle();
    check(
      notice("s-cooling")!.querySelector('[role="alert"] strong')?.textContent
        ?.includes(
          "older version",
        ) && refreshes === 1 && !releaseButton("s-cooling") &&
        primary("s-cooling").includes("The service refused this release request") &&
        !localStorage.getItem("llmrelay.failure.release.hold-rate"),
      "a correlated stale release was not terminally refused or offered a retry",
    );

    mount(render([exited, settledCooling, usage]));
    let finish: (response: Response) => void = noop;
    respond = () =>
      new Promise<Response>((resolve) => {
        finish = resolve;
      });
    act(() => releaseButton("s-cooling").click());
    await settle();
    check(
      releaseButton("s-cooling").disabled &&
        releaseButton("s-cooling").textContent === "Releasing provider hold…",
      "a pending release could be submitted twice",
    );
    finish(
      new Response(JSON.stringify({ error: "task version is stale", operation_id: requests.at(-1)?.operation_id }), {
        status: 409,
      }),
    );
    await settle();

    mount(render([exited, settledCooling, usage]));
    respond = () => {
      throw new TypeError("Failed to fetch");
    };
    act(() => releaseButton("s-cooling").click());
    await settle();
    check(
      notice("s-cooling")!.querySelector('[role="alert"]')?.textContent
        ?.includes(
          "Refresh the dashboard and check the task or session before retrying",
        ),
      "an uncertain release did not ask for a refresh before retrying",
    );
    unmount();
    mount(render([exited, {
      ...settledCooling,
      provider_failure_holds: settledCooling.provider_failure_holds?.map((hold) => ({ ...hold, task_version: 8 })),
    }, usage]));
    check(requests.length === 4, "reconnect replayed a release automatically");
    respond = () =>
      new Response(JSON.stringify({
        result: {
          operation_id: requests.at(-1)?.operation_id,
          entity_kind: "provider_failure_hold",
          entity_id: "hold-rate",
          version: 7,
          state: "expired",
          detail: {},
        },
      }));
    act(() => releaseButton("s-cooling").click());
    await settle();
    const operations = requests.map((request) => request.operation_id);
    check(
      requests.length === 5 && operations[4] === operations[3] &&
        requests[4].expected_task_version === 7 &&
        operations[3] !== operations[2] && operations[2] !== operations[1] &&
        primary("s-cooling").includes(
          "cooldown had already ended, so nothing changed",
        ),
      `a refused release kept its operation, an uncertain one did not, or the outcome was misreported: ${
        JSON.stringify(requests.slice(1))
      }`,
    );

    rerender(render([{ ...exited, provider_failure_holds: [] }, cooling]));
    check(
      !notice("s-exited"),
      "a released hold stayed after the authoritative snapshot",
    );
    rerender(render([exited, { ...cooling, provider_failure_holds: [] }]));
    check(
      !!notice("s-exited") && !notice("s-cooling"),
      "the session list did not follow the authoritative hold state",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Unclassified sessions offer optional live help and factual exit guidance only for current unfinished invocations", async () => {
  localStorage.clear();
  const viewed: string[] = [];
  const opened: Session[] = [];
  const setups: string[] = [];
  let route: CmuxViewOutcome | undefined;
  const access = {
    routes: {}, discarding: {}, routeFor: () => route,
    view: async (id: string) => { viewed.push(id); route = await cmuxFixture(id); return route; },
    take: () => Promise.resolve(), release: () => Promise.resolve(), discard: () => Promise.resolve(), close: noop, refresh: noop,
  };
  const render = (session: Session, controls = true) => <SessionTree sessions={[session]} access={access}
    setupProjectId={() => "p1"} onOpenSetup={(id) => setups.push(id)}
    onOpenControls={controls ? (source) => opened.push(source) : undefined} />;
  const help = () => document.querySelector<HTMLDetailsElement>(".session-unclassified-help");
  try {
    mount(render(managerSession, false));
    check(help()?.querySelector("summary")?.textContent === "Having trouble?" && !help()?.open &&
      document.querySelector(".session-state")?.textContent === "Running" &&
      !document.querySelector(".session-turn-failure, .session-unclassified-exit") &&
      ![...document.querySelectorAll("button")].some((button) => button.textContent === "Open task controls"),
      "An ordinary live session was labelled failed or offered a dead task callback");
    act(() => help()!.querySelector("summary")!.click());
    click("View output");
    await settle();
    rerender(render(managerSession, false));
    check(viewed.join() === managerSession.id && !!document.querySelector(".session-output.recorded_output") &&
      help()?.textContent?.includes("Read recorded output"), "Optional help did not retain the existing output fallback");
    rerender(render(managerSession));
    check(help()?.textContent?.includes("Pause now") && !help()?.textContent?.includes("Pause after this step"),
      "Live trouble guidance did not recommend immediate interruption");
    click("Open task controls");
    check(opened[0] === managerSession, "Trouble guidance navigated to another session's task");
    rerender(render({ ...managerSession, status: "interrupt_requested" }));
    check(!!help() && help()?.textContent?.includes("View recorded output"), "Stopping lost optional inspect-output help");

    const current: Session = { ...managerSession, status: "exited", generation_status: "exited", has_newer_generation: false, exit_success: false };
    const busy: Session = { ...current, provider: "claude", exit_success: true, readiness: "busy",
      native_turn: { accepted_hook_event_id: "accepted", accepted_at: "2026-10-01T15:00:00Z", failure: null } };
    for (const unfinished of [current, { ...current, provider: "claude" as const, exit_success: 0 as const, has_newer_generation: 0 }, busy]) {
      rerender(render(unfinished));
      check(document.querySelector(".session-unclassified-exit")?.textContent?.includes("stopped without a recorded result") &&
        !help() && !document.querySelector(".session-turn-failure, .session-failure-stop, .session-provider-hold") &&
        !!findButton("View recorded output"), "A current unfinished exit was hidden, classified or given failed-stop authority");
    }
    const completedOrUnproven: Session[] = [
      { ...current, exit_success: true },
      { ...busy, reported_in_latest_invocation: 1 },
      { ...busy, latest_invocation_report: { id: "report", outcome: "candidate_ready", created_at: "2026-10-01T15:01:00Z", consumed_at: null } },
      { ...current, generation_status: "replaced" }, { ...current, generation_status: "revoked" },
      { ...current, has_newer_generation: true }, { ...current, generation_status: undefined }, { ...current, has_newer_generation: undefined },
      { ...busy, native_turn: { ...busy.native_turn!, accepted_at: null } },
    ];
    for (const source of completedOrUnproven) {
      rerender(render(source));
      check(!document.querySelector(".session-unclassified-exit"), "A completed, historical or unproven exit was labelled unfinished");
    }
    rerender(render({ ...managerSession, setup_operation_id: "setup-help" }));
    check(!help()?.textContent?.includes("Pause now") &&
      ![...help()!.querySelectorAll("button")].some((button) => button.textContent === "Open task controls"),
      "Setup help promised ordinary task controls");
    click("Open project setup controls");
    check(setups.join() === "p1", "Setup help did not reach its existing setup route");
    rerender(render({ ...managerSession, role: "single_agent" }));
    check(help()?.textContent?.includes("actions available for this Single agent run") && !help()?.textContent?.includes("Pause now"),
      "Single agent help promised unsupported ordinary controls");
    click("Open task controls");
    check(opened.at(-1)?.role === "single_agent", "Single agent help lost its supplied policy-controls route");
    rerender(render({ ...managerSession, role: "single_agent" }, false));
    check(!help()?.querySelector("button"), "Single agent help created a callback without an available route");
  } finally {
    unmount(); localStorage.clear();
  }
});

Deno.test("Unclassified trouble help opens the exact task controls and Pause now uses the existing command", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    if (String(input) !== "/api/command") return new Response("[]");
    const request = JSON.parse(String(init?.body));
    requests.push(request);
    return new Response(JSON.stringify({ result: { operation_id: request.operation_id, state: "requested" } }));
  }) as typeof fetch;
  try {
    mount(<TaskDetail task={task} state={{ ...liveBase, tasks: [task], active_sessions: [managerSession] }}
      onClose={noop} onChanged={noop} onOpenSetup={noop} />);
    click("Activity");
    act(() => document.querySelector<HTMLElement>(".session-unclassified-help summary")!.click());
    click("Open task controls");
    check(document.activeElement?.getAttribute("data-attention-target") === `workflow_controls:${task.id}` && requests.length === 0,
      "Trouble help did not focus the exact task's controls or sent work during navigation");
    click("Pause now");
    await settle();
    check(requests.length === 1 && requests[0].kind === "control" && requests[0].action === "pause_now" &&
      requests[0].task_id === task.id && requests[0].expected_version === task.version,
      "Immediate interruption used another task, another control or bypassed the existing command");
  } finally {
    unmount(); globalThis.fetch = nativeFetch; localStorage.clear();
  }
});

Deno.test("An uncertain provider release remains checkable after its hold disappears and reload never replays it", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  const hold: ProviderFailureHold = {
    id: "lost-release", task_id: managerSession.task_id, task_version: 7,
    attempt_id: managerSession.attempt_id, session_id: managerSession.id,
    role_generation_id: managerSession.role_generation_id, transcript_epoch: "lost-epoch",
    accepted_hook_event_id: null, source: "failure_hook", failure_hook_event_id: "lost-hook",
    kind: "billing_error", cause: "a billing problem", remedy: "Check the provider account.",
    attribution: "startup_invocation", created_at: "2026-10-01T15:00:00Z", expires_at: null,
  };
  let serviceSession: Session = {
    ...managerSession, status: "exited", process_group_quiescent: true, provider_failure_holds: [hold],
  };
  const key = `llmrelay.failure.release.${hold.id}`;
  let respond: () => Response | Promise<Response> = () => {
    serviceSession = { ...serviceSession, provider_failure_holds: [] };
    throw new TypeError("Reply lost after release was applied");
  };
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await respond();
  }) as typeof fetch;
  let refreshes = 0;
  const access = {
    routes: {}, discarding: {}, routeFor: () => undefined,
    view: () => Promise.resolve<CmuxViewOutcome>({ state: "pending", message: "", retry_available: false }),
    take: () => Promise.resolve(), release: () => Promise.resolve(), discard: () => Promise.resolve(),
    close: noop, refresh: () => { refreshes += 1; },
  };
  const render = (session: Session) => <SessionTree sessions={[session]} access={access}
    setupProjectId={() => undefined} onOpenSetup={noop} />;
  try {
    mount(render(serviceSession));
    click("Release provider hold");
    await settle();
    const captured = localStorage.getItem(key)!;
    check(requests.length === 1 && !!captured, "A lost applied reply discarded its exact request");
    click("Refresh provider recovery");
    rerender(render(serviceSession));
    check(!document.querySelector(".session-provider-hold") &&
      document.querySelectorAll(".session-provider-release-request").length === 1 && requests.length === 1,
      "Refresh replayed the release or restored an absent restriction");
    mount(render(serviceSession));
    check(requests.length === 1 && findButton("Check previous release request"), "Reload replayed or hid the saved release");
    let finish: (response: Response) => void = noop;
    respond = () => new Promise<Response>((resolve) => { finish = resolve; });
    act(() => {
      findButton("Check previous release request").click();
      findButton("Check previous release request").click();
    });
    await settle();
    rerender(render(serviceSession));
    check(requests.length === 2 && JSON.stringify(requests[1]) === captured &&
      findButton("Releasing provider hold…").disabled,
      "Explicit reconciliation changed the payload or duplicated the operation");
    finish(new Response(JSON.stringify({ result: {
      operation_id: requests[0].operation_id, state: "released", entity_id: hold.id,
    } })));
    await settle();
    check(!localStorage.getItem(key) && refreshes === 2 &&
      document.querySelector(".session-provider-release-request")?.textContent?.includes("Hold released. The agent was not restarted or sent anything") && requests.length === 2,
      "A definitive release receipt left uncertainty or chained another action");
    rerender(render(serviceSession));
    check(!document.querySelector(".session-provider-release-request"), "Confirmed release history remained after refresh");

    localStorage.setItem(key, captured);
    mount(render(serviceSession));
    respond = () => new Response(JSON.stringify({ error: "task version is stale", operation_id: "unrelated" }), { status: 409 });
    click("Check previous release request");
    await settle();
    check(localStorage.getItem(key) === captured && findButton("Check previous release request"),
      "An uncorrelated refusal cleared the uncertain request");
    respond = () => new Response(JSON.stringify({
      error: "operation ID was already used with different input", operation_id: requests[0].operation_id,
    }), { status: 409 });
    click("Check previous release request");
    await settle();
    check(!localStorage.getItem(key) &&
      document.querySelector(".session-provider-release-request")?.textContent?.includes("The service refused this release request. Refresh") &&
      ![...document.querySelectorAll("button")].some((button) => button.textContent === "Check previous release request") &&
      requests.slice(1).every((request) => JSON.stringify(request) === captured),
      "A correlated exact-request refusal retained a retry or changed the saved command");
  } finally {
    unmount(); globalThis.fetch = nativeFetch; localStorage.clear();
  }
});

Deno.test("Saved provider releases validate their complete context and deduplicate active holds without sweeping storage", async () => {
  localStorage.clear();
  const saved = { kind: "release_provider_failure_hold", operation_id: "saved-release", hold_id: "saved-hold",
    task_id: managerSession.task_id, attempt_id: managerSession.attempt_id, session_id: managerSession.id, expected_task_version: 7 };
  const entries: [string, unknown][] = [
    ["saved-hold", saved], ["wrong-key", saved],
    ["wrong-task", { ...saved, hold_id: "wrong-task", task_id: "another-task" }],
    ["wrong-attempt", { ...saved, hold_id: "wrong-attempt", attempt_id: "another-attempt" }],
    ["wrong-session", { ...saved, hold_id: "wrong-session", session_id: "another-session" }],
    ["wrong-kind", { ...saved, hold_id: "wrong-kind", kind: "stop_failed_session" }],
    ["empty-id", { ...saved, hold_id: "empty-id", operation_id: "" }],
    ["fraction", { ...saved, hold_id: "fraction", expected_task_version: 7.5 }],
    ["missing", { ...saved, hold_id: "missing", expected_task_version: undefined }],
  ];
  for (const [id, value] of entries) localStorage.setItem(`llmrelay.failure.release.${id}`, JSON.stringify(value));
  localStorage.setItem("llmrelay.failure.release.malformed", "{");
  const before = localStorage.length;
  const requests: unknown[] = [];
  let loseReply: () => void = noop;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>((_resolve, reject) => { loseReply = () => reject(new TypeError("reply lost")); });
  }) as typeof fetch;
  const access = {
    routes: {}, discarding: {}, routeFor: () => undefined,
    view: () => Promise.resolve<CmuxViewOutcome>({ state: "pending", message: "", retry_available: false }),
    take: () => Promise.resolve(), release: () => Promise.resolve(), discard: () => Promise.resolve(), close: noop, refresh: noop,
  };
  const held: ProviderFailureHold = {
    id: saved.hold_id, task_id: saved.task_id, task_version: 99, attempt_id: saved.attempt_id, session_id: saved.session_id,
    role_generation_id: "g1", transcript_epoch: "saved-epoch", accepted_hook_event_id: null,
    source: "failure_hook", failure_hook_event_id: "saved-hook", kind: "billing_error", cause: "a billing problem", remedy: "Check billing.",
    attribution: "startup_invocation", created_at: "2026-10-01T15:00:00Z", expires_at: null,
  };
  const render = (holds: ProviderFailureHold[]) => <SessionTree sessions={[{ ...managerSession, provider_failure_holds: holds }]}
    access={access} setupProjectId={() => undefined} onOpenSetup={noop} />;
  try {
    mount(render([]));
    check(document.querySelectorAll(".session-provider-release-request").length === 1 && requests.length === 0 && localStorage.length === before,
      "Malformed/context-mismatched storage became actionable, replayed or was swept");
    rerender(render([held]));
    check(!document.querySelector(".session-provider-release-request") &&
      [...document.querySelectorAll("button")].filter((button) => button.textContent === "Check previous release request").length === 1,
      "Active and saved hold rows exposed duplicate reconciliation controls");
    click("Check previous release request");
    await settle();
    rerender(render([]));
    check(findButton("Releasing provider hold…").disabled && !document.querySelector(".session-provider-hold"),
      "Hold disappearance replaced the pending operation with another actionable control");
    click("Releasing provider hold…");
    loseReply();
    await settle();
    check(requests.length === 1 && JSON.stringify(requests[0]) === JSON.stringify(saved) && localStorage.length === before,
      "Active reconciliation rewrote the stored version or changed unrelated storage");
  } finally {
    unmount(); globalThis.fetch = nativeFetch; localStorage.clear();
  }
});

Deno.test("H3/H15 attention opens the exact old exited session beyond 200 and refreshes a stale target", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const commands: unknown[] = [];
  const old: Session = {
    ...managerSession,
    id: "old-exited",
    role_generation_id: "old-generation",
    transcript_epoch: "old-epoch",
    status: "exited",
  };
  const newest: Session[] = Array.from({ length: 200 }, (_, index) => ({
    ...managerSession,
    id: `newest-${index}`,
    role_generation_id: `generation-${index}`,
    status: "exited",
  }));
  const observation: AttentionItem = {
    id: "attention_observation:old",
    category: "blocked",
    title: "Manager exited while still recorded as working",
    reason:
      "The session exited without a report explaining its readiness. Open agent output to check.",
    task_title: task.title,
    role: "manager",
    action: { kind: "open_agent_output", label: "Open agent output" },
    target: {
      kind: "session",
      project_id: "p1",
      task_id: "AJ-1",
      attempt_id: "a1",
      session_id: old.id,
      role_generation_id: old.role_generation_id,
    },
    held_tasks: [],
    details: "Two observations; exact invocation old-epoch.",
  };
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input) === "/api/command") {
        commands.push(JSON.parse(String(init?.body)));
      }
      return new Response("[]");
    }) as typeof fetch;
  try {
    for (const mode of ["current", "missing", "epoch"] as const) {
      const live = liveHarness();
      liveEnvironment.transport = live.environment.transport;
      liveEnvironment.scheduler = live.environment.scheduler;
      localStorage.clear();
      localStorage.setItem("agenticjira.page", "workspace");
      const state = snapshotAt(
        "service-a",
        mode === "current" ? "71" : mode === "missing" ? "72" : "73",
        {
          tasks: [task],
          active_sessions: mode === "missing" ? newest : [
            ...newest,
            mode === "epoch"
              ? {
                ...old,
                status: "running",
                transcript_epoch: "resumed-epoch",
              }
              : old,
          ],
          attention: [
            mode === "epoch"
              ? {
                ...observation,
                target: null,
                reason:
                  "The original agent invocation is no longer available. Refresh to check its current state.",
              }
              : observation,
            railItem("independent", "blocked", "Independent hold", null),
          ],
        },
      );
      mount(<App />);
      await settle();
      live.reads[0].resolve(state);
      await settle();
      const reads = live.reads.length;
      act(() =>
        document.querySelector<HTMLButtonElement>(
          '[data-attention-id="attention_observation:old"] button',
        )!.click()
      );
      await settle();
      if (mode === "missing") {
        check(
          !document.querySelector('[role="dialog"]'),
          "a stale observation opened a replacement session",
        );
        check(
          live.reads.length > reads &&
            document.body.textContent?.includes("changed before it could open"),
          "a stale exact session was not explained and refreshed",
        );
      } else if (mode === "epoch") {
        check(
          state.active_sessions[200].id === old.id &&
            state.active_sessions[200].role_generation_id ===
              old.role_generation_id &&
            state.active_sessions[200].transcript_epoch !==
              old.transcript_epoch,
          "the invocation replacement changed the session or generation instead of its epoch",
        );
        check(
          !document.querySelector('[role="dialog"]') &&
            live.reads.length > reads,
          "Refresh for a replaced invocation opened the resumed session or failed to refresh",
        );
        check(
          document.querySelector(
            '[data-attention-id="attention_observation:old"]',
          )?.textContent?.includes("Refresh"),
          "the replaced invocation did not retain its nonactionable observation",
        );
      } else {
        check(
          state.active_sessions.length === 201 &&
            state.active_sessions[200].id === old.id,
          "the old session fixture did not exercise the merged page",
        );
        check(
          document.activeElement?.getAttribute("data-attention-target") ===
              `session:${old.id}` &&
            !!document.activeElement?.closest('[role="dialog"]'),
          "the observation did not focus its exact exited session",
        );
        check(
          document.querySelector('[data-attention-id="independent"]'),
          "routing dropped an independent reason",
        );
      }
      check(
        document.querySelector('[data-attention-id="independent"]'),
        "refresh dropped an independent reason",
      );
      check(
        commands.length === 0,
        "opening classification attention submitted a command",
      );
      unmount();
    }
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("A provider hold's attention item opens its exited session, whose Release provider hold posts the exact binding", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const commands: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input) !== "/api/command") return new Response("[]");
      commands.push(JSON.parse(String(init?.body)));
      return new Response(JSON.stringify({
        result: {
          operation_id: commands.at(-1)?.operation_id,
          entity_kind: "provider_failure_hold",
          entity_id: "hold-billing",
          version: 8,
          state: "released",
          detail: {},
        },
      }));
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const itemId = "provider_failure_hold:hold-billing";
  const state = snapshotAt("service-a", "50", {
    tasks: [{ ...task, title: "Held task" }],
    active_sessions: [{
      ...managerSession,
      id: "s-exited",
      status: "exited",
      process_group_quiescent: true,
      provider_failure_holds: [{
        id: "hold-billing",
        task_id: "AJ-1",
        task_version: 7,
        attempt_id: "a1",
        session_id: "s-exited",
        role_generation_id: "g1",
        transcript_epoch: "epoch-1",
        accepted_hook_event_id: null,
        source: "failure_hook",
        failure_hook_event_id: "hook-billing",
        kind: "billing_error",
        cause: "the account's usage limit was reached",
        remedy: "Check the provider account's usage and billing.",
        attribution: "startup_invocation",
        created_at: "2026-10-01T15:00:00Z",
        expires_at: null,
      }],
    }],
    attention: [{
      id: itemId,
      category: "blocked",
      title: "Manager is on hold after a provider error",
      reason:
        "The provider reported a failure for Manager. This needs your action.",
      task_title: "Held task",
      role: "manager",
      action: { kind: "open_agent_output", label: "Open agent output" },
      target: {
        kind: "session",
        project_id: "p1",
        task_id: "AJ-1",
        attempt_id: "a1",
        session_id: "s-exited",
        role_generation_id: "g1",
      },
      held_tasks: [],
    }],
  });
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(state);
    await settle();
    act(() =>
      document.querySelector<HTMLButtonElement>(
        `[data-attention-id="${itemId}"] button`,
      )!.click()
    );
    await settle();
    const session = document.activeElement;
    check(
      session?.getAttribute("data-attention-target") === "session:s-exited" &&
        !!session.closest('[role="dialog"]'),
      `the hold's attention item focused ${
        session?.getAttribute("data-attention-target")
      }`,
    );
    const release = [
      ...session!.querySelectorAll<HTMLButtonElement>(
        ".session-provider-hold button",
      ),
    ]
      .find((button) => button.textContent === "Release provider hold");
    check(
      !!release,
      "the opened exited session offers no Release provider hold",
    );
    act(() => release!.click());
    await settle();
    const sent: Record<string, unknown> = commands[0] ?? {};
    const { operation_id, ...binding } = sent;
    const expected: Record<string, unknown> = {
      kind: "release_provider_failure_hold",
      task_id: "AJ-1",
      attempt_id: "a1",
      session_id: "s-exited",
      hold_id: "hold-billing",
      expected_task_version: 7,
    };
    check(
      commands.length === 1 && typeof operation_id === "string" &&
        Object.keys(binding).length === Object.keys(expected).length &&
        Object.entries(expected).every(([key, value]) =>
          binding[key] === value
        ),
      `the routed release posted ${JSON.stringify(commands)}`,
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Provider recovery model choices reach the exact role and manager controls without relaxing replacement restrictions", async () => {
  localStorage.clear();
  const commands: Record<string, unknown>[] = [];
  const openedSetup: string[] = [];
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (init?.body) commands.push(JSON.parse(String(init.body)));
    return new Response("[]");
  }) as typeof fetch;
  const held: ProviderFailureHold = {
    id: "hold-choice", task_id: task.id, task_version: task.version,
    attempt_id: "a1", session_id: managerSession.id, role_generation_id: "g1",
    transcript_epoch: "epoch-choice", accepted_hook_event_id: "accepted-choice",
    source: "codex_history", history_observation_id: "audit-choice",
    kind: "usage_limit_exceeded", attribution: "accepted_turn_history",
    cause: "the usage allowance or plan access does not permit this request",
    remedy: "Check the provider account's usage allowance and plan access.",
    created_at: "2026-10-01T15:00:00Z", expires_at: null,
  };
  try {
    for (const role of ROLES) {
      const source: Session = {
        ...managerSession, role, status: "exited", process_group_quiescent: true,
        generation_status: "exited", has_newer_generation: false,
        provider_failure_holds: [held],
      };
      const configured: Task = {
        ...task,
        role_settings: [{
          id: "effective-choice", role, revision: 1,
          config: { provider: source.provider, model: source.launch.model, effort: "high" },
          effective_generation_id: source.role_generation_id,
        }, {
          id: "requested-choice", role, revision: 2,
          config: { provider: "codex", model: "requested-model", effort: "high" },
        }],
      };
      mount(<TaskDetail task={configured}
        state={{ ...liveBase, tasks: [configured], active_sessions: [source] }}
        onClose={noop} onChanged={noop} onOpenSetup={(id) => openedSetup.push(id)} />);
      click("Activity");
      const notice = document.querySelector(".session-provider-hold")!;
      const choose = [...notice.querySelectorAll("button")]
        .find((button) => button.textContent?.startsWith("Choose model or provider"));
      if (role === "explorer") {
        check(!choose && notice.textContent?.includes("checkpoint model/provider switch is not available"),
          "Explorer promised a checkpoint switch");
        click("Open task controls");
        check(document.activeElement?.getAttribute("data-attention-target") === `workflow_controls:${task.id}`,
          "Explorer's recovery direction did not open the existing controls");
      } else {
        check(!!choose, `${role} has no model-choice navigation`);
        act(() => choose!.click());
        await settle();
        const target = `role_settings:${task.id}:${role}`;
        const row = document.querySelector<HTMLElement>(`[data-attention-target="${target}"]`)!;
        check(document.activeElement === row && row.textContent?.includes("checkpoints are retained"),
          `${role} model choice did not focus its exact settings`);
        check(![...row.querySelectorAll("button")].some((button) => button.textContent === "Request checkpoint switch"),
          `${role} bypassed verified preparation and checkpoint restrictions`);
        const edit = [...row.querySelectorAll("button")].find((button) => button.textContent === "Edit")!;
        act(() => edit.click());
        const exactModel = findField(`${roleLabel(role)} exact model`);
        check(row.contains(exactModel) && !exactModel.disabled && exactModel.value === "requested-model",
          `${role} model choice reached the wrong model editor`);
        if (role === "manager") {
          click("Open manager change controls");
          check(document.activeElement?.getAttribute("data-attention-target") === `manager_change:${task.id}` &&
            !!findButton("Change manager at safe boundary"),
            "Manager navigation did not reach its existing manager-change controls");
        } else {
          check(row.textContent?.includes("matching verified checkpoint"),
            `${role} did not explain the existing checkpoint requirement`);
        }
      }
      check(commands.length === 0, `${role} navigation sent a recovery command`);
    }
    const setup: Session = {
      ...managerSession, setup_operation_id: "setup-choice", provider_failure_holds: [held],
    };
    mount(<TaskDetail task={task}
      state={{ ...liveBase, active_sessions: [setup] }}
      onClose={noop} onChanged={noop} onOpenSetup={(id) => openedSetup.push(id)} />);
    click("Activity");
    const setupNotice = document.querySelector(".session-provider-hold")!;
    check(setupNotice.textContent?.includes("switch is not available for this setup invocation") &&
      ![...setupNotice.querySelectorAll("button")].some((button) => button.textContent?.startsWith("Choose model")),
      "Setup promised an unsupported role replacement");
    act(() => [...setupNotice.querySelectorAll("button")]
      .find((button) => button.textContent === "Open project setup")!.click());
    check(openedSetup.join() === task.project_id && commands.length === 0,
      "Setup recovery did not open its existing project setup screen without mutation");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Provider recovery waits for settled current eligibility before a separate continuation and preserves queued resume state", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  let receiptState = "requested";
  let resumedStatus = "unknown";
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    const request = JSON.parse(String(init?.body));
    requests.push(request);
    const result = request.kind === "restart_resume"
      ? { operation_id: request.operation_id, mode: "selected", state: receiptState,
        selected_ids: [managerSession.id], queued_ids: [managerSession.id], omitted_ids: [], omitted_count: 0,
        outcomes: [{ session_id: managerSession.id, state: "queued_capacity" }] }
      : request.kind === "role_resume" || request.kind === "runtime_probe_resume"
      ? { session_id: managerSession.id, task_id: task.id, attempt_id: "a1",
        role_generation_id: managerSession.role_generation_id, launch: managerSession.launch,
        process: { pid: 42, process_group_id: 42, native_start_marker: "start",
          observed_started_at: "2026-10-01T15:00:00Z" }, status: resumedStatus }
      : { operation_id: request.operation_id, entity_kind: "task", entity_id: task.id,
        version: task.version + 1, state: receiptState, detail: {} };
    return new Response(JSON.stringify({ result }));
  }) as typeof fetch;
  const policy: DecisionExplanation = {
    decision_schema: 1, reason_code: "workflow.task_attention_required", disposition: "held",
    subject: { task_id: task.id, attempt_id: "a1" }, observed_revision: { task_version: task.version },
    prerequisites: [], ownership: { owner: "human", state: "paused", binding: {} },
    control_policy: { allowed_controls: ["continue", "run_next", "pause_now", "cancel"] },
  };
  const pending: Session = {
    ...managerSession, status: "interrupt_requested",
    failure_stop_pause: { control_id: "failed-pause", state: "requested" },
  };
  const settled: Session = {
    ...pending, status: "exited", process_group_quiescent: true,
    generation_status: "exited", has_newer_generation: false,
    failure_stop_pause: { control_id: "failed-pause", state: "finished" },
    provider_failure_holds: [],
  };
  const exact: ContinuationAction = {
    kind: "exact_resume", enabled: true, owner: "human", operation: "role_resume",
    reason: "The current stopped session is eligible for exact resume.",
    binding: { task_id: task.id, attempt_id: "a1", session_id: settled.id },
  };
  const render = (session: Session, decision?: DecisionExplanation, actions: ContinuationAction[] = []) => (
    <WorkflowControls task={task} project={initialized} sessions={[session]} decision={decision}
      actions={actions} onChanged={() => { refreshes += 1; }} />
  );
  try {
    mount(render(pending, policy, [exact]));
    check(findButton("Continue").disabled && findButton("Run next").disabled &&
      findButton("Resume the stopped session").disabled &&
      !findButton("Pause now").disabled && !findButton("Cancel").disabled,
      "A pending stop enabled continuation or hid the normal Pause/Cancel controls");
    act(() => findButton("Continue").click());
    const held: Session = {
      ...settled,
      provider_failure_holds: [{
        id: "hold-settled", task_id: task.id, task_version: task.version,
        attempt_id: "a1", session_id: settled.id, role_generation_id: settled.role_generation_id,
        transcript_epoch: "epoch-settled", accepted_hook_event_id: "accepted-settled",
        source: "codex_history", history_observation_id: "audit-settled",
        kind: "usage_limit_exceeded", attribution: "accepted_turn_history",
        cause: "the usage allowance or plan access does not permit this request",
        remedy: "Check the provider account's usage allowance and plan access.",
        created_at: "2026-10-01T15:00:00Z", expires_at: null,
      }],
    };
    rerender(render(held, policy, [exact]));
    check(findButton("Continue").disabled && findButton("Run next").disabled &&
      findButton("Resume the stopped session").disabled && !findButton("Cancel").disabled && requests.length === 0,
      "A settled invocation bypassed its active provider hold or disabled Cancel");
    rerender(render(settled));
    check(findButton("Continue").disabled && findButton("Run next").disabled &&
      document.body.textContent?.includes("continuation eligibility is unavailable") && requests.length === 0,
      "A settled stop inferred continuation eligibility or refreshed into a mutation");
    rerender(render(settled, { ...policy, control_policy: { allowed_controls: ["pause_now", "cancel"] } }));
    check(findButton("Continue").disabled && findButton("Run next").disabled,
      "A backend-blocked continuation became available after release");
    rerender(render(settled, policy));
    check(!findButton("Continue").disabled && !findButton("Run next").disabled && requests.length === 0,
      "Current eligible continuation was unavailable or dispatched automatically");
    const continueButton = findButton("Continue");
    act(() => { continueButton.click(); continueButton.click(); });
    await settle();
    check(requests.length === 1 && requests[0].kind === "control" &&
      requests[0].action === "continue" && requests[0].task_id === task.id &&
      requests[0].expected_version === task.version && refreshes === 1 &&
      document.body.textContent?.includes("does not prove the agent resumed"),
      "Separate Continue duplicated, lost the current version, or treated its receipt as resumed");
    rerender(render(settled, policy, [{ ...exact, enabled: false, reason: "Current resume is blocked." }]));
    check(findButton("Resume the stopped session").disabled && requests.length === 1,
      "A disabled exact resume was offered or refresh retried Continue");
    const verificationResume: ContinuationAction = {
      ...exact, operation: "runtime_probe_resume",
      binding: { ...exact.binding, runtime_admission_id: "runtime-resume", role: settled.role },
    };
    for (const successful of [
      { action: exact, status: "running_resumed", button: "Resume the stopped session" },
      { action: verificationResume, status: "running_resumed_unverified", button: "Resume the verification" },
    ]) {
      resumedStatus = successful.status;
      rerender(render(settled, policy, [successful.action]));
      const before = requests.length;
      const resume = findButton(successful.button);
      act(() => { resume.click(); resume.click(); });
      await settle();
      const sent = requests[before];
      const text = document.body.textContent ?? "";
      check(requests.length === before + 1 && sent.kind === successful.action.operation &&
        typeof sent.operation_id === "string" && sent.operation_id !== requests[before - 1].operation_id &&
        (sent.kind === "role_resume"
          ? sent.session_id === settled.id && sent.prompt === ""
          : sent.admission_id === "runtime-resume" && sent.role === settled.role),
        `${successful.status} duplicated its resume or lost the exact operation binding`);
      check(text.includes("process resumed") || text.includes("confirmed the resumed process"),
        `${successful.status} was not reported as a resumed process`);
      check(text.includes("does not confirm acceptance of its new turn") &&
        (sent.kind === "runtime_probe_resume"
          ? text.includes("verification remains pending") && text.includes("does not confirm acceptance of its new turn or completed verification")
          : text.includes("completion of its work")) &&
        !text.includes("Running or resumed state is not yet confirmed"),
        `${successful.status} claimed turn acceptance/completed work, lost pending verification or remained unconfirmed`);
      rerender(render(settled, policy, [{ ...successful.action, enabled: false, reason: "Resume was recorded; await current activity." }]));
      check(requests.length === before + 1 && findButton(successful.button).disabled,
        `${successful.status} replayed its request on refresh or ignored current eligibility`);
    }
    resumedStatus = "unknown";
    rerender(render(settled, policy, [exact]));
    const beforeUnknown = requests.length;
    act(() => findButton("Resume the stopped session").click());
    await settle();
    const unknownText = document.body.textContent ?? "";
    check(requests.length === beforeUnknown + 1 &&
      unknownText.includes("Running or resumed state is not yet confirmed") &&
      !unknownText.includes("confirmed the resumed process") &&
      !unknownText.includes("verification process resumed"),
      "An unknown resume receipt claimed a resumed process");
    receiptState = "queued";
    const restartResume: ContinuationAction = { ...exact, operation: "restart_resume" };
    rerender(render(settled, policy, [restartResume]));
    const beforeQueued = requests.length;
    const resume = findButton("Resume after restart");
    act(() => { resume.click(); resume.click(); });
    await settle();
    const queuedText = document.body.textContent ?? "";
    check(requests.length === beforeQueued + 1 && requests[beforeQueued].kind === "restart_resume" &&
      JSON.stringify(requests[beforeQueued].session_ids) === JSON.stringify([settled.id]) &&
      requests[beforeQueued].operation_id !== requests[beforeQueued - 1].operation_id &&
      queuedText.includes("not been confirmed running") &&
      !queuedText.includes("confirmed the resumed process") && !queuedText.includes("verification process resumed"),
      "Exact resume lost its session, duplicated, or reported queued admission as running");
    unmount();
    mount(render(settled, policy, [{ ...restartResume, enabled: false, reason: "Resume is queued." }]));
    check(requests.length === beforeQueued + 1 && findButton("Resume after restart").disabled,
      "Reconnect retried a queued resume or ignored current disabled eligibility");
    rerender(render(settled, policy, [{ ...restartResume, enabled: false, reason: "Resume is blocked by its current admission." }]));
    check(findButton("Resume after restart").disabled && requests.length === beforeQueued + 1 &&
      document.body.textContent?.includes("Resume is blocked by its current admission"),
      "A blocked resume lost its reason or issued another operation");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Awaiting your review leads the board and list in reading order", () => {
  const drafts: Task[] = [1, 2, 3].map((index) => ({
    ...task,
    id: `AJ-d${index}`,
    title: `Draft ${index}`,
    lifecycle: "backlog",
    active_attempt: undefined,
  }));
  const review: Task = {
    ...task,
    id: "AJ-r",
    title: "Ready to accept",
    lifecycle: "awaiting_review",
    attention: "needs_human_review",
  };
  const board = (tasks: Task[]) => (
    <TaskBoard
      tasks={tasks}
      projects={[initialized]}
      onOpen={noop}
      onEdit={noop}
      onChanged={noop}
    />
  );
  localStorage.clear();
  try {
    mount(board(drafts));
    const firstLane = document.querySelector(".lane");
    check(
      firstLane?.getAttribute("aria-label") === "Awaiting your review" &&
        firstLane.textContent?.includes("No tasks"),
      "the empty review lane did not lead the board",
    );
    check(
      document.querySelector(".lane-backlog .count")?.textContent === "3" &&
        document.querySelector(".lane-backlog .status-badge.tone-draft")
            ?.textContent === "Draft",
      "Drafts lost their count or text label",
    );
    rerender(board([...drafts, review]));
    check(
      document.querySelector(".lane .card-body")?.textContent?.includes(
        "Ready to accept",
      ),
      "Drafts came before your review in reading order",
    );
    click("List");
    check(
      document.querySelector(".task-list > article button")?.textContent
        ?.includes("Ready to accept"),
      "the list buried your review under drafts",
    );
  } finally {
    unmount();
    localStorage.clear();
  }
});

Deno.test("Appearance follows System or an explicit choice and survives unavailable storage", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const priorMatchMedia = window.matchMedia;
  const realStorage = localStorage;
  globalThis.fetch = (async () => new Response("[]")) as typeof fetch;
  const os = { dark: true, listeners: new Set<() => void>() };
  window.matchMedia = ((media: string) => ({
    media,
    get matches() {
      return os.dark;
    },
    addEventListener: (_type: string, listener: () => void) =>
      os.listeners.add(listener),
    removeEventListener: (_type: string, listener: () => void) =>
      os.listeners.delete(listener),
  })) as unknown as typeof window.matchMedia;
  const theme = () => document.documentElement.dataset.theme;
  const osChanges = (dark: boolean) => {
    os.dark = dark;
    act(() => os.listeners.forEach((listener) => listener()));
  };
  localStorage.clear();
  try {
    localStorage.setItem("llmrelay.appearance", "sepia");
    check(
      storedAppearance() === "system",
      "an unknown stored appearance was trusted",
    );
    await mountLiveApp(
      "board",
      snapshotAt("service-a", "1", {
        attention: Array.from(
          { length: 21 },
          (_, index) =>
            railItem(`item-${index}`, "blocked", `Item ${index}`, null),
        ),
      }),
    );
    const workspace = [...document.querySelectorAll(".sidebar nav button")]
      .find((button) => button.textContent?.includes("Workspace"));
    check(
      workspace?.querySelector('.nav-badge [aria-hidden="true"]')
            ?.textContent === "21" &&
        workspace.textContent?.includes(", 21 waiting for you"),
      `the Workspace badge lost its exact count or accessible name: ${workspace?.textContent}`,
    );
    const select = findSelect("Appearance");
    check(
      select.value === "system",
      "an invalid preference did not fall back to System",
    );
    change(select, "light");
    check(
      theme() === "light" &&
        localStorage.getItem("llmrelay.appearance") === "light",
      "Light did not apply synchronously or persist",
    );
    osChanges(true);
    check(theme() === "light", "an explicit Light choice followed the OS");
    change(select, "system");
    check(theme() === "dark", "System did not use the OS preference");
    osChanges(false);
    check(theme() === "light", "System did not follow an OS change");
    unmount();

    // A reload applies the stored explicit choice before rendering, against the OS.
    localStorage.setItem("llmrelay.appearance", "dark");
    applyAppearance(storedAppearance());
    check(
      theme() === "dark",
      "a stored Dark choice was not applied before render",
    );
    await mountLiveApp("board", snapshotAt("service-a", "2"));
    check(
      findSelect("Appearance").value === "dark",
      "the stored choice was not selected after reload",
    );
    unmount();

    const refuse = (key: string) => {
      if (key === "llmrelay.appearance") {
        throw new DOMException("denied", "SecurityError");
      }
    };
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value: {
        getItem: (key: string) => (refuse(key), realStorage.getItem(key)),
        setItem: (
          key: string,
          value: string,
        ) => (refuse(key), realStorage.setItem(key, value)),
        removeItem: (key: string) => realStorage.removeItem(key),
        clear: () => realStorage.clear(),
        key: (index: number) => realStorage.key(index),
        get length() {
          return realStorage.length;
        },
      },
    });
    check(
      storedAppearance() === "system",
      "unavailable storage did not fall back to System",
    );
    await mountLiveApp("board", snapshotAt("service-a", "3"));
    change(findSelect("Appearance"), "dark");
    check(
      theme() === "dark",
      "unavailable storage blocked the selected appearance",
    );
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value: realStorage,
    });
    window.matchMedia = priorMatchMedia;
    document.documentElement.removeAttribute("data-theme");
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("H8 a render failure offers Reload page without showing the error", () => {
  const priorReload = window.location.reload;
  const priorConsoleError = console.error;
  const privateText = "private-fixture-text-4471 from a task description";
  const failure = new TypeError(privateText);
  const BrokenTaskView = (): ReactNode => {
    throw failure;
  };
  const ThrowsText = (): ReactNode => {
    throw privateText;
  };
  const requests: string[] = [];
  const logged: unknown[][] = [];
  let reloads = 0;
  globalThis.fetch = (async (input: string | URL | Request) => {
    requests.push(String(input));
    return new Response("{}");
  }) as typeof fetch;
  window.location.reload = () => {
    reloads += 1;
  };
  console.error = (...args: unknown[]) => {
    logged.push(args);
  };
  document.documentElement.dataset.theme = "dark";
  try {
    mount(
      <AppErrorBoundary>
        <BrokenTaskView />
      </AppErrorBoundary>,
    );
    const page = document.body.textContent ?? "";
    const heading = document.querySelector("main h1");
    check(
      heading?.textContent === "The dashboard stopped working" &&
        heading.getAttribute("tabindex") === "-1" &&
        document.activeElement === heading &&
        page.includes("check whether it completed before trying it again"),
      `the failure page did not explain itself or take focus: ${page}`,
    );
    const details = document.querySelector<HTMLDetailsElement>("main details");
    check(
      !details?.open &&
        details?.textContent?.includes(
          "Dashboard render error · TypeError · ",
        ) &&
        !page.includes(privateText) && !page.includes("BrokenTaskView"),
      `technical details were open or showed the error message or stack: ${page}`,
    );
    check(
      logged.some((args) => args.includes(failure)) &&
        document.documentElement.dataset.theme === "dark",
      "the full error did not reach the console or the failure page changed the theme",
    );
    click("Reload page");
    check(
      reloads === 1 && requests.length === 0,
      `Reload page did not reload exactly once without requests: ${reloads} ${requests}`,
    );

    mount(
      <AppErrorBoundary>
        <ThrowsText />
      </AppErrorBoundary>,
    );
    check(
      document.querySelector("main details")?.textContent?.includes(
        "Dashboard render error · Non-Error value · ",
      ) && !document.body.textContent?.includes(privateText),
      "a thrown text value was shown instead of a fixed label",
    );

    mount(
      <AppErrorBoundary>
        <p>Dashboard ready</p>
      </AppErrorBoundary>,
    );
    check(
      document.body.textContent === "Dashboard ready",
      "the boundary replaced a dashboard that rendered normally",
    );
  } finally {
    unmount();
    window.location.reload = priorReload;
    console.error = priorConsoleError;
    document.documentElement.removeAttribute("data-theme");
    globalThis.fetch = nativeFetch;
  }
});

const failedStepRecord = (
  id: string,
  detail: Record<string, unknown> = {},
  overrides: Record<string, unknown> = {},
): Record<string, unknown> => ({
  id,
  session_id: null,
  attempt_id: "a1",
  state: "attention_required",
  actionable: 1,
  updated_at: "2026-10-01T00:00:00Z",
  detail: {
    kind: "coordinator_failure",
    task_id: "AJ-1",
    operation: "attempt_classification",
    causal_identity: { attempt_id: "a1" },
    effect_certainty: "none",
    cause: "fixture classification failure",
    failure_key: `failure-${id}`,
    ...detail,
  },
  ...overrides,
});

Deno.test("H1 Controls and attention reach the exact failed step, and a stale retry stays visible without resending", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const requests: Record<string, unknown>[] = [];
  let reply = () =>
    new Response(JSON.stringify({ error: "task version is stale" }), {
      status: 409,
    });
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.method !== "POST") return new Response("[]");
      requests.push(JSON.parse(String(init.body)));
      return reply();
    }) as typeof fetch;
  const heldTask: Task = {
    ...task,
    attention: "needs_recovery",
    active_attempt: {
      id: "a1",
      phase: "implementation",
      status: "needs_recovery",
      base_revision: "abc",
    },
  };
  const step = failedStepRecord("r-step");
  const recoveryTarget = (recovery_id: string): AttentionTarget => ({
    kind: "recovery_record",
    project_id: "p1",
    task_id: "AJ-1",
    attempt_id: "a1",
    recovery_id,
  });
  const held = snapshotAt("service-a", "60", {
    tasks: [heldTask],
    recovery: [
      {
        id: "r-session",
        session_id: "s-other",
        attempt_id: "a1",
        state: "attention_required",
        detail: {},
      },
      step,
    ],
    continuation_actions: [{
      kind: "recover_failed_step",
      enabled: true,
      reason:
        "An automatic step failed. Review it before automatic work continues.",
      owner: "human",
      waiting_for: null,
      since: "2026-10-01T00:00:00Z",
      deadline_at: null,
      operation: "resolve_recovery",
      binding: {
        recovery_id: "r-step",
        attempt_id: "a1",
        session_id: null,
        workspace_id: null,
        detail: step.detail,
        decisions: ["retry_failed_step", "cancel"],
        retry_enabled: true,
        retry_blocked_by: [],
      },
      accounting_note:
        "Retry step only lets LLMRelay evaluate the task again from its current state; it never repeats a step whose outcome is unknown.",
    }],
    attention: [
      railItem(
        "recovery_record:r-step",
        "recovery",
        "An automatic step failed",
        recoveryTarget("r-step"),
      ),
      railItem(
        "recovery_record:r-session",
        "recovery",
        "Manual action needed",
        recoveryTarget("r-session"),
      ),
    ],
  });
  const dialog = () => document.querySelector(".task-dialog");
  const stepPanel = () =>
    dialog()?.querySelector<HTMLElement>(
      '[data-attention-target="recovery_record:r-step"]',
    );
  const controlButton = (label: string) =>
    [
      ...(dialog()?.querySelectorAll<HTMLButtonElement>(".controls button") ??
        []),
    ]
      .find((button) => button.textContent === label);
  const openItem = (id: string) =>
    act(() =>
      document.querySelector<HTMLButtonElement>(
        `[data-attention-id="${id}"] button`,
      )!.click()
    );
  localStorage.clear();
  try {
    const live = await mountLiveApp("workspace", held);
    openItem("recovery_record:r-session");
    await settle();
    click("Review the failed step");
    await settle();
    check(
      document.activeElement === stepPanel() &&
        !dialog()?.querySelector(
          '[data-attention-target="recovery_record:r-session"]',
        ) &&
        !dialog()?.textContent?.includes("changed before it could open") &&
        requests.length === 0,
      "Controls did not switch the attention-opened record to the exact failed step",
    );

    click("Tasks");
    act(() =>
      [...document.querySelectorAll<HTMLButtonElement>(".card-body")]
        .find((card) =>
          card.querySelector("strong")?.textContent === heldTask.title
        )!.click()
    );
    await settle();
    check(
      !!stepPanel() &&
        !!dialog()?.querySelector(
          '[data-attention-target="recovery_record:r-session"]',
        ) &&
        controlButton("Pause now")?.disabled === false &&
        controlButton("Cancel")?.disabled === false,
      "a direct open hid an independent hold, or the failed step blocked Pause or Cancel",
    );

    click("Workspace");
    openItem("recovery_record:r-step");
    await settle();
    const primary =
      stepPanel()?.textContent?.replace(/Technical details[\s\S]*/, "") ?? "";
    const details = stepPanel()?.querySelector("details");
    check(
      document.activeElement === stepPanel() &&
        primary.startsWith("An automatic step failed") &&
        primary.includes("does not start agent actions") &&
        primary.includes("choose Retry failed step") &&
        !primary.includes("attempt_classification") && !details?.open &&
        details?.textContent?.includes(
          "attempt_classification · effect none",
        ) &&
        details.textContent.includes("fixture classification failure") &&
        !dialog()?.textContent?.includes("Check recovery and continue"),
      `attention did not open only the plainly explained failed step: ${primary}`,
    );
    field("Recovery evidence", "Activity shows classification never finished");
    click("Retry failed step");
    await settle();
    await settle();
    const stale = requests[0];
    check(
      requests.length === 1 && stale.kind === "resolve_recovery" &&
        stale.task_id === "AJ-1" &&
        stale.attempt_id === "a1" && stale.recovery_id === "r-step" &&
        "session_id" in stale &&
        stale.session_id === null && stale.expected_version === 7 &&
        stale.decision === "retry_failed_step" &&
        stale.evidence === "Activity shows classification never finished" &&
        typeof stale.operation_id === "string",
      `the retry was resent or did not bind the exact displayed hold: ${
        JSON.stringify(requests)
      }`,
    );
    const alert = stepPanel()?.querySelector('[role="alert"]');
    check(
      alert?.querySelector("strong")?.textContent ===
          "This page is showing an older version of the item." &&
        alert.querySelector("p")?.textContent?.startsWith(
          "Refresh the dashboard",
        ) &&
        alert.querySelector("details pre")?.textContent ===
          "task version is stale" &&
        stepPanel()?.querySelector("textarea")?.value ===
          "Activity shows classification never finished" &&
        !!document.querySelector(
          '[data-attention-id="recovery_record:r-session"]',
        ),
      "a stale refusal was hidden, lost the evidence, or dropped the unrelated hold",
    );

    reply = () =>
      new Response(JSON.stringify({
        result: {
          entity_kind: "attempt",
          entity_id: "a1",
          version: 9,
          state: "failed_step_released",
        },
      }));
    live.waits[0].resolve(
      changedTo({
        ...held,
        revision: "61",
        tasks: [{ ...heldTask, version: 8 }],
      }),
    );
    await settle();
    click("Retry failed step");
    await settle();
    check(
      requests.length === 2 && requests[1].expected_version === 8 &&
        requests[1].operation_id !== stale.operation_id &&
        requests.every((request) => request.recovery_id === "r-step"),
      `the refreshed retry reused the stale version or operation: ${
        JSON.stringify(requests)
      }`,
    );

    // The post-retry read releases the step; Review is clicked before that renders.
    openItem("recovery_record:r-session");
    await settle();
    const review = controlButton("Review the failed step")!;
    const released: AppState = {
      ...held,
      revision: "62",
      tasks: [{ ...heldTask, version: 9 }],
      recovery: held.recovery.map((record) =>
        record.id === "r-step" ? { ...record, state: "resolved_retry" } : record
      ),
      continuation_actions: [],
      attention: held.attention.filter((item) =>
        item.id !== "recovery_record:r-step"
      ),
    };
    const reads = live.reads.length;
    await act(async () => {
      live.reads.at(-1)!.resolve(released);
      await new Promise((resolve) => setTimeout(resolve, 0));
      review.click();
    });
    await settle();
    check(
      document.activeElement?.getAttribute("data-attention-target") ===
          "recovery_record:r-session" &&
        !stepPanel() && requests.length === 2 &&
        live.reads.length === reads + 1 &&
        dialog()?.textContent?.includes(
          "That failed step changed before it could open",
        ),
      "a stale failed-step route substituted a record, sent a request, or was not refreshed and explained",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("H1 failed-step retry waits for unknown outcomes and an exact selection never falls back", async () => {
  const requests: unknown[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(init?.body);
      return new Response(JSON.stringify({ result: {} }));
    }) as typeof fetch;
  const sessionHold = {
    id: "r-session",
    session_id: "s-other",
    attempt_id: "a1",
    state: "attention_required",
    detail: {},
  };
  const unsettled = failedStepRecord(
    "r-step",
    { operation: "guidance_delivery", effect_certainty: "possible" },
    { retry_blocked_by: ["effect e-1 guidance_delivery delivery_unknown"] },
  );
  const panel = (step?: Record<string, unknown>) => (
    <RecoveryPanel
      task={task}
      records={step ? [sessionHold, step] : [sessionHold]}
      selectedRecordId="r-step"
      onChanged={noop}
    />
  );
  const retry = () =>
    [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Retry failed step");
  const text = () => document.body.textContent ?? "";
  try {
    mount(panel(unsettled));
    field("Recovery evidence", "The guidance was never acknowledged");
    act(() => retry()?.click());
    await settle();
    check(
      retry()?.disabled === true && requests.length === 0 &&
        text().includes(
          "becomes available after LLMRelay records the outcome",
        ) &&
        document.querySelector("details")?.textContent?.includes(
          "effect e-1 guidance_delivery delivery_unknown",
        ) &&
        !text().includes("Check recovery and continue") &&
        !text().includes("Verify and cancel"),
      `an unsettled failed step offered a retry or a process check: ${text()}`,
    );
    rerender(panel({ ...unsettled, retry_blocked_by: [] }));
    check(
      retry()?.disabled === false,
      "a failed step with settled outcomes stayed blocked",
    );
    for (
      const mismatch of [{ session_id: "s-other" }, { attempt_id: "a-old" }]
    ) {
      rerender(panel({ ...unsettled, retry_blocked_by: [], ...mismatch }));
      check(
        !retry() && !text().includes("Check recovery and continue") &&
          text().includes("do not match the task shown here"),
        `a failed step bound to ${
          JSON.stringify(mismatch)
        } still offered an action`,
      );
    }
    rerender(panel());
    check(
      text().includes("was resolved or changed") &&
        !document.querySelector("button, textarea, [data-attention-target]") &&
        requests.length === 0,
      "a vanished failed step fell back to the remaining session hold",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

function guidanceApprovalReceipt(request: Record<string, unknown>) {
  return setupReceipt(
    request, "attempt", request.attempt_id, "guidance_reauthorized",
    Number(request.expected_version) + 1,
    {
      attempt_id: request.attempt_id,
      task_version: request.expected_version,
      plan_hash: request.plan_hash,
      config_revision_id: request.config_revision_id,
      previous_policy_hash: request.policy_hash,
      policy_hash: "c".repeat(64),
      approved_at: "2026-01-01T00:00:00Z",
      files: request.files,
    },
  );
}

Deno.test("Planned documentation recovery previews content and approves only its exact current binding", async () => {
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  const preview = {
    task_id: task.id,
    attempt_id: "a1",
    expected_version: task.version,
    plan_hash: "approved-plan",
    config_revision_id: "config",
    policy_hash: "policy",
    files: [{
      path: "README.md",
      previous_sha256: "a".repeat(64),
      sha256: "b".repeat(64),
      content: "# Approved documentation\n<script>must remain text</script>",
    }],
  };
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).endsWith("/guidance-reauthorization")) {
        return new Response(JSON.stringify(preview));
      }
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      return guidanceApprovalReceipt(request);
    }) as typeof fetch;
  try {
    mount(
      <GuidanceRecovery
        task={task}
        onChanged={() => {
          refreshes += 1;
        }}
      />,
    );
    click("Review planned documentation update");
    await settle();
    check(
      requests.length === 0 &&
        document.querySelector("pre")?.textContent ===
          preview.files[0].content &&
        !document.querySelector("script"),
      "preview changed state or executed documentation markup",
    );
    click("Approve planned documentation update");
    await settle();
    check(
      requests.length === 1 &&
        requests[0].kind === "reauthorize_attempt_guidance" &&
        requests[0].attempt_id === "a1" &&
        requests[0].expected_version === task.version &&
        requests[0].plan_hash === "approved-plan" &&
        requests[0].policy_hash === "policy" &&
        JSON.stringify(requests[0].files) ===
          JSON.stringify([{
            path: "README.md",
            previous_sha256: "a".repeat(64),
            sha256: "b".repeat(64),
          }]) &&
        refreshes === 1,
      "approval lost the reviewed binding or sent file contents as authority",
    );
    mount(
      <GuidanceRecovery
        task={{ ...task, version: task.version + 1 }}
        onChanged={noop}
      />,
    );
    click("Review planned documentation update");
    await settle();
    check(
      Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find((
        button,
      ) => button.textContent === "Approve planned documentation update")
        ?.disabled === true,
      "a stale task preview still allowed approval",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Guidance Recovery checks the saved approval after remount and a stale attempt", async () => {
  const originalTask = { ...task, id: "guidance-recovery-replay" };
  const key = `llmrelay.guidance.approval.${originalTask.project_id}:${originalTask.id}`;
  const nextTask = {
    ...originalTask,
    progress: null,
    version: originalTask.version + 1,
    active_attempt: { ...originalTask.active_attempt!, id: "a2", plan_hash: "new-plan" },
  };
  const bodies: string[] = [];
  let previews = 0;
  let refreshes = 0;
  const pendingResponse: { finish?: (response: Response) => void } = {};
  const render = (selected: Task) => <GuidanceRecovery
    task={selected}
    onChanged={() => { refreshes++; }}
  />;
  const details = (selected: Task) => <TaskDetail task={selected}
    state={{ ...liveBase, tasks: [selected], recovery: [] }}
    onClose={noop} onChanged={() => { refreshes++; }} />;
  globalThis.fetch = (async (input, init) => {
    if (String(input).endsWith("/guidance-reauthorization")) {
      previews++;
      const selected = previews === 1 ? originalTask : nextTask;
      return new Response(JSON.stringify({
        task_id: selected.id,
        attempt_id: selected.active_attempt!.id,
        expected_version: selected.version,
        plan_hash: selected.active_attempt!.plan_hash ?? "original-plan",
        config_revision_id: "project-config",
        policy_hash: "d".repeat(64),
        files: [{
          path: "README.md",
          previous_sha256: "a".repeat(64),
          sha256: "b".repeat(64),
          content: "Reviewed documentation content",
        }],
      }));
    }
    if (String(input) !== "/api/command") return new Response("[]");
    const body = String(init?.body);
    bodies.push(body);
    const request = JSON.parse(body);
    switch (bodies.length) {
      case 1: return new Response(null, { status: 204 });
      case 2: return new Response(JSON.stringify({ error: "attempt no longer current" }), { status: 409 });
      case 3: return guidanceApprovalReceipt({ ...request, attempt_id: "unrelated-attempt" });
      case 4: return guidanceApprovalReceipt(request);
      case 6: return await new Promise<Response>((resolve) => { pendingResponse.finish = resolve; });
      default: return new Response(JSON.stringify({ error: "new preview stale", operation_id: request.operation_id, outcome_unknown: false }), { status: 409 });
    }
  }) as typeof fetch;
  const checkApproval = () => {
    act(() => findField("I checked the task activity").click());
    click("Check saved instruction approval");
  };
  try {
    mount(render(originalTask));
    click("Review planned documentation update");
    await settle();
    click("Approve planned documentation update");
    await settle();
    const original = bodies[0];
    check(!!original && localStorage.getItem(key) === original &&
      !original.includes("Reviewed documentation content"),
    "an unreadable success failed to preserve the exact approval hashes and operation ID");

    mount(details({
      ...originalTask,
      progress: {
        reason_code: "workflow.attempt_readiness_stale",
        waiting_reason: "Instructions changed",
        responsible: "you",
        responsible_role: null,
        next_operation: null,
        next_target: null,
        waiting_since: null,
        last_meaningful_at: null,
        last_meaningful_event: null,
        last_agent_activity_at: null,
        activity: "no_live_agent",
      },
    }));
    rerender(details(nextTask));
    check(findButton("Check saved instruction approval").disabled,
      "refresh hid the original approval or skipped its required activity check");
    mount(details(nextTask));
    await settle();
    check(bodies.length === 1 && previews === 1 &&
      findButton("Check saved instruction approval").disabled &&
      !document.body.textContent?.includes("Approve planned documentation update") &&
      !document.body.textContent?.includes("Reviewed documentation content"),
    "remount automatically sent a mutation, enabled a new approval, or exposed saved payload");
    for (const expectedCount of [2, 3]) {
      checkApproval();
      await settle();
      check(bodies.length === expectedCount && bodies.at(-1) === original &&
        localStorage.getItem(key) === original,
      "a refusal or mismatched receipt replaced the original approval");
    }
    checkApproval();
    await settle();
    check(bodies.length === 4 && bodies[3] === original && refreshes === 4 &&
      localStorage.getItem(key) === null,
    "the matching receipt did not settle the saved approval for the old attempt");
    check(!document.querySelector(".guidance-recovery"),
      "fresh instruction review was offered after the conflict and saved request cleared");

    mount(render(nextTask));
    click("Review planned documentation update");
    await settle();
    click("Approve planned documentation update");
    await settle();
    const next = JSON.parse(bodies[4]);
    check(bodies.length === 5 && next.attempt_id === "a2" &&
      next.operation_id !== JSON.parse(original).operation_id &&
      localStorage.getItem(key) === null &&
      document.body.textContent?.includes("new preview stale"),
    "fresh approval after reconciliation did not use current authority or clear its definite refusal");
    click("Approve planned documentation update"); await settle();
    check(pendingResponse.finish && localStorage.getItem(key) === bodies[5], "the approval was not saved before remount");
    mount(render(nextTask));
    check(findButton("Check saved instruction approval").disabled, "remount enabled replay of an approval still in flight");
    await act(async () => pendingResponse.finish?.(guidanceApprovalReceipt(JSON.parse(bodies[5]))));
    await settle();
    check(bodies.length === 6 && refreshes === 5 && localStorage.getItem(key) === null &&
      !document.body.textContent?.includes("Check saved instruction approval") &&
      !findButton("Review planned documentation update").disabled,
    "original settlement did not unlock the mounted approval or invoked a stale refresh callback");

    localStorage.setItem(key, bodies[5]);
    mount(<>
      {render(nextTask)}
      <SettleJournalBeforeSubscription storage={localStorage} storageKey={key}
        saved={bodies[5]} pendingControl="Check saved instruction approval" />
    </>);
    check(bodies.length === 6 && refreshes === 5 && localStorage.getItem(key) === null &&
      !document.body.textContent?.includes("Check saved instruction approval") &&
      !findButton("Review planned documentation update").disabled,
      "the remounted approval missed settlement between its initial read and subscription");
  } finally {
    pendingResponse.finish?.(new Response("{}", { status: 409 }));
    unmount();
    localStorage.removeItem(key);
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("exhausted review limit keeps Cancel and removes empty resume advice", () => {
  mount(
    <WorkflowControls
      task={task}
      onChanged={() => {}}
      decision={{
        decision_schema: 1,
        reason_code: "workflow.review_budget_exhausted",
        disposition: "held",
        subject: { task_id: task.id },
        observed_revision: { task_version: task.version },
        primary_blocker: {
          code: "review_limit",
          state: "pending",
          owner: "human",
          evidence: null,
          message:
            "This attempt has used 5 of 5 allowed code reviews. The latest candidate is saved.",
        },
        prerequisites: [],
        ownership: { owner: "human", state: "held", binding: {} },
        next_action: null,
        control_policy: { allowed_controls: ["cancel"] },
      }}
    />,
  );
  try {
    const buttons = [...document.querySelectorAll<HTMLButtonElement>("button")];
    for (const label of ["Continue", "Run next", "Retry"]) {
      const button = buttons.find((button) =>
        button.textContent?.trim() === label
      );
      if (!button?.disabled) {
        throw new Error(`${label} can still loop an exhausted attempt`);
      }
    }
    const cancel = buttons.find((button) =>
      button.textContent?.trim() === "Cancel"
    );
    if (!cancel || cancel.disabled) {
      throw new Error("Cancel is unavailable at the review limit");
    }
    const text = document.body.textContent || "";
    if (
      !text.includes("5 of 5") || !text.includes("saved candidate") ||
      text.includes("Continue resumes automatic work")
    ) throw new Error("The cap still promises progress");
  } finally {
    unmount();
  }
});

Deno.test("allowing one review uses the bounded command without starting a session", async () => {
  const requests: Record<string, unknown>[] = [];
  const previousFetch = globalThis.fetch;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({ result: { state: "review_budget_extended" } }),
      );
    }) as typeof fetch;
  try {
    mount(
      <WorkflowControls
        task={task}
        onChanged={() => {}}
        actions={[{
          kind: "authorization_required",
          enabled: true,
          reason:
            "The review used the last authorized round without a verdict.",
          owner: "human",
          operation: "extend_review_budget",
          binding: { task_id: task.id, attempt_id: "a", review_kind: "code" },
          accounting_note:
            "Allows one additional paid review. This button does not launch it.",
        }]}
      />,
    );
    click("Allow one more code review");
    await settle();
    if (
      requests.length !== 1 || requests[0].kind !== "extend_review_budget" ||
      requests[0].additional !== 1 || requests[0].attempt_id !== "a" ||
      requests[0].task_id !== task.id ||
      requests[0].expected_version !== task.version ||
      requests[0].review_kind !== "code"
    ) {
      throw new Error(
        "Review extension did not preserve its exact bounded command",
      );
    }
  } finally {
    unmount();
    globalThis.fetch = previousFetch;
  }
});

Deno.test("Reliability: obsolete transition proposals leave Overview while current proposals remain", () => {
  const current: Task = {
    ...task,
    role_settings: [{
      id: "manager-settings",
      role: "manager",
      revision: 1,
      config: { provider: "codex", model: "gpt-6.1-sol", effort: "xhigh" },
      effective_generation_id: "manager-current",
    }],
    active_attempt: {
      ...task.active_attempt!,
      plan_hash: "plan",
      candidate_hash: "candidate",
    },
  };
  const proposal = {
    id: "current",
    attempt_id: "a1",
    role_generation_id: "manager-current",
    kind: "transition_proposal",
    state: "proposed",
    expected_version: 7,
    updated_at: "2026-10-10T00:00:00Z",
    payload: {
      role_generation_id: "manager-current",
      source_phase: "implementation",
      phase: "code_review",
      expected_task_version: 7,
      plan_hash: "plan",
      candidate_hash: "candidate",
    },
  };
  const controls = [proposal, {
    ...proposal,
    id: "finished",
    state: "finished",
  }, {
    ...proposal,
    id: "old-version",
    payload: { ...proposal.payload, expected_task_version: 6 },
  }, {
    ...proposal,
    id: "old-candidate",
    payload: { ...proposal.payload, candidate_hash: "old" },
  }, {
    ...proposal,
    id: "old-manager",
    role_generation_id: "manager-old",
    payload: { ...proposal.payload, role_generation_id: "manager-old" },
  }];
  try {
    mount(
      <TaskDetail
        task={current}
        state={{ ...liveBase, tasks: [current], controls }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelectorAll(".task-overview-side > .panel").length === 2,
      "Overview presented historical proposals as current work",
    );
    check(
      [...document.querySelectorAll("button")].filter((b) =>
        b.textContent === "Apply proposed step"
      ).length === 1,
      "the current proposal was hidden or obsolete proposals remained actionable",
    );
    rerender(
      <TaskDetail
        task={{ ...current, lifecycle: "done" }}
        state={{ ...liveBase, controls }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      !document.body.textContent?.includes(
        "The manager proposed moving to another step",
      ),
      "finished task still promotes a historical transition",
    );
    click("Activity");
    check(
      document.body.textContent?.includes("Earlier transition proposals"),
      "Activity lost historical proposals",
    );
    check(
      ![...document.querySelectorAll("button")].some((button) =>
        button.textContent === "Apply proposed step"
      ),
      "historical proposal could still be applied",
    );
  } finally {
    unmount();
  }
});

Deno.test("Reliability: returning to the dashboard refreshes open check results without a reload or mutation", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const registrations: {
    target: "window" | "document";
    type: string;
    listener: Parameters<typeof window.addEventListener>[1];
    removed: boolean;
  }[] = [];
  const restoreListeners = [
    { target: window, name: "window" as const, events: ["focus", "online"] },
    {
      target: window.document,
      name: "document" as const,
      events: ["visibilitychange"],
    },
  ].map(({ target, name, events }) => {
    const add = target.addEventListener;
    const remove = target.removeEventListener;
    target.addEventListener = (...args: Parameters<typeof add>) => {
      if (events.includes(args[0])) {
        registrations.push({
          target: name,
          type: args[0],
          listener: args[1],
          removed: false,
        });
      }
      add.apply(target, args);
    };
    target.removeEventListener = (...args: Parameters<typeof remove>) => {
      for (const registration of registrations) {
        if (
          registration.target === name && registration.type === args[0] &&
          registration.listener === args[1]
        ) {
          registration.removed = true;
        }
      }
      remove.apply(target, args);
    };
    return () => {
      target.addEventListener = add;
      target.removeEventListener = remove;
    };
  });
  const methods: string[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      return new Response("[]");
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.task", "AJ-1");
  const checking: Task = {
    ...task,
    active_attempt: {
      ...task.active_attempt!,
      phase: "checks",
      candidate_hash: "candidate",
    },
  };
  const selected: TripTaskVerification = {
    attempt_id: "a1",
    selected_revision: 1,
    check_id: "focused",
    required: true,
    candidate_hash: "candidate",
    exact_command_hash: "command",
    scope_hash: "scope",
    command: {
      kind: "structured_argv",
      executable: "python3",
      arguments: ["-m", "unittest"],
      cwd: ".",
    },
    authorization: {
      once_available: true,
      reusable: false,
      family: false,
      authorized: true,
      action_state: "actionable",
      state: "approved_once",
      source: "service_check",
    },
  };
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(
      snapshotAt("service-a", "10", {
        tasks: [checking],
        trip_task_verification: [selected],
      }),
    );
    await settle();
    click("Checks");
    await settle();
    check(
      document.body.textContent?.includes("Not run yet"),
      "fixture did not start with a pending check",
    );
    act(() => window.dispatchEvent(new window.Event("focus")));
    await settle();
    check(
      live.reads.length === 2,
      "returning to the dashboard left checks stale until the watchdog or reload",
    );
    live.reads[1].resolve(
      snapshotAt("service-a", "11", {
        tasks: [checking],
        trip_task_verification: [{
          ...selected,
          authorization: {
            ...selected.authorization,
            once_available: false,
            authorized: false,
            action_state: "current_receipt",
          },
          latest_run: {
            id: "run",
            attempt_id: "a1",
            acceptance_coverage: [],
            evidence: {},
            status: "finished",
            exit_code: 0,
            freshness_state: "current",
            created_at: "2026-10-10T00:00:00Z",
            finished_at: "2026-10-10T00:00:01Z",
          },
        }],
      }),
    );
    await settle();
    check(
      document.querySelector('[role="tab"][aria-selected="true"]')
        ?.textContent === "Checks",
      "refresh closed the open check view",
    );
    check(
      document.body.textContent?.includes("Passed") &&
        !document.body.textContent?.includes("Not run yet"),
      "finished check did not update in place",
    );
    check(
      methods.every((method) => method === "GET"),
      "refresh submitted an action",
    );
    act(() => window.dispatchEvent(new window.Event("online")));
    await settle();
    check(live.reads.length === 3, "network restoration did not refresh state");
    live.reads[2].resolve(snapshotAt("service-a", "12", { tasks: [checking] }));
    await settle();
    const visibility = Object.getOwnPropertyDescriptor(
      document,
      "visibilityState",
    );
    try {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        value: "hidden",
      });
      act(() =>
        window.document.dispatchEvent(new window.Event("visibilitychange"))
      );
      await settle();
      check(
        live.reads.length === 3,
        "hiding the page triggered a return refresh",
      );
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        value: "visible",
      });
      act(() =>
        window.document.dispatchEvent(new window.Event("visibilitychange"))
      );
      await settle();
      check(live.reads.length === 4, "showing the page did not refresh state");
      live.reads[3].resolve(
        snapshotAt("service-a", "13", { tasks: [checking] }),
      );
      await settle();
    } finally {
      if (visibility) {
        Object.defineProperty(document, "visibilityState", visibility);
      } else Reflect.deleteProperty(document, "visibilityState");
    }
    unmount();
    for (
      const [target, type] of [["window", "focus"], ["window", "online"], [
        "document",
        "visibilitychange",
      ]]
    ) {
      const matching = registrations.filter((registration) =>
        registration.target === target && registration.type === type
      );
      check(
        matching.length > 0,
        `dashboard did not register ${target} ${type}`,
      );
      check(
        matching.every((registration) => registration.removed),
        `unmounted dashboard did not remove its ${target} ${type} listener`,
      );
    }
    const reads = live.reads.length;
    act(() => window.dispatchEvent(new window.Event("focus")));
    await settle();
    check(
      live.reads.length === reads,
      "unmounted dashboard triggered a state read",
    );
  } finally {
    unmount();
    for (const restore of restoreListeners) restore();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Reliability: checks awaiting Manager conformance show the next step and preserve holds", () => {
  const checking: Task = {
    ...task,
    active_attempt: { ...task.active_attempt!, phase: "checks" },
    progress: {
      reason_code: "workflow.manager_conformance_or_lane_yield_missing",
      waiting_reason: "Waiting for plan conformance",
      responsible: "agent",
      responsible_role: "manager",
      next_operation: null,
      next_target: null,
      waiting_since: null,
      last_meaningful_at: null,
      last_meaningful_event: null,
      last_agent_activity_at: null,
      activity: "agent_live_idle",
    },
  };
  for (
    const reason of [
      "workflow.manager_conformance_dispatch_available",
      "workflow.manager_conformance_stop_available",
      "workflow.manager_conformance_or_lane_yield_missing",
    ]
  ) {
    const current = {
      ...checking,
      progress: { ...checking.progress!, reason_code: reason },
    };
    check(
      taskStatus(current).label === "Checking the result against the plan",
      "finished checks still appeared to be running",
    );
    try {
      mount(
        <TaskDetail
          task={current}
          state={{ ...liveBase, tasks: [current] }}
          onClose={noop}
          onChanged={noop}
        />,
      );
      check(
        document.body.textContent?.includes("Checking the result against the plan"),
        "task detail did not use the current phase label",
      );
    } finally {
      unmount();
    }
  }
  check(
    taskStatus({ ...checking, progress: null }).label === "Running checks",
    "normal check execution changed",
  );
  check(
    taskStatus({ ...checking, attention: "paused" }).label === "Paused",
    "conformance hid a human hold",
  );
  check(
    taskStatus({ ...checking, attention: "needs_recovery" }).label ===
      "Manual action needed",
    "conformance hid recovery",
  );
});

Deno.test("Paused task actions survive snapshot reads and live updates", async () => {
  const priorFetch = globalThis.fetch;
  const notice: AttentionItem = {
    ...railItem("task:AJ-1:paused", "blocked", "Paused", {
      kind: "task",
      project_id: "p1",
      task_id: "AJ-1",
      task_version: 7,
    }),
    action: { kind: "open_task", label: "Open task" },
  };
  const state = snapshotAt("paused-task-api", "2", {
    projects: [initialized],
    tasks: [{ ...task, attention: "paused" }],
    attention: [notice],
    task_actions: [{
      task_id: "AJ-1",
      item_id: notice.id,
      item_ids: [notice.id],
      action: notice.action!,
    }],
  });
  globalThis.fetch = (async (input: string | URL | Request) => {
    const url = String(input);
    check(
      url === "/api/state" || url.startsWith("/api/state/wait?"),
      "snapshot reader used an unexpected route",
    );
    return new Response(JSON.stringify(
      url === "/api/state" ? state : changedTo(state),
    ));
  }) as typeof fetch;
  try {
    const initial = await getState();
    const update = await waitForState(
      { incarnation: state.incarnation, revision: "1" },
      { waitMs: 100, requestMs: 1000 },
      new AbortController().signal,
    );
    if (update.outcome !== "state_changed") {
      throw new Error("live update was not delivered");
    }
    for (const snapshot of [initial, update.state]) {
      check(
        snapshot.attention[0].action?.kind === "open_task" &&
          snapshot.task_actions?.[0].action.kind === "open_task",
        "paused task actions were rejected or lost at the API boundary",
      );
    }
  } finally {
    globalThis.fetch = priorFetch;
  }
});

Deno.test("Prepared task attention opens controls and Continue targets only that task", async () => {
  const live = liveHarness();
  const priorEnvironment = { ...liveEnvironment };
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.body) requests.push(JSON.parse(String(init.body)));
      return new Response(JSON.stringify({ result: { state: "continued" } }));
    }) as typeof fetch;
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  const paused: Task = {
    ...task,
    attention: "paused",
    active_attempt: {
      ...task.active_attempt!,
      phase: "planning",
      status: "held",
    },
  };
  const notice: AttentionItem = {
    ...railItem("task:AJ-1:paused", "blocked", "Paused", {
      kind: "task",
      project_id: "p1",
      task_id: "AJ-1",
      task_version: 7,
    }),
    reason: "This task is paused. Choose Continue to start its work.",
    action: { kind: "open_task", label: "Open task" },
  };
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(snapshotAt("service-a", "71", {
      projects: [{ ...initialized, queue_paused: true }],
      tasks: [paused],
      attention: [notice],
      decisions: [{
        decision_schema: 1,
        reason_code: "workflow.task_attention_required",
        disposition: "held",
        subject: { task_id: "AJ-1", attempt_id: "a1" },
        observed_revision: { task_version: 7 },
        primary_blocker: {
          code: "workflow.task_attention_required",
          state: "pending",
          owner: "human",
          evidence: { attention: "paused" },
          message: notice.reason,
        },
        prerequisites: [],
        ownership: { owner: "human", state: "held", binding: {} },
        next_action: null,
        control_policy: {
          allowed_controls: ["continue", "run_next", "cancel"],
        },
      }],
    }));
    await settle();
    const open = document.querySelector<HTMLButtonElement>(
      '[data-attention-id="task:AJ-1:paused"] button',
    );
    check(
      open?.textContent?.startsWith("Open task"),
      "paused task still looks like a recovery failure",
    );
    act(() => open!.click());
    await settle();
    check(
      requests.length === 0,
      "opening a paused task changed workflow state",
    );
    const dialog = document.querySelector('[role="dialog"]');
    check(
      dialog?.textContent?.includes("Choose Continue"),
      "paused task did not explain the next step",
    );
    const resume = [...dialog!.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Continue");
    check(
      resume && !resume.disabled,
      "Continue is unavailable for the prepared task",
    );
    act(() => resume!.click());
    await settle();
    check(
      requests.length === 1 && requests[0].kind === "control" &&
        requests[0].action === "continue" && requests[0].task_id === "AJ-1" &&
        requests[0].expected_version === 7,
      "Continue changed project pickup or lost the exact task/version",
    );
  } finally {
    unmount();
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Draft deletion confirms once, closes on success, and explains blocked deletion", async () => {
  const requests: Record<string, unknown>[] = [];
  let finish: ((response: Response) => void) | undefined;
  let closed = 0;
  let changed = 0;
  const draft: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
    draft_deletion: { allowed: true, reason: null },
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (String(_input) === "/api/state") {
        return new Response(JSON.stringify(snapshotAt("draft-delete-api", "1", {
          tasks: [draft],
        })));
      }
      requests.push(JSON.parse(String(init?.body)));
      return await new Promise<Response>((resolve) => {
        finish = resolve;
      });
    }) as typeof fetch;
  localStorage.clear();
  try {
    const initial = await getState();
    check(
      initial.tasks[0].draft_deletion?.allowed,
      "draft deletion authority was lost at the API boundary",
    );
    mount(
      <TaskDetail
        task={initial.tasks[0]}
        state={initial}
        onClose={() => closed++}
        onChanged={() => changed++}
      />,
    );
    click("Delete draft");
    check(requests.length === 0, "opening confirmation deleted the draft");
    check(
      document.body.textContent?.includes("cannot be restored"),
      "permanent deletion was not explained",
    );
    click("Keep draft");
    check(
      !document.querySelector('[aria-label="Confirm draft deletion"]'),
      "cancel did not dismiss confirmation",
    );
    click("Delete draft");
    click("Confirm delete draft");
    click("Confirm delete draft");
    await settle();
    check(
      requests.length === 1 && requests[0].kind === "delete_draft_task" &&
        requests[0].task_id === draft.id && requests[0].expected_version === 7,
      "delete repeated or lost the exact draft version",
    );
    check(
      closed === 0 && changed === 0,
      "pending deletion was shown as success",
    );
    finish!(
      new Response(JSON.stringify({ result: { state: "draft_deleted" } })),
    );
    await settle();
    check(
      closed === 1 && changed === 1,
      "confirmed deletion did not close and refresh",
    );
    const blocked = {
      ...draft,
      draft_deletion: {
        allowed: false,
        reason:
          "Other tasks depend on this draft. Remove those dependencies in each task's Changes tab before deleting it.",
      },
    };
    mount(
      <TaskDetail
        task={blocked}
        state={{ ...liveBase, tasks: [blocked] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    const deletion = [...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Delete draft");
    check(
      deletion?.disabled && document.body.textContent?.includes("Changes tab"),
      "unavailable deletion omitted its reason and recovery step",
    );
    mount(
      <TaskDetail
        task={task}
        state={{ ...liveBase, tasks: [task] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      !document.body.textContent?.includes("Delete draft"),
      "started task offered deletion",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Queued dependencies can be removed and added with exact task versions", async () => {
  const requests: Record<string, unknown>[] = [];
  const prerequisite: Task = { ...task, id: "AJ-2", title: "Previous work" };
  const available: Task = { ...task, id: "AJ-3", title: "Another task" };
  const queued: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
    dependencies: [{ task_id: prerequisite.id, verified_at: null }],
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(
        JSON.stringify({ result: { state: "dependency_removed" } }),
      );
    }) as typeof fetch;
  const show = (current: Task) => (
    <TaskDetail
      task={current}
      state={{ ...liveBase, tasks: [current, prerequisite, available] }}
      onClose={noop}
      onChanged={noop}
    />
  );
  localStorage.clear();
  try {
    mount(show(queued));
    click("Changes");
    const select = document.querySelector<HTMLSelectElement>(
      '[aria-label="Dependency task"]',
    )!;
    check(
      ![...select.options].some((option) => option.value === prerequisite.id),
      "existing dependency was offered again",
    );
    click("Remove dependency");
    await settle();
    click("Remove dependency");
    check(
      requests.length === 1 && requests[0].kind === "remove_dependency" &&
        requests[0].task_id === queued.id &&
        requests[0].depends_on_task_id === prerequisite.id &&
        requests[0].expected_version === 7,
      "remove lost binding or repeated before refresh",
    );
    const updated = { ...queued, version: 8, dependencies: [] };
    act(() => root!.render(show(updated)));
    await settle();
    const add = document.querySelector<HTMLSelectElement>(
      '[aria-label="Dependency task"]',
    )!;
    act(() => {
      add.value = available.id;
      add.dispatchEvent(new Event("change", { bubbles: true }));
    });
    click("Add");
    await settle();
    check(
      requests.length === 2 && requests[1].kind === "add_dependency" &&
        requests[1].depends_on_task_id === available.id &&
        requests[1].expected_version === 8,
      "add did not use refreshed task version",
    );
    mount(show({ ...task, dependencies: queued.dependencies }));
    click("Changes");
    check(
      !document.querySelector('[aria-label="Dependency task"]') &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent === "Remove dependency"
        ),
      "started task still offers dependency edits",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("F17 dependency integration refs stay with their edges after refresh", async () => {
  localStorage.clear();
  const first = { task_id: "AJ-dependency-a", verified_at: null };
  const second = { task_id: "AJ-dependency-b", verified_at: null };
  const queued: Task = { ...task, lifecycle: "backlog", active_attempt: undefined, dependencies: [first, second] };
  const view = (selected: Task) => <TaskDetail task={selected}
    state={{ ...liveBase, tasks: [selected] }} onClose={noop} onChanged={noop} />;
  const commands: Record<string, unknown>[] = [];
  globalThis.fetch = (async (url, init) => {
    if (String(url) !== "/api/command") return new Response("[]");
    commands.push(JSON.parse(String(init?.body)));
    return knowledgeJson({ result: { state: "integration_recorded" } });
  }) as typeof fetch;
  try {
    mount(view(queued));
    click("Changes");
    const refFor = (id: string) => findField(`Integration ref for ${id}`);
    change(refFor(first.task_id), "main-with-a");
    check(refFor(second.task_id).value === "", "editing one dependency changed its neighbor");
    change(refFor(second.task_id), "main-with-b");
    rerender(view({ ...queued, version: queued.version + 1, dependencies: [second, first] }));
    check(refFor(first.task_id).value === "main-with-a" && refFor(second.task_id).value === "main-with-b",
      "the refreshed dependency order moved refs to different edges");
    click("Record", refFor(second.task_id).closest(".review-row")!);
    await settle();
    check(commands.length === 1 && commands[0].kind === "record_integration" &&
      commands[0].depends_on_task_id === second.task_id && commands[0].git_ref === "main-with-b" &&
      commands[0].expected_version === queued.version + 1,
      "Record submitted a different dependency, ref, or task version");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Uncertain draft deletion retains the exact operation after reopening", async () => {
  const requests: Record<string, unknown>[] = [];
  let closed = 0;
  const draft: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
    draft_deletion: { allowed: true, reason: null },
  };
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      if (requests.length === 1) throw new TypeError("Connection lost");
      return new Response(
        JSON.stringify({ result: { state: "draft_deleted" } }),
      );
    }) as typeof fetch;
  const show = () =>
    mount(
      <TaskDetail
        task={draft}
        state={{ ...liveBase, tasks: [draft] }}
        onClose={() => closed++}
        onChanged={noop}
      />,
    );
  localStorage.clear();
  try {
    show();
    click("Delete draft");
    click("Confirm delete draft");
    await settle();
    check(
      closed === 0 && requests.length === 1,
      "uncertain delete was retried or shown as successful",
    );
    show();
    click("Delete draft");
    click("Confirm delete draft");
    await settle();
    check(
      requests.length === 2 &&
        requests[0].operation_id === requests[1].operation_id &&
        JSON.stringify(requests[0]) === JSON.stringify(requests[1]),
      "reopened delete lost exact operation identity",
    );
    check(closed === 1, "reconciled delete did not close the task");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Project defaults recover empty draft roles without starting work and retain uncertain identity", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let finish!: (response: Response) => void;
  let fail!: (reason: unknown) => void;
  let refreshes = 0;
  globalThis.fetch = ((input, init) => {
    if (String(input).includes("role-preparations")) {
      return Promise.resolve(new Response(JSON.stringify([])));
    }
    if (String(input) === "/api/state") {
      return Promise.resolve(
        new Response(
          JSON.stringify(
            snapshotAt("defaults-service", "9", { tasks: [draft] }),
          ),
        ),
      );
    }
    requests.push(JSON.parse(String(init?.body)));
    return new Promise<Response>((resolve, reject) => {
      finish = resolve;
      fail = reject;
    });
  }) as typeof fetch;
  const draft: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
    role_settings: [],
  };
  const card = (value = draft, owner = initialized) => (
    <RoleSettings
      task={value}
      project={owner}
      sessions={[]}
      onChanged={() => refreshes++}
    />
  );
  try {
    mount(card());
    await settle();
    click("Use project defaults");
    await settle();
    rerender(card({ ...draft, version: draft.version + 1 }));
    click("Applying project defaults");
    check(
      requests.length === 1,
      "a snapshot update released the in-flight defaults guard",
    );
    const saved = requests[0];
    check(
      saved.kind === "update_task" &&
        saved.expected_version === draft.version &&
        saved.task_id === draft.id &&
        JSON.stringify(saved.role_overrides) === JSON.stringify(inheritedRoles),
      "defaults did not copy the exact six project choices",
    );
    finish(new Response(JSON.stringify({ result: { state: "updated" } })));
    await settle();
    check(
      refreshes === 1 &&
        document.body.textContent?.includes("Project role choices saved"),
      "save did not refresh settings",
    );
    check(
      !requests.some((request) =>
        request.kind === "make_ready" || request.kind === "runtime_probe_launch"
      ),
      "copying defaults started work",
    );
    unmount();

    mount(card());
    await settle();
    click("Use project defaults");
    await settle();
    fail(new TypeError("Connection lost"));
    await settle();
    const uncertain = requests.at(-1)!;
    check(
      document.body.textContent?.includes("outcome is unknown"),
      "uncertain save was called a definite failure",
    );
    click("Use project defaults");
    await settle();
    check(
      requests.at(-1) === uncertain,
      "uncertain save automatically repeated",
    );
    click("Check whether it was saved");
    await settle();
    check(
      requests.at(-1) === uncertain,
      "checking the outcome repeated the mutation",
    );
    // The authoritative read still shows the draft at the sent version with
    // none of the project choices, so the save is reported as not applied.
    check(
      document.body.textContent?.includes("were not applied") &&
        !document.body.textContent.includes("outcome is unknown"),
      "the outcome check did not use the state it read",
    );
    unmount();
    mount(card());
    await settle();
    click("Use project defaults");
    await settle();
    check(
      requests.at(-1)?.operation_id === uncertain.operation_id,
      "manual retry lost the exact operation identity",
    );
    finish(new Response(JSON.stringify({ result: { state: "updated" } })));
    await settle();
    unmount();

    mount(card(draft, { ...initialized, settings: {} }));
    check(
      document.querySelector<HTMLButtonElement>(".project-role-defaults button")
        ?.disabled,
      "incomplete defaults were enabled",
    );
    rerender(card(task));
    check(
      !document.body.textContent?.includes("Use project defaults"),
      "running work exposed bulk role replacement",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Stopped session recorded output survives historical cmux failures and reloads", async () => {
  const { useSessionAccess } = await import("./components/SessionTree");
  const { cmuxOutcomeWithDurableSurface, terminalGuidance } = await import(
    "./cmuxRouting"
  );
  const surface = persistentSurface("closed-viewer", {
    surface_state: "lost",
    attachment_state: "ended",
    last_error: "terminal closed",
  });
  const ended: Session = {
    ...managerSession,
    status: "exited",
    transcript_epoch: "e",
    cmux_surface: surface,
    reported_in_latest_invocation: true,
  };
  const recorded: CmuxViewOutcome = {
    state: "recorded_output",
    message: "retained transcript",
    retry_available: false,
    recorded_output: {
      frames: [{
        epoch: "e",
        sequence: 1,
        captured_at: "",
        encoding: "utf8",
        data: "Finished report body",
        gap: false,
      }],
      next_sequence: 1,
      has_more: false,
    },
  };
  let viewed = 0;
  function Card() {
    const access = useSessionAccess([ended], {
      onView: () => {
        viewed++;
        return Promise.resolve(recorded);
      },
      onSetKeyboardControl: () => {
        throw new Error("stopped session requested keyboard control");
      },
      onDiscard: () => {
        throw new Error("stopped session requested terminal discard");
      },
      onChanged: noop,
    });
    return (
      <SessionTree
        sessions={[ended]}
        access={access}
        setupProjectId={() => undefined}
        onOpenSetup={noop}
      />
    );
  }
  try {
    check(
      cmuxOutcomeWithDurableSurface(recorded, surface) === recorded,
      "saved terminal failure overrode the transcript",
    );
    check(
      !terminalGuidance(recorded).includes("could not show"),
      "recorded output was described as a failed terminal",
    );
    const historyRequests: Record<string, unknown>[] = [];
    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        historyRequests.push(body);
        return new Response(JSON.stringify({
          result: body.kind === "history_page" ? recorded.recorded_output : [],
        }));
      }) as typeof fetch;
    mount(<Card />);
    check(
      !document.body.textContent?.includes("View fresh view-only surface"),
      "stopped session offered a live viewer",
    );
    click("View recorded output");
    await settle();
    rerender(<Card />);
    const pages = historyRequests.filter((body) =>
      body.kind === "history_page"
    );
    check(
      viewed === 0 && pages.length === 1 && pages[0].transcript_epoch === "e" &&
        document.querySelector(".session-history-text")?.textContent ===
          "Finished report body",
      "a stopped session's saved output used a live view or repeated its read",
    );
    check(
      document.body.textContent?.includes("never restarts the agent") &&
        !document.body.textContent.includes("the agent keeps working"),
      "the recorded output reader implied a running agent",
    );
    click("Close recorded output");
    check(
      !document.querySelector(".session-history-text"),
      "Close recorded output did not hide the transcript",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Close output and newer Views keep late session results hidden while their native work finishes", async () => {
  const { useSessionAccess } = await import("./components/SessionTree");
  type Pending<T> = {
    resolve: (value: T) => void;
    reject: (reason: unknown) => void;
  };
  const views: Pending<CmuxViewOutcome>[] = [];
  const keyboard: Array<Pending<CmuxKeyboardControlOutcome> & { action: string }> = [];
  const discards: Pending<CmuxViewOutcome>[] = [];
  let refreshes = 0;
  const live = persistentSurface("presentation-route");
  const controlled = persistentSurface("presentation-route", {
    desired_input_state: "control",
    actual_input_state: "control",
    control_revision: 1,
    applied_revision: 1,
  });
  const reserved: Session = {
    ...managerSession,
    id: "reserved-session",
    cmux_surface: persistentSurface("reserved-route", {
      surface_state: "unknown",
      attachment_state: "ended",
    }),
  };
  function Card({ session }: { session: Session }) {
    const access = useSessionAccess([session], {
      onView: () =>
        new Promise<CmuxViewOutcome>((resolve, reject) =>
          views.push({ resolve, reject })
        ),
      onSetKeyboardControl: (_sessionId, _surface, action) =>
        new Promise<CmuxKeyboardControlOutcome>((resolve, reject) =>
          keyboard.push({ action, resolve, reject })
        ),
      onDiscard: () =>
        new Promise<CmuxViewOutcome>((resolve, reject) =>
          discards.push({ resolve, reject })
        ),
      onChanged: () => refreshes++,
    });
    return (
      <>
        <button onClick={() => void access.view(session.id)}>View</button>
        <button onClick={() => void access.take(session.id)}>Take</button>
        <button onClick={() => void access.release(session.id)}>Release</button>
        <button onClick={() => void access.discard(session.id)}>Discard</button>
        <button onClick={() => access.close(session.id)}>Close</button>
        <output>{access.routeFor(session.id)?.message ?? "hidden"}</output>
        <small>{access.discarding[session.id] ? "discarding" : "settled"}</small>
      </>
    );
  }
  const shown = () => document.querySelector("output")?.textContent ?? "";
  const viewed = (
    message: string,
    surface = live,
  ): CmuxViewOutcome => ({
    state: "view_only",
    message,
    retry_available: false,
    surface,
  });
  try {
    mount(<Card session={managerSession} />);
    click("View");
    check(shown().startsWith("Reserving"), "View did not show its pending output");
    click("Close");
    views[0].resolve(viewed("late view"));
    await settle();
    click("View");
    click("Close");
    views[1].reject(new Error("late view failure"));
    await settle();
    check(
      shown() === "hidden" && refreshes === 1,
      "a View answered after Close output reopened it or skipped its refresh",
    );

    click("View");
    click("View");
    views[3].resolve(viewed("newest view"));
    await settle();
    views[2].resolve(viewed("earlier view"));
    await settle();
    check(
      shown() === "newest view",
      "an earlier View replaced a newer one, or View could not reopen closed output",
    );

    let before = refreshes;
    click("Take");
    click("Close");
    views[4].resolve(viewed("take view"));
    await settle();
    check(
      keyboard.length === 1 && keyboard[0].action === "acquire" &&
        shown() === "hidden",
      "Close output during Take cancelled its keyboard request or reopened the output",
    );
    keyboard[0].resolve({
      state: "control",
      message: "control applied",
      surface: controlled,
    });
    await settle();
    check(
      shown() === "hidden" && refreshes === before + 2,
      "Take's late result reopened closed output or skipped its refresh",
    );

    click("View");
    views[5].resolve(viewed("control shown", controlled));
    await settle();
    before = refreshes;
    click("Release");
    check(
      shown().startsWith("Keyboard-control release is pending"),
      "Release did not show its pending state",
    );
    click("Close");
    keyboard[1].resolve({
      state: "view_only",
      message: "released",
      surface: { ...live, control_revision: 2, applied_revision: 2 },
    });
    await settle();
    check(
      keyboard[1].action === "release" && shown() === "hidden" &&
        refreshes === before + 1,
      "Release's late result reopened closed output or skipped its refresh",
    );

    mount(<Card session={reserved} />);
    before = refreshes;
    click("Discard");
    check(
      document.querySelector("small")?.textContent === "discarding",
      "Discard did not show it was busy",
    );
    click("Close");
    discards[0].resolve({
      state: "failed",
      message: "reservation discarded",
      retry_available: true,
      surface: persistentSurface("reserved-route", {
        surface_state: "retired",
        attachment_state: "failed",
      }),
    });
    await settle();
    check(
      shown() === "hidden" &&
        document.querySelector("small")?.textContent === "settled" &&
        refreshes === before + 1,
      "Discard's late result reopened closed output or left it busy",
    );
  } finally {
    unmount();
  }
});

Deno.test("Queued edit remains pending when another client advances the task version", async () => {
  localStorage.clear();
  const queued: Task = {
    ...task,
    lifecycle: "backlog",
    active_attempt: undefined,
    dependencies: [{ task_id: "AJ-2" }],
  };
  const other = { ...task, id: "AJ-2", title: "Prerequisite" };
  let resolve!: (response: Response) => void;
  let requests = 0;
  globalThis.fetch = ((_input, init) => {
    if (init?.body) requests++;
    return new Promise<Response>((done) => {
      resolve = done;
    });
  }) as typeof fetch;
  const card = (value: Task) => (
    <TaskDetail
      task={value}
      state={{ ...liveBase, tasks: [value, other] }}
      onClose={noop}
      onChanged={noop}
    />
  );
  try {
    mount(card(queued));
    click("Changes");
    click("Remove dependency");
    await settle();
    rerender(card({ ...queued, version: queued.version + 1 }));
    click("Remove dependency");
    await settle();
    check(
      requests === 1,
      "new snapshot allowed another edit before the first request resolved",
    );
    resolve(
      new Response(JSON.stringify({ error: "task version is stale" }), {
        status: 409,
      }),
    );
    await settle();
    const remove = [...document.querySelectorAll("button")].find((button) =>
      button.textContent === "Remove dependency"
    );
    check(
      remove && !remove.disabled,
      "completed rejection left the new version permanently busy",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Probe launch explains conflicting writer and reviewer sessions before dispatch", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  const runtimeBodies: string[] = [];
  const runtimeStarts = new Set<unknown>();
  const capacityBodies: string[] = [];
  let refusedLaunchId: unknown;
  let capacityFull = true;
  let replayReply: "admission" | "wrong-hash" | "wrong-id" | "pending" | "terminal" = "admission";
  globalThis.fetch = (async (_input, init) => {
    const body = String(init?.body);
    const request = JSON.parse(body);
    requests.push(request);
    if (request.kind === "runtime_probe_launch") {
      if (request.admission_id === "capacity-scope") {
        capacityBodies.push(body);
        if (capacityFull && capacityBodies.length === 1) {
          refusedLaunchId = request.operation_id;
          throw new TypeError("Connection lost after saving the capacity refusal");
        }
        if (request.operation_id === refusedLaunchId) {
          switch (replayReply) {
            case "admission":
              return knowledgeJson({ error: "Request admission refused", outcome_unknown: false }, 403);
            case "wrong-hash":
              return knowledgeJson({ error: "Request hash mismatch", operation_id: refusedLaunchId, outcome_unknown: false }, 409);
            case "wrong-id":
              return knowledgeJson({ error: "Another launch was refused", operation_id: "other-launch", outcome_unknown: false, terminal_refusal: true }, 409);
            case "pending":
              return knowledgeJson({ error: "Launch still pending", operation_id: refusedLaunchId, outcome_unknown: true }, 409);
            case "terminal":
              return knowledgeJson({ error: "At capacity", operation_id: refusedLaunchId, outcome_unknown: false, terminal_refusal: true }, 409);
          }
        }
        check(!capacityFull, "the client requested a new launch before the saved refusal was confirmed");
        runtimeStarts.add(request.operation_id);
        return setupLaunchReceipt(request);
      }
      runtimeStarts.add(request.operation_id);
      runtimeBodies.push(body);
      if (runtimeBodies.length === 1) {
        return setupLaunchReceipt({
          ...request, operation_id: "other-launch", admission_id: "other-admission",
          attempt_id: "other-attempt", session_id: "other-session",
        });
      }
      if (runtimeBodies.length === 2) {
        return setupLaunchReceipt({ ...request, admission_id: "other-admission" });
      }
    }
    return requests.length === 1 ? new Response("null") : setupLaunchReceipt(request);
  }) as typeof fetch;
  const reader: TripSetupState["sessions"][number] = {
    id: "probe-reader",
    attempt_id: "probe-attempt",
    role: "explorer",
    provider: "codex",
    generation: 1,
    lane_id: "default",
    status: "running",
    launch_state: "started",
    readiness: "busy",
    capture_state: "capturing",
    has_native_session: true,
    resume_count: 0,
    updated_at: "",
  };
  const setup: TripSetupState = {
    setup_operation_id: "probe-conflict",
    project_id: initialized.id,
    state: "probing",
    probe_attempt_id: "probe-attempt",
    target_inventory: {},
    final_files: [],
    installation_source_binding_complete: false,
    installation_source_binding_reason: "probes",
    selected_profiles: [],
    probe_receipts: [],
    sessions: [reader],
    runtime_admissions: [],
    agents_file: {},
    created_at: "",
    updated_at: "",
  };
  const card = (value: TripSetupState) => (
    <ProjectSetup
      project={initialized}
      setup={value}
      onChanged={noop}
      onViewSession={cmuxFixture}
    />
  );
  const implementer = () =>
    [...document.querySelectorAll(".setup-invocation")].find((row) =>
      row.querySelector("strong")?.textContent === "Implementer"
    )!;
  try {
    mount(card(setup));
    const launch = implementer().querySelector<HTMLButtonElement>("button")!;
    check(
      launch.disabled &&
        implementer().textContent?.includes("Waiting for Explorer to stop"),
      "writer launch failed to explain the active reader",
    );
    act(() => launch.click());
    await settle();
    check(requests.length === 0, "blocked probe dispatched a paid action");
    rerender(card({ ...setup, sessions: [{ ...reader, status: "exited" }] }));
    const available = implementer().querySelector<HTMLButtonElement>("button")!;
    check(!available.disabled, "writer stayed blocked after the reader exited");
    act(() => available.click());
    await settle();
    check(
      requests.length === 1 && requests[0].role === "implementer",
      "unblocked writer lost its exact dispatch role",
    );
    const key = `llmrelay.trip.operations.${initialized.id}`;
    check(localStorage.getItem(key)?.includes(String(requests[0].operation_id)),
      "an invalid launch envelope cleared the saved dispatch");
    act(() => implementer().querySelector<HTMLButtonElement>("button")!.click());
    await settle();
    check(requests.length === 2 && JSON.stringify(requests[1]) === JSON.stringify(requests[0]) &&
      localStorage.getItem(key) === "[]",
    "the checked launch result did not settle the exact saved dispatch");
    unmount();
    mount(
      card({
        ...setup,
        sessions: [{ ...reader, attempt_id: "unrelated-attempt" }],
      }),
    );
    check(
      !implementer().querySelector<HTMLButtonElement>("button")?.disabled,
      "another attempt incorrectly blocked this probe",
    );
    unmount();

    const runtime: TripSetupState = {
      ...setup,
      state: "activated",
      runtime_admissions: [{
        id: "runtime-scope",
        scope_hash: "scope",
        state: "authorized",
        fresh_call_count: 1,
        probes: [{
          role: "implementer",
          attempt_id: reader.attempt_id,
          state: "authorized",
          profile: { provider: "codex", model: "model", effort: "high" },
          profile_hash: "profile",
          project_config_revision_id: "config",
          project_configuration_hash: "configuration",
          adapter: "llmrelay_codex",
          adapter_hash: "adapter",
          capability_key: "capability",
          nonce: "nonce",
          has_native_session: false,
        }],
      }],
    };
    mount(card(runtime));
    click("Activate");
    const runtimeRow = document.querySelector(
      ".runtime-admission .profile-list > div",
    )!;
    check(
      runtimeRow.textContent?.includes("Waiting for Explorer to stop") &&
        runtimeRow.querySelector<HTMLButtonElement>("button")?.disabled,
      "runtime probe omitted its conflicting reader",
    );
    rerender(card({ ...runtime, sessions: [] }));
    click("Launch bounded probe"); await settle();
    const runtimeSaved = localStorage.getItem(key);
    check(runtimeBodies.length === 1 && runtimeSaved?.includes("runtime-scope") &&
      runtimeSaved.includes(String(requests.at(-1)?.operation_id)),
      "a valid same-role response for another admission settled the original launch");
    // The original launch became visible in the service before its receipt was recovered.
    mount(card({
      ...runtime, sessions: [],
      runtime_admissions: [{
        ...runtime.runtime_admissions[0], state: "running",
        probes: [{ ...runtime.runtime_admissions[0].probes[0], state: "running" }],
      }],
    }));
    check(runtimeBodies.length === 1, "remount redispatched the runtime launch");
    click("Recover saved runtime probe launch"); await settle();
    const claimedRuntime = JSON.parse(runtimeSaved!);
    claimedRuntime[0][1].replayClaimed = true;
    check(runtimeBodies.length === 2 && localStorage.getItem(key) === JSON.stringify(claimedRuntime),
      "matching operation ID alone settled a receipt for the wrong admission");
    click("Recover saved runtime probe launch"); await settle();
    check(runtimeBodies.length === 3 && runtimeBodies.every((body) => body === runtimeBodies[0]) &&
      runtimeStarts.size === 1 && localStorage.getItem(key) === "[]" &&
      !document.querySelector('[aria-label="Saved runtime probe launch"]'),
      "the runtime launch did not recover its exact receipt once");

    const atCapacity = {
      ...runtime,
      sessions: [],
      runtime_admissions: [{ ...runtime.runtime_admissions[0], id: "capacity-scope" }],
    };
    mount(card(atCapacity));
    click("Activate");
    click("Launch bounded probe"); await settle();
    const refusedBody = capacityBodies[0];
    const launchKey = "runtime:capacity-scope:implementer:launch";
    const unrelatedEntry = ["prepare-runtime", {
      id: "other-window-prepare",
      body: JSON.stringify({ action: "prepare_runtime_admission", project_id: initialized.id, expected_version: initialized.version }),
    }];
    const pendingLaunch = localStorage.getItem(key);
    check(typeof refusedLaunchId === "string" && pendingLaunch && JSON.parse(pendingLaunch)[0][0] === launchKey &&
      JSON.parse(pendingLaunch)[0][1].id === refusedLaunchId && runtimeStarts.size === 1,
      "losing the first capacity refusal lost the launch identity or started a probe");
    if (!pendingLaunch) throw new Error("missing launch journal");
    const savedWithOtherWindow = JSON.stringify([...JSON.parse(pendingLaunch), unrelatedEntry]);
    localStorage.setItem(key, savedWithOtherWindow);
    const claimedLaunch = JSON.parse(savedWithOtherWindow);
    claimedLaunch[0][1].replayClaimed = true;
    mount(card(atCapacity));
    click("Activate");
    check(capacityBodies.length === 1, "remount sent an unrequested launch");
    const recoverLaunch = async () => {
      click("Recover saved runtime probe launch");
      await settle();
    };
    for (const reply of ["admission", "wrong-hash", "wrong-id", "pending"] as const) {
      replayReply = reply;
      const before = capacityBodies.length;
      await recoverLaunch();
      check(capacityBodies.length === before + 1 && capacityBodies.at(-1) === refusedBody &&
        localStorage.getItem(key) === JSON.stringify(claimedLaunch) && runtimeStarts.size === 1,
        `the ${reply} response lost the original saved launch or dispatched another probe`);
    }
    replayReply = "terminal";
    await recoverLaunch();
    const unrelatedOnly = JSON.stringify([unrelatedEntry]);
    check(capacityBodies.length === 6 && capacityBodies.every((body) => body === refusedBody) &&
      localStorage.getItem(key) === unrelatedOnly && runtimeStarts.size === 1 &&
      !document.querySelector('[aria-label="Saved runtime probe launch"]'),
      "the exact terminal refusal did not clear only the refused launch");
    capacityFull = false;
    const freshLaunch = findButton("Launch bounded probe");
    check(!freshLaunch.disabled, "the confirmed refusal left the eligible probe blocked");
    act(() => { freshLaunch.click(); freshLaunch.click(); });
    await settle();
    check(capacityBodies.length === 7 && typeof JSON.parse(capacityBodies[6]).operation_id === "string" &&
      JSON.parse(capacityBodies[6]).operation_id !== refusedLaunchId &&
      runtimeStarts.size === 2 && localStorage.getItem(key) === unrelatedOnly,
      "capacity returning did not permit exactly one new launch identity");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Role readiness refreshes when runtime evidence changes without changing task settings", async () => {
  for (const surface of ["task settings", "Projects page"]) {
    let reads = 0;
    const live = liveHarness();
    const priorEnvironment = { ...liveEnvironment };
    liveEnvironment.transport = live.environment.transport;
    liveEnvironment.scheduler = live.environment.scheduler;
    localStorage.clear();
    localStorage.setItem("agenticjira.page", "roles");
    const config = {
      provider: "codex" as const,
      model: "fixture",
      effort: "high",
    };
    const configured: Task = {
      ...task,
      role_settings: [{
        id: "current-manager",
        role: "manager",
        revision: 1,
        config,
      }],
    };
    const admission = (state: string): RuntimeAdmissionState => ({
      id: "current-runtime",
      scope_hash: "scope",
      state,
      fresh_call_count: 1,
      probes: [{
        role: "manager",
        profile: config,
        profile_hash: "profile",
        project_config_revision_id: "configuration",
        project_configuration_hash: "configuration-hash",
        adapter: "codex",
        adapter_hash: "adapter-hash",
        capability_key: "readiness-key",
        nonce: "fixture-only",
        state,
        has_native_session: false,
      }],
    });
    const compatibility = {
      status: "matched" as const,
      observed_version: "fixture",
      pack_id: "fixture",
      pack_revision: "1",
      contract_id: "fixture",
      contract_revision: "1",
      short_hash: "hash",
      predicate_id: "fixture",
      missing_evidence: [],
      action: "requalify_exact_profile" as const,
      message: "Matched fixture",
    };
    let runtime = {
      ...admission("failed"),
      failure_reason: "Previous probe needs correction" as string | null,
    };
    globalThis.fetch = (async (input) => {
      if (!String(input).includes("role-preparations")) {
        throw new Error("unexpected mutation or request");
      }
      reads++;
      return new Response(JSON.stringify([{
        task_id: task.id,
        role: "manager",
        requested_revision: 1,
        config,
        status: "unverified",
        reason: "Verification pending",
        compatibility,
        capability_key: "readiness-key",
        qualification_contract: "functional-v2",
        runtime_admission: {
          ...runtime,
          qualification_contract: runtime.probes[0].qualification_contract,
        },
      }]));
    }) as typeof fetch;
    const card = () => (
      <RoleSettings
        task={configured}
        project={initialized}
        sessions={[]}
        runtimeAdmissions={[runtime]}
        onChanged={noop}
      />
    );
    const snapshot = (revision: string) =>
      snapshotAt("readiness-service", revision, {
        projects: [initialized],
        tasks: [configured],
        trip_setups: [{
          setup_operation_id: "readiness-setup",
          project_id: initialized.id,
          state: "activated",
          target_inventory: {},
          final_files: [],
          installation_source_binding_complete: true,
          installation_source_binding_reason: "Fixture installation is current",
          selected_profiles: [],
          probe_receipts: [],
          sessions: [],
          runtime_admissions: [runtime],
          agents_file: {},
          created_at: "",
          updated_at: "",
        }],
      });
    const update = (revision: string) => {
      if (surface === "Projects page") {
        live.waits.at(-1)!.resolve(changedTo(snapshot(revision)));
      } else {
        rerender(card());
      }
    };
    try {
      if (surface === "Projects page") {
        mount(<App />);
        await settle();
        live.reads[0].resolve(snapshot("1"));
      } else {
        mount(card());
      }
      await settle();
      check(
        document.body.textContent?.includes(
          "Previous probe needs correction",
        ) &&
          document.body.textContent.includes("Prepared contract: Functional qualification") &&
          document.body.textContent.includes("Recorded verification: Legacy denial diagnostic") &&
          reads === 1,
        "initial failure was not visible",
      );
      runtime = { ...admission("running"), failure_reason: null };
      update("2");
      await settle();
      check(
        reads === 2 &&
          !document.body.textContent?.includes(
            "Previous probe needs correction",
          ),
        `${surface}: new runtime evidence left the old failure displayed`,
      );
      update("3");
      await settle();
      check(
        reads === 2,
        "unchanged snapshot objects repeatedly requested preparations",
      );
      runtime = {
        ...runtime,
        probes: runtime.probes.map((probe) => ({ ...probe, qualification_contract: null })),
      };
      update("4");
      await settle();
      check(reads === 3 &&
        document.body.textContent?.includes("Recorded verification: Unknown qualification contract") &&
        document.body.textContent.includes("Prepared contract: Functional qualification"),
        `${surface}: a contract-only change retained an inferred legacy label`);
    } finally {
      unmount();
      globalThis.fetch = nativeFetch;
      liveEnvironment.transport = priorEnvironment.transport;
      liveEnvironment.scheduler = priorEnvironment.scheduler;
      localStorage.clear();
    }
  }
});

const findButton = (text: string) => {
  const button = [...document.querySelectorAll<HTMLButtonElement>("button")]
    .find((item) => item.textContent?.includes(text));
  if (!button) throw new Error(`button not found: ${text}`);
  return button;
};
const choiceFor = (text: string, within: ParentNode = document) => {
  const input = [...within.querySelectorAll("label")]
    .find((label) => label.textContent?.trim().startsWith(text))
    ?.querySelector<HTMLInputElement>("input");
  if (!input) throw new Error(`choice not found: ${text}`);
  return input;
};
const workflowCommands = (bodies: Record<string, unknown>[]) =>
  bodies.filter((body) => body.kind === "workflow")
    .map((body) => body.command as Record<string, unknown>);
const workflowResult = (body: Record<string, unknown>) =>
  new Response(JSON.stringify({
    result: {
      operation_id: (body.command as Record<string, unknown>).operation_id,
      entity_kind: "task",
      entity_id: "fixture",
      version: 8,
      state: "applied",
      detail: {},
    },
  }));
const singleAgentExecution: ProjectExecution = {
  project_id: "p1",
  default_family: "single_agent",
  default_version: 3,
  configurations: [{
    id: "cfg-1",
    revision: 2,
    content_hash: "config-hash",
    configuration: {
      guidance: [{ path: "AGENTS.md" }],
      testing_coverage: "moderate",
      documentation_policy: "Update the README when behavior changes.",
    },
    checks: [{
      id: "check-1",
      check_key: "unit",
      original_text: "Unit tests pass",
      command_kind: "exact_argv",
      executable: "deno",
      arguments: ["task", "test"],
      cwd: ".",
      timeout_seconds: 600,
    }],
    approved_at: "2026-10-01T00:00:00Z",
  }],
  profiles: [{
    id: "profile-1",
    display_name: "Writer",
    version: 2,
    current_revision: {
      id: "prof-rev-1",
      revision: 1,
      provider: "codex",
      model: "gpt-6.1-sol",
      effort: "high",
      instructions_hash: "instructions",
      policy_id: "single-agent-writer",
      policy_hash: "policy",
      adapter_hash: "adapter",
      authority: "workspace-write",
      session_contract: "retained",
      profile_hash: "profile",
      created_at: "2026-10-01T00:00:00Z",
    },
  }],
  admissions: [{
    id: "adm-1",
    profile_revision_id: "prof-rev-1",
    execution_config_revision_id: "cfg-1",
    state: "pending",
    state_reason: "Waiting for native qualification.",
    probe_task_id: null,
    activated_at: null,
    updated_at: "2026-10-02T00:00:00Z",
    probe_available: false,
    probe_unavailable_reason:
      "The Codex Single agent writer mode has not been qualified for this version.",
  }],
};
const singleAgentRun = (
  overrides: Partial<SingleAgentRun> = {},
): SingleAgentRun => ({
  attempt_id: "sa-attempt",
  definition_id: "single-agent-v1",
  definition_state: "pinned",
  profile_revision_id: "prof-rev-1",
  execution_config_revision_id: "cfg-1",
  parent_attempt_id: null,
  probe_admission_id: null,
  stage: "awaiting_human",
  stage_reason: "Waiting for you to accept the result or request changes.",
  selected_check_ids: [],
  checks: [],
  guidance_changes: [],
  guidance_change_hash: null,
  resume: null,
  result: {
    id: "result-1",
    state: "submitted",
    summary: "Implemented the change.",
    acceptance_rows: [{
      criterion: "works",
      status: "met",
      evidence: [{ kind: "source", detail: "src/lib.rs" }],
    }],
    snapshot_id: "snapshot-1",
    candidate_hash: "candidate-1",
    selected_check_revision: 1,
    created_at: "2026-10-10T00:00:00Z",
  },
  available_actions: ["accept_result", "request_rework"],
  integration_recorded: false,
  ...overrides,
});
const singleAgentTask = (
  run: SingleAgentRun,
  overrides: Partial<Task> = {},
): Task => ({
  ...task,
  id: "SA-1",
  title: "Single agent work",
  active_attempt: {
    id: run.attempt_id,
    phase: "awaiting_human",
    status: "running",
    base_revision: "abc",
  },
  workflow: {
    family: "single_agent",
    definition_id: "single-agent-v1",
    execution_config_revision_id: "cfg-1",
    profile_revision_id: "prof-rev-1",
    check_ids: [],
    selection_revision: 1,
    admission_state: "admitted",
    admission_reason: null,
    run,
  },
  ...overrides,
});

Deno.test("Recorded output decoding matches the service's named literal vectors", async () => {
  const { recordedOutputText } = await import("./cmuxRouting");
  const bytes = (value: number[] | string) =>
    encodedBytes(
      typeof value === "string"
        ? new TextEncoder().encode(value)
        : new Uint8Array(value),
    );
  const frame = (
    epoch: string,
    sequence: number,
    value: number[] | string,
  ) => ({
    epoch,
    sequence,
    captured_at: "2026-01-01T00:00:00Z",
    encoding: "base64" as const,
    data: bytes(value),
    gap: false,
  });
  const gap = (epoch: string, sequence: number, data: string) => ({
    epoch,
    sequence,
    captured_at: "2026-01-01T00:00:00Z",
    encoding: "utf8" as const,
    data,
    gap: true,
  });
  // The same names, frames and expected text as transcript.rs's
  // recorded_history_vectors, so both readers stay byte-for-byte equivalent.
  const vectors = [
    ["split_utf8", [
      frame("epoch-a", 1, [0xe2, 0x82]),
      frame("epoch-a", 2, [0xac, 0x21]),
    ], "€!"],
    ["split_csi_osc", [
      frame("epoch-a", 1, "red\x1b[3"),
      frame("epoch-a", 2, "1mtext\x1b]0;tit"),
      frame("epoch-a", 3, "le\x07done"),
    ], "redtextdone"],
    ["retention_gap", [
      frame("epoch-a", 1, [0xe2, 0x82]),
      gap("epoch-a", 2, "lost"),
      frame("epoch-a", 3, "after"),
    ], "�\n[recorded output gap at exact epoch epoch-a, frame 2]\nlostafter"],
    ["epoch_boundary", [
      frame("epoch-a", 1, "\x1b]0;unterminated"),
      frame("epoch-b", 1, "next\r\n"),
    ], "\n[recorded output changed at exact epoch epoch-b, frame 1]\nnext\n\n"],
  ] as const;
  for (const [name, frames, expected] of vectors) {
    const text = recordedOutputText({
      state: "recorded_output",
      message: "",
      retry_available: false,
      recorded_output: {
        frames: [...frames],
        next_sequence: 0,
        has_more: false,
      },
    });
    check(text === expected, `${name} decoded to ${JSON.stringify(text)}`);
  }
});

Deno.test("Stopped output reaches its final retained page, searches the full saved copy, and keeps pane identities exact", async () => {
  const { useSessionAccess } = await import("./components/SessionTree");
  const bodies: Record<string, unknown>[] = [];
  let viewed = 0;
  const pageFrame = (epoch: string, sequence: number, data: string) => ({
    epoch,
    sequence,
    captured_at: "2026-01-01T00:00:00Z",
    encoding: "utf8" as const,
    data,
    gap: false,
  });
  const paneView = (
    id: string,
    operation: string,
    state: "unknown" | "opened",
  ) => ({
    id,
    operation_id: operation,
    session_id: "hist-s",
    transcript_epoch: "epoch-a",
    role_generation_id: null,
    high_water_sequence: 3,
    export_hash: null,
    service_boot_id: "boot",
    workspace_id: null,
    surface_id: null,
    state,
    failure_reason: null,
    retry_allowed: false,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  });
  // The first page alone exceeds the old single 64 KiB view.
  const longLine = `${"x".repeat(70_000)}\n`;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      bodies.push(body);
      const result = body.kind === "history_page"
        ? body.session_id === "hist-x"
          ? {
            frames: [pageFrame("epoch-y", 1, "another invocation")],
            next_sequence: 1,
            has_more: false,
          }
          : body.after_sequence === 0
          ? {
            frames: [pageFrame("epoch-a", 1, longLine)],
            next_sequence: 1,
            has_more: true,
          }
          : {
            frames: [pageFrame("epoch-a", 2, "final retained line\n")],
            next_sequence: 2,
            has_more: false,
          }
        : body.kind === "history_pane_views"
        ? [paneView("view-unknown", "op-unknown", "unknown")]
        : body.kind === "history_export_text"
        ? {
          session_id: "hist-s",
          transcript_epoch: "epoch-a",
          export_hash: "export",
          high_water_sequence: 3,
          retention: {
            first_retained_sequence: 1,
            high_water_sequence: 3,
            gap_count: 0,
            complete: true,
          },
          text: "alpha\nbeta needle\ngamma needle\n",
        }
        : body.kind === "history_pane_open"
        ? {
          view: paneView("view-new", String(body.operation_id), "opened"),
          message: "History pane opened in cmux.",
        }
        : null;
      return new Response(JSON.stringify({ result }));
    }) as typeof fetch;
  const stopped = (id: string, epoch: string): Session => ({
    ...managerSession,
    id,
    role: "implementer",
    status: "exited",
    transcript_epoch: epoch,
  });
  function Card({ session }: { session: Session }) {
    const access = useSessionAccess([session], {
      onView: () => {
        viewed++;
        return Promise.resolve<CmuxViewOutcome>({
          state: "failed",
          message: "",
          retry_available: false,
        });
      },
      onSetKeyboardControl: () => {
        throw new Error("stopped output requested keyboard control");
      },
      onDiscard: () => {
        throw new Error("stopped output requested a terminal discard");
      },
      onChanged: noop,
    });
    return (
      <SessionTree
        sessions={[session]}
        access={access}
        setupProjectId={() => undefined}
        onOpenSetup={noop}
      />
    );
  }
  try {
    mount(<Card session={stopped("hist-s", "epoch-a")} />);
    click("View recorded output");
    await settle();
    check(
      document.body.textContent?.includes("More saved output is available"),
      "the first page did not offer the remaining output",
    );
    click("Load more output");
    await settle();
    const shown =
      document.querySelector(".session-history-text")?.textContent ?? "";
    const pages = bodies.filter((body) => body.kind === "history_page");
    check(
      shown.length > 70_000 && shown.endsWith("final retained line\n") &&
        pages.length === 2 && pages[1].after_sequence === 1 &&
        pages.every((page) => page.transcript_epoch === "epoch-a") &&
        document.body.textContent?.includes("It ends at frame 2"),
      "paging did not reach the final retained frame of the exact epoch",
    );
    const search = document.querySelector<HTMLFormElement>(
      ".session-history-search",
    )!;
    field("Search all saved output", "needle");
    act(() => {
      search.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
    });
    await settle();
    check(
      document.body.textContent?.includes(
        "2 matching lines for “needle” in the saved output through frame 3",
      ),
      "search did not cover the complete saved copy beyond the loaded pages",
    );
    check(
      document.body.textContent?.includes(
        "could not confirm whether an earlier history pane",
      ),
      "an unknown pane outcome was not shown",
    );
    click("Open another history pane");
    await settle();
    const open = bodies.find((body) => body.kind === "history_pane_open");
    check(
      open?.acknowledged_unknown_view_id === "view-unknown" &&
        typeof open.operation_id === "string" &&
        open.operation_id !== "op-unknown" &&
        document.body.textContent?.includes("History pane opened in cmux."),
      "a new pane did not acknowledge the exact unknown view with a new identity",
    );
    check(
      viewed === 0 &&
        !bodies.some((body) =>
          ["cmux_view", "cmux_set_keyboard_control"].includes(String(body.kind))
        ),
      "reading saved output used a live view or keyboard control",
    );

    mount(<Card session={stopped("hist-x", "epoch-x")} />);
    click("View recorded output");
    await settle();
    check(
      document.body.textContent?.includes(
        "different invocation than the one selected",
      ) &&
        !document.querySelector(".session-history-text")?.textContent?.includes(
          "another invocation",
        ),
      "a page from another invocation was shown under the selected one",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Roles holds agent settings, Activity keeps output, and the full plan window is topmost and read-only", async () => {
  const sent: string[] = [];
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (init?.method && init.method !== "GET") sent.push(String(input));
      return new Response("[]");
    }) as typeof fetch;
  const plan = [
    "# Plan",
    ...Array.from({ length: 150 }, (_, index) => `- Step ${index + 1}`),
  ]
    .join("\n");
  const planning: Task = {
    ...task,
    active_attempt: {
      id: "a1",
      phase: "awaiting_plan_approval",
      status: "running",
      base_revision: "abc",
      plan_hash: "plan-1",
      content_revision: "content-1",
      plan,
    },
  };
  let closed = 0;
  const detail = (value: Task, actions: ContinuationAction[] = []) => (
    <TaskDetail
      task={value}
      state={{ ...liveBase, tasks: [value], continuation_actions: actions }}
      onClose={() => closed++}
      onChanged={noop}
    />
  );
  try {
    mount(detail(planning));
    click("Roles");
    await settle();
    check(
      !!document.querySelector(".role-settings") &&
        !!document.querySelector(
          '[data-attention-target="role_settings:AJ-1:manager"]',
        ),
      "Roles did not show the agent settings",
    );
    click("Activity");
    check(
      !document.querySelector(".role-settings") &&
        document.body.textContent?.includes("Reports") &&
        document.body.textContent.includes("Task Activity"),
      "Activity still held agent settings or lost its records",
    );
    click("Overview");
    const opener = findButton("Open plan");
    act(() => {
      opener.focus();
      opener.click();
    });
    const viewer = document.querySelector(".plan-viewer");
    check(
      viewer?.textContent?.includes("Step 150") &&
        document.activeElement?.getAttribute("aria-label") === "Close plan" &&
        document.querySelector(".task-dialog")?.hasAttribute("inert") &&
        document.body.classList.contains("dialog-open"),
      "Open plan did not show the complete plan as the focused top window",
    );
    act(() => {
      document.activeElement!.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    check(
      !document.querySelector(".plan-viewer") &&
        !!document.querySelector(".task-dialog") &&
        closed === 0 && document.body.classList.contains("dialog-open") &&
        document.activeElement === opener &&
        !document.querySelector(".task-dialog")?.hasAttribute("inert"),
      "Escape did not close only the plan window and return focus to Open plan",
    );
    act(() => {
      opener.focus();
      opener.click();
    });
    rerender(detail({
      ...planning,
      active_attempt: {
        ...planning.active_attempt!,
        plan_hash: "plan-2",
        content_revision: "content-2",
        plan: "# Revised plan\n- New step",
      },
    }));
    check(
      !document.querySelector(".plan-viewer")?.textContent?.includes(
        "Step 150",
      ) &&
        document.body.textContent?.includes(
          "This plan changed after you opened it",
        ),
      "a changed plan kept showing the earlier text",
    );
    click("Show the current plan");
    const viewerText = () =>
      document.querySelector(".plan-viewer")?.textContent ?? "";
    check(
      viewerText().includes("New step") &&
        viewerText().includes("Opened for: Review the plan for “Existing”"),
      "the current plan could not be reopened under its current decision",
    );
    const closePlan = () =>
      act(() =>
        document.querySelector<HTMLButtonElement>('[aria-label="Close plan"]')!
          .click()
      );
    closePlan();

    // Phase-only changes: attempt, plan hash, text and content revision stay
    // identical, yet the decision the plan was opened for has ended.
    const inPhase = (phase: string): Task => ({
      ...planning,
      active_attempt: { ...planning.active_attempt!, phase },
    });
    const exactAuthorization: ContinuationAction = {
      kind: "authorize_implementation",
      enabled: true,
      reason: "The approved plan is waiting for your permission.",
      owner: "human",
      operation: "authorize_implementation",
      binding: { task_id: "AJ-1", attempt_id: "a1", plan_hash: "plan-1" },
    };
    rerender(detail(planning));
    act(() => {
      findButton("Open plan").focus();
      findButton("Open plan").click();
    });
    check(
      viewerText().includes("Opened for: Review the plan for “Existing”"),
      "the approval decision did not label its plan",
    );
    rerender(
      detail(inPhase("awaiting_implementation_authorization"), [
        exactAuthorization,
      ]),
    );
    check(
      viewerText().includes("Step 150") &&
        !viewerText().includes("Opened for") &&
        viewerText().includes("no longer waiting for you"),
      "approval → authorization kept the ended approval decision",
    );
    closePlan();
    check(
      document.activeElement?.textContent === "Open approved plan",
      `closing returned focus to ${document.activeElement?.textContent}`,
    );
    click("Open approved plan");
    check(
      viewerText().includes("Opened for: Allow file changes for “Existing”"),
      "the authorization decision did not label its plan",
    );
    rerender(detail(inPhase("implementation")));
    check(
      viewerText().includes("Step 150") &&
        !viewerText().includes("Opened for") &&
        viewerText().includes("no longer waiting for you"),
      "authorization → implementation kept the ended authorization decision",
    );
    closePlan();
    check(
      document.activeElement?.getAttribute("aria-label") ===
        "Close task details",
      "closing a plan whose decision panel disappeared did not return focus to the task",
    );
    check(
      sent.length === 0,
      "reading the plan or switching tabs sent a request",
    );
    unmount();
    check(
      !document.body.classList.contains("dialog-open"),
      "closing every dialog left the page locked",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("A Single agent run sends only the service's offered decisions with their exact bindings", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  let failNext = false;
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).includes("/content")) {
        return new Response(
          JSON.stringify({
            task_id: "SA-1",
            attempt_id: "sa-attempt",
            records: [],
            current_input: null,
          }),
        );
      }
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      bodies.push(body);
      if (failNext) {
        failNext = false;
        throw new TypeError("Connection lost");
      }
      return workflowResult(body);
    }) as typeof fetch;
  const commands = () => workflowCommands(bodies);
  const selectedCheck: SingleAgentCheck = {
    check_id: "check-1",
    check_key: "unit",
    original_text: "Unit tests pass",
    command_kind: "exact_argv",
    executable: "deno",
    arguments: ["task", "test"],
    shell_command: null,
    cwd: ".",
    exact_command_hash: "command-hash",
    scope_hash: "scope-hash",
    authorization: "missing",
    latest_run_id: null,
    latest_run_status: null,
    latest_run_passed: null,
  };
  try {
    const authorizationTask = singleAgentTask(
      singleAgentRun({
        stage: "needs_action",
        selected_check_ids: ["check-1"],
        checks: [selectedCheck],
        available_actions: ["authorize_check", "cancel"],
        resume: {
          session_id: "sa-session",
          transcript_epoch: "epoch-1",
          resume_count: 0,
          available: false,
          reason: "The result is waiting for its selected checks",
        },
      }),
      {
        attention: "needs_input",
        active_attempt: {
          id: "sa-attempt",
          phase: "awaiting_checks",
          status: "needs_input",
          base_revision: "abc",
        },
      },
    );
    mount(
      <TaskDetail
        task={authorizationTask}
        state={{ ...liveBase, tasks: [authorizationTask] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    await settle();
    check(
      !document.body.textContent?.includes("Accept result") &&
        document.body.textContent?.includes("deno task test") &&
        !document.getElementById("task-question-title") &&
        !document.body.textContent?.includes("Resume agent is not available"),
      "check authorization was presented as a question, premature acceptance or unavailable resume",
    );
    click("Allow once");
    await settle();
    const authorize = commands().at(-1);
    check(
      authorize?.kind === "authorize_check" &&
        authorize.check_id === "check-1" &&
        authorize.exact_command_hash === "command-hash" &&
        authorize.scope_hash === "scope-hash" &&
        authorize.decision === "authorized" &&
        authorize.lifetime === "once" && authorize.attempt_id === "sa-attempt",
      "check authorization lost its exact binding",
    );
    const passedCheck: SingleAgentCheck = {
      ...selectedCheck,
      latest_run_id: "check-run-1",
      latest_run_status: "finished",
      latest_run_passed: true,
    };
    const passedRun = singleAgentRun({
      selected_check_ids: ["check-1"],
      checks: [passedCheck],
      available_actions: ["accept_result", "authorize_check"],
    });
    const passed = singleAgentTask(passedRun);
    const reviewing = singleAgentTask(singleAgentRun({
      preset: "build_and_review", stage: "review_running", available_actions: [],
      review: {
        delivery_id: "delivery-1", state: "launched", reason: null, ordinal: 1,
        remaining_deliveries: 1, repair_used: false, verdict: null, summary: null,
        findings: [], candidate_hash: "candidate-1", result_binding_id: "result-1",
      },
    }));
    const beforeReview = commands().length;
    mount(<ReviewPanel task={reviewing} onChanged={noop} />);
    check(
      document.body.textContent?.includes("Independent review 1 of 2") &&
        !document.body.textContent.includes("Accept result") && commands().length === beforeReview,
      "independent review offered premature acceptance or sent an automatic command",
    );
    mount(<ReviewPanel task={passed} onChanged={noop} />);
    check(
      document.querySelector(".verification-row .badge")?.textContent ===
          "Passed" &&
        !document.body.textContent?.includes(
          "Waiting for your authorization",
        ) &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent?.trim() === "Allow once"
        ),
      "a consumed authorization hid the passing outcome or offered another authorization",
    );
    mount(
      <ReviewPanel
        task={singleAgentTask(singleAgentRun({
          stage: "needs_action",
          selected_check_ids: ["check-1"],
          checks: [{ ...passedCheck, latest_run_passed: false }],
          available_actions: ["authorize_check"],
        }))}
        onChanged={noop}
      />,
    );
    check(
      !findButton("Allow one more run").disabled,
      "a failed check lost its explicit retry authorization",
    );

    const guided = singleAgentTask(singleAgentRun({
      guidance_changes: [{
        path: "README.md",
        base_revision: "abc",
        approved_sha256: "a".repeat(64),
        candidate_sha256: "b".repeat(64),
      }],
      guidance_change_hash: "guidance-hash",
    }));
    mount(<ReviewPanel task={guided} onChanged={noop} />);
    check(
      findButton("Request changes").disabled &&
        document.body.textContent?.includes("README.md") &&
        document.body.textContent.includes("also accepts these changes"),
      "rework was enabled without feedback or a guidance change was hidden",
    );
    failNext = true;
    click("Accept result");
    await settle();
    const unknown = commands().at(-1);
    check(
      unknown?.kind === "accept_result" &&
        unknown.result_binding_id === "result-1" &&
        unknown.candidate_hash === "candidate-1" &&
        unknown.guidance_change_hash === "guidance-hash" &&
        unknown.expected_version === guided.version &&
        document.body.textContent?.includes("may already have been applied"),
      "acceptance lost its binding or hid the unknown outcome",
    );
    click("Accept result");
    await settle();
    check(
      commands().length === 3 &&
        commands()[2].operation_id === unknown?.operation_id,
      "an identical retry after an unknown outcome changed its identity",
    );

    localStorage.clear();
    mount(<ReviewPanel task={guided} onChanged={noop} />);
    failNext = true;
    click("Accept result");
    await settle();
    const before = commands().length;
    const held = commands().at(-1);
    rerender(
      <ReviewPanel
        task={{ ...guided, version: guided.version + 1 }}
        onChanged={noop}
      />,
    );
    click("Accept result");
    await settle();
    check(
      commands().length === before &&
        document.body.textContent?.includes("the page has changed since"),
      "a changed request after an unknown outcome was sent silently",
    );
    click("Accept result");
    await settle();
    check(
      commands().length === before + 1 &&
        commands().at(-1)?.operation_id !== held?.operation_id &&
        commands().at(-1)?.expected_version === guided.version + 1,
      "the reviewed changed request was not sent as a new current request",
    );

    mount(
      <ReviewPanel task={singleAgentTask(singleAgentRun())} onChanged={noop} />,
    );
    field("Changes to request", "Handle empty input");
    click("Request changes");
    await settle();
    const rework = commands().at(-1);
    check(
      rework?.kind === "request_rework" &&
        rework.feedback === "Handle empty input" &&
        rework.result_binding_id === "result-1" &&
        rework.candidate_hash === "candidate-1",
      "request changes lost its exact result binding",
    );

    mount(
      <ReviewPanel
        task={singleAgentTask(singleAgentRun({ available_actions: [] }))}
        onChanged={noop}
      />,
    );
    check(
      ![...document.querySelectorAll("button")].some((button) =>
        button.textContent === "Accept result" ||
        button.textContent === "Request changes"
      ) && document.body.textContent?.includes("does not offer Accept result"),
      "a decision the service did not offer was shown",
    );
    const completed = singleAgentTask({
      ...passedRun,
      stage: "accepted",
      available_actions: [],
      result: passedRun.result && { ...passedRun.result, state: "accepted" },
    }, {
      lifecycle: "done",
      attention: "none",
      active_attempt: {
        id: "sa-attempt",
        phase: "awaiting_human",
        status: "done",
        base_revision: "abc",
        accepted_snapshot_id: "snapshot-1",
      },
      snapshots: [{
        id: "snapshot-1",
        attempt_id: "sa-attempt",
        kind: "candidate",
        manifest_hash: "candidate-1",
        complete: true,
        created_at: "2026-10-12T00:00:00Z",
        manifest: {
          total_entries: 103,
          entries: [
            { path: "AGENTS.md", kind: "file", mode: 33188, deleted: false },
            { path: "label.py", kind: "file", mode: 33188, deleted: false },
            { path: "obsolete.py", kind: "file", mode: 33188, deleted: true },
          ],
        },
      }],
    });
    mount(
      <TaskDetail
        task={completed}
        state={{ ...liveBase, tasks: [completed] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".verification-summary")?.textContent?.includes(
        "1 of 1 selected checks passed",
      ) &&
        !document.querySelector(".verification-summary")?.textContent?.includes(
          "before you can accept",
        ) &&
        ![...document.querySelectorAll("button")].some((button) =>
          ["Accept result", "Allow once", "Resume agent"].includes(
            button.textContent?.trim() ?? "",
          )
        ),
      "completed verification regressed or offered a new execution or decision",
    );
    click("Changes");
    const inventory = document.querySelector(
      '[aria-labelledby="changes-title"]',
    );
    check(
      inventory?.textContent?.includes("Files in the saved result") &&
        inventory.textContent.includes("includes unchanged files") &&
        inventory.textContent.includes("Showing the first 3 of 103 files") &&
        inventory.querySelector(".file-changes li code")?.textContent ===
          "AGENTS.md" &&
        inventory.querySelector(".file-changes li .badge")?.textContent ===
          "Present" &&
        inventory.querySelector(".file-changes li:last-child code")
            ?.textContent === "obsolete.py" &&
        inventory.querySelector(".file-changes li:last-child .badge")
            ?.textContent === "Deleted",
      "the saved inventory called unchanged guidance a change, hid deletions or implied full coverage",
    );
    const cancelled = singleAgentTask({
      ...passedRun,
      stage: "blocked",
      checks: [],
      available_actions: [],
      result: passedRun.result &&
        { ...passedRun.result, state: "awaiting_checks" },
    }, {
      lifecycle: "cancelled",
      attention: "none",
      active_attempt: {
        id: "sa-attempt",
        phase: "awaiting_checks",
        status: "cancelled",
        base_revision: "abc",
      },
    });
    mount(
      <TaskDetail
        task={cancelled}
        state={{ ...liveBase, tasks: [cancelled] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".verification-summary")?.textContent?.includes(
        "outcomes are unavailable",
      ) &&
        document.querySelector(".verification-summary")?.textContent?.includes(
          "run was cancelled",
        ) &&
        !document.querySelector(".verification-summary")?.textContent?.includes(
          "before you can accept",
        ),
      "cancelled verification inferred a pass or instructed the user to accept",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Board and task detail show the same Single agent stage and reason", () => {
  const working = singleAgentTask(singleAgentRun({
    stage: "result_submitted_waiting_for_stop",
    stage_reason:
      "The agent submitted its result; waiting for its processes to stop before capturing the worktree.",
    result: null,
    available_actions: [],
  }));
  try {
    mount(
      <TaskBoard
        tasks={[working]}
        projects={[initialized]}
        onOpen={noop}
        onEdit={noop}
        onChanged={noop}
      />,
    );
    const boardBadge = document.querySelector(".task-card .status-badge")
      ?.textContent;
    mount(
      <TaskDetail
        task={working}
        state={{ ...liveBase, tasks: [working] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      boardBadge === "Result submitted" &&
        document.querySelector(".task-dialog-title-row .status-badge")
            ?.textContent === boardBadge &&
        document.getElementById("task-dialog-status")?.textContent ===
          working.workflow?.run?.stage_reason &&
        document.querySelector('.phase-progress [aria-current="step"] span:last-child')
          ?.textContent?.startsWith("Result"),
      "board and detail disagreed on the Single agent stage",
    );
    const draft: Task = {
      ...working,
      lifecycle: "backlog",
      active_attempt: undefined,
      workflow: {
        ...working.workflow!,
        admission_state: "draft",
        check_ids: ["draft-check"],
        run: null,
      },
    };
    mount(
      <TaskDetail
        task={draft}
        state={{ ...liveBase, tasks: [draft] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".verification-summary")?.textContent?.includes(
        "1 check is selected for this draft",
      ) &&
        document.querySelector(".verification-summary")?.textContent?.includes(
          "Not run yet",
        ) &&
        !document.querySelector(".verification-summary")?.textContent?.includes(
          "No checks are selected",
        ),
      "the draft's selected check was presented as absent or completed",
    );
    const queued = { ...draft, lifecycle: "ready" };
    mount(
      <TaskDetail
        task={queued}
        state={{ ...liveBase, tasks: [queued] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".verification-summary")?.textContent?.includes(
        "selected for this queued task",
      ) &&
        document.querySelector(".verification-summary")?.textContent?.includes(
          "Not run yet",
        ),
      "a Ready task's selection was presented as a draft or completed run",
    );
    const frozen = {
      ...draft,
      lifecycle: "in_progress",
      workflow: {
        ...draft.workflow!,
        run: singleAgentRun({ selected_check_ids: [], checks: [] }),
      },
    };
    mount(
      <TaskDetail
        task={frozen}
        state={{ ...liveBase, tasks: [frozen] }}
        onClose={noop}
        onChanged={noop}
      />,
    );
    check(
      document.querySelector(".verification-summary")?.textContent?.includes(
        "No checks are selected for this run",
      ),
      "a run used the draft selection instead of its frozen checks",
    );
  } finally {
    unmount();
  }
});

Deno.test("New tasks follow the project default workflow, and draft choices bind their exact version", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  let saved = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (!init?.body) return new Response("[]");
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      bodies.push(body);
      return body.kind === "workflow" ? workflowResult(body) : new Response(
        JSON.stringify({ result: { entity_id: "AJ-9", version: 1 } }),
      );
    }) as typeof fetch;
  try {
    mount(
      <TaskForm
        projects={[initialized]}
        selectedProjectId="p1"
        onSaved={() => saved++}
        onClose={noop}
        workflowExecution={[singleAgentExecution]}
      />,
    );
    check(
      choiceFor("Single agent · choose a preset").checked &&
        !document.body.textContent?.includes("Create and queue task"),
      "the project default was not preselected or a Single agent Ready create was offered",
    );
    field("Title", "Write the guide");
    change(findSelect("Agent profile"), "prof-rev-1");
    act(() => choiceFor("Unit tests pass").click());
    click("Save draft");
    await settle();
    const created = workflowCommands(bodies).at(-1);
    check(
      created?.kind === "create_task" && created.title === "Write the guide" &&
        JSON.stringify(created.selection) === JSON.stringify({
            family: "single_agent",
            execution_config_revision_id: "cfg-1",
            profile_revision_id: "prof-rev-1",
            check_ids: ["check-1"],
          }) &&
        !("ready" in created) && saved === 1,
      "the Single agent create did not bind its exact selection",
    );

    localStorage.clear();
    mount(
      <TaskForm
        projects={[initialized]}
        selectedProjectId="p1"
        onSaved={noop}
        onClose={noop}
        workflowExecution={[{
          ...singleAgentExecution,
          default_family: "trip",
        }]}
      />,
    );
    check(
      choiceFor("TRIP · separate planning").checked &&
        document.body.textContent?.includes("Create and queue task") &&
        document.body.textContent.includes("Role overrides"),
      "a TRIP default lost the TRIP create path",
    );

    const ready: Task = {
      ...task,
      lifecycle: "ready",
      active_attempt: undefined,
    };
    mount(
      <RoleSettings
        task={ready}
        project={initialized}
        sessions={[]}
        execution={singleAgentExecution}
        tasks={[ready]}
        onChanged={noop}
      />,
    );
    await settle();
    act(() => choiceFor("Single agent · choose a preset").click());
    change(findSelect("Agent profile"), "prof-rev-1");
    check(
      document.body.textContent?.includes(
        "moves this Ready task back to the drafts",
      ),
      "changing a Ready task's workflow did not warn about admission",
    );
    click("Save workflow choice");
    await settle();
    const selected = workflowCommands(bodies).at(-1);
    check(
      selected?.kind === "set_task_workflow" && selected.task_id === ready.id &&
        selected.expected_version === ready.version &&
        JSON.stringify(selected.selection) === JSON.stringify({
            workspace_mode: "isolated_worktree",
            family: "single_agent",
            execution_config_revision_id: "cfg-1",
            profile_revision_id: "prof-rev-1",
            check_ids: [],
          }),
      "the workflow choice lost its exact task version or selection",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Main checkout creation and edits persist explicit mode without migrating legacy tasks", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  let loseWorkspaceResponse = false;
  let saved = 0;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    const body = JSON.parse(String(init.body)) as Record<string, unknown>;
    bodies.push(body);
    if (loseWorkspaceResponse && (body.command as Record<string, unknown>)?.kind === "set_task_workflow") {
      loseWorkspaceResponse = false;
      throw new TypeError("Connection lost");
    }
    return body.kind === "workflow" ? workflowResult(body) :
      new Response(JSON.stringify({ result: { state: "updated" } }));
  }) as typeof fetch;
  try {
    for (const family of ["trip", "single_agent"] as const) {
      mount(<TaskForm projects={[initialized]} selectedProjectId="p1"
        workflowExecution={[{ ...singleAgentExecution, default_family: family }]}
        onSaved={noop} onClose={noop} />);
      check(choiceFor("Isolated worktree").checked, "a new task silently selected Main");
      act(() => choiceFor("Main checkout").click());
      field("Title", `Main ${family}`);
      if (family === "single_agent") change(findSelect("Agent profile"), "prof-rev-1");
      check(!document.body.textContent?.includes("Create and queue task"),
        "Main creation bypassed checkout consent");
      click("Save draft");
      await settle();
      const created = workflowCommands(bodies).at(-1);
      check(created?.kind === "create_task" &&
        (created.selection as Record<string, unknown>).family === family &&
        (created.selection as Record<string, unknown>).workspace_mode === "main_checkout" &&
        !("ready" in created), "Main draft lost its workflow or workspace mode");
      localStorage.removeItem("agenticjira.new-task");
    }

    const legacy: Task = { ...singleAgentTask(singleAgentRun()), lifecycle: "ready", active_attempt: undefined };
    mount(<TaskForm projects={[initialized]} editing={legacy}
      workflowExecution={[singleAgentExecution]} onSaved={() => saved++} onClose={noop} />);
    check(choiceFor("Isolated worktree").checked, "editing a legacy task migrated its mode");
    act(() => choiceFor("Main checkout").click());
    check(findButton("Save changes").disabled, "task fields saved an unsaved workspace choice");
    loseWorkspaceResponse = true;
    click("Save workspace mode only");
    await settle();
    const unknown = workflowCommands(bodies).at(-1);
    check(saved === 0 && choiceFor("Main checkout").checked &&
      document.body.textContent?.includes("may already have been applied"),
      "an unknown workspace save closed the form or discarded its request");
    click("Save workspace mode only");
    await settle();
    const changed = workflowCommands(bodies).at(-1);
    check(changed?.kind === "set_task_workflow" && changed.task_id === legacy.id &&
      saved === 1 && JSON.stringify(changed) === JSON.stringify(unknown) &&
      changed.expected_version === legacy.version &&
      JSON.stringify(changed.selection) === JSON.stringify({
        family: "single_agent", workspace_mode: "main_checkout",
        execution_config_revision_id: "cfg-1", profile_revision_id: "prof-rev-1", check_ids: [],
      }) && !bodies.some((body) => body.kind === "update_task"),
      "workspace editing changed task fields or lost the existing Single agent selection");

    const main: Task = { ...legacy, version: legacy.version + 1,
      workflow: { ...legacy.workflow!, workspace_mode: "main_checkout" } };
    mount(<TaskForm projects={[initialized]} editing={main} workflowExecution={[singleAgentExecution]}
      onSaved={noop} onClose={noop} />);
    field("Title", "Revised task text");
    click("Save changes");
    await settle();
    check(bodies.at(-1)?.kind === "update_task" &&
      bodies.at(-1)?.expected_version === main.version &&
      !("selection" in bodies.at(-1)!) &&
      choiceFor("Main checkout").checked, "text editing silently changed the persisted workspace mode");

    mount(<RoleSettings task={main} project={initialized} sessions={[]}
      execution={singleAgentExecution} tasks={[main]} onChanged={noop} />);
    act(() => choiceFor("TRIP · separate planning").click());
    click("Save workflow choice");
    await settle();
    const rolesChange = workflowCommands(bodies).at(-1);
    check(rolesChange?.kind === "set_task_workflow" &&
      rolesChange.expected_version === main.version &&
      JSON.stringify(rolesChange.selection) === JSON.stringify({ workspace_mode: "main_checkout", family: "trip" }),
      "editing Roles silently reset Main to an isolated worktree");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Main checkout consent binds current scope and verification routes both workflows", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    const body = JSON.parse(String(init.body)) as Record<string, unknown>;
    bodies.push(body);
    return body.kind === "workflow" ? workflowResult(body) :
      new Response(JSON.stringify({ result: { state: "ready" } }));
  }) as typeof fetch;
  try {
    for (const family of ["trip", "single_agent"] as const) {
      const workflow = singleAgentTask(singleAgentRun()).workflow!;
      const pinnedProfile = singleAgentExecution.profiles[0].current_revision!;
      const revisedExecution: ProjectExecution = {
        ...singleAgentExecution,
        profiles: [{ ...singleAgentExecution.profiles[0], version: 3,
          current_revision: { ...pinnedProfile, id: "prof-rev-2", revision: 2,
            provider: "claude", model: "claude-new-fixture", effort: "max" } }],
      };
      const scope = { task_id: `main-${family}`, project_id: "p1",
        checkout_root: "/canonical/selected-checkout", repository_identity: "/physical/repo.git",
        workspace_mode: "main_checkout" as const, selection_revision: 2,
        selection_hash: "selection", writer_policy_hash: "writer", configuration_hash: "configuration",
        scope_hash: "scope-1" };
      const draft: Task = { ...task, id: scope.task_id, lifecycle: "backlog", active_attempt: undefined,
        role_settings: [{ id: "impl-settings", role: "implementer", revision: 1,
          config: { provider: "codex", model: "gpt-6.1-sol", effort: "high" } },
          { id: "manager-settings", role: "manager", revision: 1,
            config: { provider: "claude", model: "claude-opus-5-5", effort: "medium" } }],
        workflow: { ...workflow, family, run: null, workspace_mode: "main_checkout",
          selected_profile_revision: family === "single_agent"
            ? { id: pinnedProfile.id, provider: pinnedProfile.provider, model: pinnedProfile.model, effort: pinnedProfile.effort }
            : null,
          checkout_scope: scope, checkout_authorized: false } };
      const view = (subject: Task, controls: AppState["controls"] = [], sessions: Session[] = []) =>
        <WorkflowControls task={subject} project={initialized} execution={revisedExecution}
          controls={controls} sessions={sessions} onChanged={noop} />;
      mount(view({ ...draft, workflow: { ...draft.workflow!, checkout_scope: null } }));
      check(findButton("Queue task").disabled &&
        ![...document.querySelectorAll("label")].some((label) => label.textContent?.includes("Allow the agent to edit this project folder")),
        "the UI constructed consent from the project's display path without a backend scope");
      mount(view(draft));
      check(findButton("Queue task").disabled &&
        document.body.textContent?.includes(scope.checkout_root) &&
        document.body.textContent.includes("uncommitted work") &&
        document.body.textContent.includes("Ignored files are outside snapshots") &&
        document.body.textContent.includes("external editors are not locked"),
        "Main access or snapshot limits were hidden before consent");
      act(() => choiceFor("Allow the agent to edit this project folder").click());
      check(!findButton("Queue task").disabled, "current scope consent did not enable Queue task");
      const moved: Task = { ...draft,
        workflow: { ...draft.workflow!, checkout_scope: { ...scope, checkout_root: "/canonical/other", scope_hash: "scope-2" } } };
      rerender(view(moved));
      check(findButton("Queue task").disabled && !choiceFor("Allow the agent to edit this project folder").checked,
        "changed checkout scope reused earlier consent");
      act(() => choiceFor("Allow the agent to edit this project folder").click());
      const changed: Task = { ...moved, version: moved.version + 1 };
      rerender(view(changed));
      check(findButton("Queue task").disabled && !choiceFor("Allow the agent to edit this project folder").checked,
        "a changed task version reused earlier consent");
      act(() => choiceFor("Allow the agent to edit this project folder").click());
      click("Queue task");
      await settle();
      const readyRequest = bodies.at(-1);
      check(readyRequest?.kind === "make_ready" && readyRequest.task_id === changed.id &&
        readyRequest.expected_version === changed.version &&
        JSON.stringify(readyRequest.checkout_authorization) === JSON.stringify({ scope_hash: "scope-2" }),
        "Queue task constructed authority instead of sending the backend's exact current scope");

      const ready: Task = { ...changed, lifecycle: "ready",
        workflow: { ...changed.workflow!, checkout_authorized: true } };
      let currentReady = ready;
      rerender(view(ready));
      check(!findButton("Verify Main checkout access").disabled &&
        document.body.textContent?.includes("codex · gpt-6.1-sol · high") &&
        !document.body.textContent.includes("claude-new-fixture"),
        "verification lost the pinned profile or substituted the project's newer revision");
      if (family === "single_agent") {
        for (const selected_profile_revision of [null, revisedExecution.profiles[0].current_revision]) {
          rerender(view({ ...ready, workflow: { ...ready.workflow!, selected_profile_revision } }));
          check(findButton("Verify Main checkout access").disabled,
            "missing or mismatched selected-profile facts enabled verification");
        }
        rerender(view(ready));
      }
      click("Verify Main checkout access");
      await settle();
      const verification = workflowCommands(bodies).at(-1);
      check(verification?.kind === "verify_main_checkout" && verification.task_id === ready.id &&
        verification.expected_version === ready.version &&
        (family === "trip" ? verification.role === "implementer" : !("role" in verification)) &&
        !workflowCommands(bodies).some((request) => request.kind === "set_task_workflow" && request.task_id === ready.id),
        "verification used a new endpoint, omitted the exact version or confused actor authority");
      rerender(view({ ...ready, active_attempt: task.active_attempt }, [{
        id: "main-control", attempt_id: "a1", kind: "main_checkout_verify",
        state: "awaiting_native_evidence", payload: { task_id: ready.id,
          ...(family === "trip" ? { qualification_contract: "functional-v2" } : {}) },
        updated_at: "2026-10-14T00:00:00Z",
      }]));
      check(findButton("Verify Main checkout access").disabled &&
        document.body.textContent?.includes(family === "trip"
          ? "Waiting for publication of correlated functional evidence"
          : "Waiting for reviewed native permission evidence") &&
        (family !== "trip" || document.body.textContent.includes("does not attest OS confinement")),
        "waiting evidence offered a duplicate verification or fabricated proof");
      if (family === "trip") {
        rerender(view(ready, [{ id: "main-control", attempt_id: "a1", kind: "main_checkout_verify",
          state: "finished", payload: { task_id: ready.id }, updated_at: "2026-10-14T00:01:00Z" }]));
        change(findSelect("Role to verify"), "manager");
        check(!findButton("Verify Main checkout access").disabled &&
          document.body.textContent?.includes("claude · claude-opus-5-5 · medium"),
          "a finished writing-role check blocked the selected read-only role");
        click("Verify Main checkout access");
        await settle();
        check(workflowCommands(bodies).at(-1)?.role === "manager",
          "read-only verification changed the selected actor");
        const earlierVerification = workflowCommands(bodies).at(-1)!;
        const refreshed: Task = { ...ready, version: ready.version + 1, active_attempt: task.active_attempt };
        const failedControl: AppState["controls"][number] = {
          id: "failed-main-control", attempt_id: "a1", kind: "main_checkout_verify",
          state: "failed", payload: { task_id: ready.id }, updated_at: "2026-10-14T00:02:00Z",
        };
        const failedSession: Session = { ...managerSession, task_id: ready.id, attempt_id: "a1",
          status: "launch_failed", generation_status: "launch_failed", process_group_quiescent: 0 };
        const beforeRefresh = bodies.length;
        for (const process_group_quiescent of [0, undefined]) {
          rerender(view(refreshed, [failedControl], [{ ...failedSession, process_group_quiescent }]));
          check(!findButton("Verify Main checkout access").disabled && bodies.length === beforeRefresh,
            "a recorded launch failure blocked explicit verification or retried automatically");
        }
        click("Verify Main checkout access");
        await settle();
        const retry = workflowCommands(bodies).at(-1);
        check(bodies.length === beforeRefresh + 1 && retry?.kind === "verify_main_checkout" &&
          retry.task_id === refreshed.id && retry.expected_version === refreshed.version &&
          retry.role === "manager" && retry.operation_id !== earlierVerification.operation_id,
          "the explicit retry lost the refreshed version, actor or new request identity");
        for (const status of ["reserved", "running", "stopping", "recovery_required", "exited"] as const) {
          rerender(view(refreshed, [failedControl], [{ ...failedSession, status,
            generation_status: status === "reserved" ? "launch_reserved" : status,
            process_group_quiescent: status === "exited" ? 0 : true }]));
          check(findButton("Verify Main checkout access").disabled,
            `verification ignored an unsettled current-attempt session: ${status}`);
        }
        rerender(view(refreshed, [failedControl], [{ ...failedSession, status: "exited", generation_status: "exited", process_group_quiescent: undefined }]));
        check(findButton("Verify Main checkout access").disabled,
          "an exited session without proven quiescence enabled verification");
        rerender(view(refreshed, [failedControl], [{ ...failedSession, status: "exited", generation_status: "exited", process_group_quiescent: true }]));
        check(!findButton("Verify Main checkout access").disabled,
          "proven current-attempt quiescence blocked verification");
        rerender(view(refreshed, [failedControl], [{ ...failedSession, attempt_id: "older-attempt", status: "running", generation_status: "running" }]));
        check(!findButton("Verify Main checkout access").disabled,
          "a different attempt's historical session blocked current verification");
        currentReady = refreshed;
      }
      rerender(view({ ...currentReady, lifecycle: "in_progress", active_attempt: task.active_attempt }));
      click("Continue");
      await settle();
      check(bodies.at(-1)?.kind === "control" && bodies.at(-1)?.action === "continue" &&
        !("checkout_authorization" in bodies.at(-1)!),
        "ordinary continuation required new consent or replayed verification");
      rerender(view({ ...currentReady, active_attempt: undefined,
        workflow: { ...currentReady.workflow!, checkout_authorized: false } }));
      check(findButton("Verify Main checkout access").disabled,
        "scope drift kept verification authorized");
      click("Return to draft to authorize checkout");
      await settle();
      const readmission = workflowCommands(bodies).at(-1);
      check(readmission?.kind === "set_task_workflow" && readmission.expected_version === currentReady.version &&
        (readmission.selection as Record<string, unknown>).workspace_mode === "main_checkout" &&
        (readmission.selection as Record<string, unknown>).family === family,
        "readmission silently changed workflow or workspace mode");
    }
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Main verification evidence wait stops through one pause request and refresh never retries", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let refreshes = 0;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return new Response(JSON.stringify({ result: { state: "control_requested" } }));
  }) as typeof fetch;
  const waiting: Task = {
    ...task, version: 7, attention: "needs_input",
    active_attempt: { ...task.active_attempt!, phase: "planning", status: "needs_input" },
    role_settings: [{ id: "main-impl", role: "implementer", revision: 1,
      config: { provider: "codex", model: "gpt-6.1-sol", effort: "xhigh" } }],
    workflow: { ...singleAgentTask(singleAgentRun()).workflow!, family: "trip", run: null,
      workspace_mode: "main_checkout", checkout_authorized: true,
      checkout_scope: { task_id: task.id, project_id: task.project_id,
        checkout_root: "/canonical/checkout", repository_identity: "/physical/repo.git",
        workspace_mode: "main_checkout", selection_revision: 2, selection_hash: "selection",
        writer_policy_hash: "writer", configuration_hash: "configuration", scope_hash: "scope" } },
  };
  const evidence: AppState["controls"][number] = {
    id: "awaiting-main-evidence", attempt_id: "a1", kind: "main_checkout_verify",
    state: "awaiting_native_evidence", payload: { task_id: task.id, actor: "manager" },
    updated_at: "2026-10-14T00:01:00Z",
  };
  const older = { ...evidence, id: "older-main-stop", state: "cancelled",
    updated_at: "2026-10-14T00:00:00Z" };
  const view = (subject: Task, controls: AppState["controls"], allowed_controls = ["pause_now", "continue"]) => {
    const decision: DecisionExplanation = {
      decision_schema: 1, reason_code: "workflow.awaiting_native_evidence", disposition: "waiting",
      subject: { task_id: subject.id }, observed_revision: { task_version: subject.version },
      primary_blocker: null, prerequisites: [],
      ownership: { owner: "human", state: "recorded_task_status",
        binding: { task_id: subject.id, expected_task_version: subject.version } },
      next_action: { operation: "pause_now", enabled: allowed_controls.includes("pause_now"),
        owner: "human", binding: { task_id: subject.id, expected_task_version: subject.version } },
      control_policy: { allowed_controls },
    };
    return <WorkflowControls task={subject} project={initialized} controls={controls}
      decision={decision} onChanged={() => refreshes++} />;
  };
  try {
    mount(view(waiting, [evidence, older]));
    check(document.body.textContent?.includes("refused or missing observations cannot count as proof") &&
      !document.body.textContent.includes("Stopped without proof"),
      "cancelled history masked current evidence waiting or granted proof from completion");
    check(findButton("Continue").disabled && findButton("Verify Main checkout access").disabled,
      "evidence waiting enabled ordinary continuation or duplicate verification");
    check([...document.querySelectorAll("button")].filter((button) =>
      button.textContent?.trim() === "Stop verification and keep task paused").length === 1 &&
      ![...document.querySelectorAll("button")].some((button) => button.textContent?.trim() === "Pause now"),
      "the evidence stop duplicated the ordinary pause control");
    rerender(view(waiting, [evidence, older], []));
    check(![...document.querySelectorAll("button")].some((button) =>
      button.textContent?.trim() === "Stop verification and keep task paused"),
      "the UI offered a pause absent from current action authority");
    rerender(view(waiting, [evidence, older]));
    click("Stop verification and keep task paused");
    await settle();
    check(requests.length === 1 && refreshes === 1 && requests[0].kind === "control" &&
      requests[0].action === "pause_now" && requests[0].task_id === waiting.id &&
      requests[0].expected_version === waiting.version && typeof requests[0].operation_id === "string" &&
      JSON.stringify(requests[0].payload) === JSON.stringify({ verification_control_id: evidence.id }),
      "stopping evidence wait lost its exact version, control binding or one-request semantics");
    rerender(view({ ...waiting, version: 8, attention: "pause_requested" }, [older, evidence], []));
    check(!document.body.textContent?.includes("Stopped without proof"),
      "a queued pause was presented as recorded diagnostic cancellation");
    const stopped = { ...evidence, state: "cancelled", updated_at: "2026-10-14T00:02:00Z" };
    const paused: Task = { ...waiting, version: 9, attention: "paused",
      active_attempt: { ...waiting.active_attempt!, status: "held" } };
    for (let refresh = 0; refresh < 3; refresh++) {
      rerender(view(paused, [older, stopped]));
      check(document.body.textContent?.includes("Stopped without proof") &&
        document.body.textContent.includes("Ordinary work still requires current proof for this actor") &&
        document.body.textContent.includes("Manager verification did not establish Main checkout access") &&
        !findButton("Continue").disabled &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent?.trim() === "Stop verification and keep task paused"),
        "recorded cancellation lost its no-proof status or remained an active diagnostic");
    }
    const newer = { ...evidence, id: "new-main-verification", state: "native_requested",
      updated_at: "2026-10-14T00:03:00Z" };
    rerender(view(paused, [older, stopped, newer]));
    check(!document.body.textContent?.includes("Stopped without proof") &&
      document.body.textContent?.includes("Verification is in progress") &&
      findButton("Verify Main checkout access").disabled,
      "an older cancellation masked a newer active verification");
    for (let refresh = 0; refresh < 3; refresh++) {
      rerender(view(paused, []));
      check(!document.body.textContent?.includes("Stopped without proof") &&
        !document.body.textContent?.includes("Verification is in progress") &&
        !findButton("Continue").disabled && requests.length === 1,
        "the finished verification projection resurrected cancellation, fenced ordinary controls or retried on refresh");
    }
    rerender(view(paused, [{ ...stopped, attempt_id: "previous-attempt" }]));
    check(!document.body.textContent?.includes("Stopped without proof") && requests.length === 1,
      "historical attempt cancellation leaked into current status or refresh retried a request");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Project Single agent settings show the service's probe blocker and send exact default and admission commands", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  let loseNextResponse = false;
  let refuseNextRequest = false;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (!init?.body) return new Response("[]");
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      bodies.push(body);
      if (loseNextResponse) {
        loseNextResponse = false;
        throw new TypeError("Connection lost");
      }
      if (refuseNextRequest) {
        refuseNextRequest = false;
        return new Response(
          JSON.stringify({ error: "browser session required" }),
          { status: 401 },
        );
      }
      const command = body.command as Record<string, unknown> | undefined;
      if (
        command?.kind === "save_agent_profile" && command.profile_id === null
      ) {
        return new Response(JSON.stringify({
          result: {
            operation_id: command.operation_id,
            entity_kind: "agent_profile",
            entity_id: "profile-new",
            version: 1,
            state: "created",
            detail: {},
          },
        }));
      }
      return workflowResult(body);
    }) as typeof fetch;
  const settings = (execution: ProjectExecution, tasks: Task[] = []) => (
    <ProjectSettings
      project={initialized}
      execution={execution}
      tasks={tasks}
      onChanged={noop}
    />
  );
  try {
    for (const preset of ["repository_research", "build_and_review"] as const) {
      const historicalDefault = { ...singleAgentExecution, default_preset: preset };
      mount(settings(historicalDefault));
      let taskType = document.querySelector<HTMLSelectElement>(".workflow-default select")!;
      check(
        taskType.value === preset && taskType.selectedOptions[0].disabled &&
          taskType.selectedOptions[0].textContent?.includes("historical, retired") &&
          [...taskType.options].filter((option) => !option.disabled).map((option) => option.value).join() === "single_agent" &&
          document.body.textContent?.includes("This saved default is retired and kept as history"),
        "a saved retired default was converted, hidden, or offered as a selectable choice",
      );
      act(() => choiceFor("TRIP", document.querySelector(".workflow-default")!).click());
      act(() => choiceFor("Single agent", document.querySelector(".workflow-default")!).click());
      taskType = document.querySelector<HTMLSelectElement>(".workflow-default select")!;
      const save = findButton("Save default workflow");
      check(save.disabled && taskType.value === preset, "switching families silently replaced retired history");
      const beforeRefusedSave = workflowCommands(bodies).length;
      act(() => save.click());
      await settle();
      check(workflowCommands(bodies).length === beforeRefusedSave, "stale retired default reached the service through Save");
      change(taskType, "single_agent");
      click("Save default workflow");
      await settle();
      const writerDefault = workflowCommands(bodies).at(-1);
      check(
        workflowCommands(bodies).length === beforeRefusedSave + 1 &&
          writerDefault?.kind === "set_project_workflow_default" &&
          writerDefault.family === "single_agent" && writerDefault.preset === undefined &&
          writerDefault.expected_version === 3 && historicalDefault.default_preset === preset,
        "explicit writer replacement lost its version or changed stored history",
      );
      mount(settings(historicalDefault));
      act(() => choiceFor("TRIP", document.querySelector(".workflow-default")!).click());
      click("Save default workflow");
      await settle();
      const tripDefault = workflowCommands(bodies).at(-1);
      check(
        workflowCommands(bodies).length === beforeRefusedSave + 2 &&
          tripDefault?.kind === "set_project_workflow_default" &&
          tripDefault.family === "trip" && tripDefault.preset === undefined &&
          tripDefault.expected_version === 3,
        "explicit TRIP replacement submitted a stale retired preset",
      );
    }
    bodies.length = 0;
    for (const purpose of ["repository_reader", "repository_reviewer"] as const) {
      mount(settings({ ...singleAgentExecution, profiles: singleAgentExecution.profiles.map((profile) => ({ ...profile, current_revision: profile.current_revision ? { ...profile.current_revision, purpose } : null })) }));
      check(document.body.textContent?.includes(purpose.replaceAll("_", " ")) && document.body.textContent.includes("Historical profile"), "retired profile label was lost");
      check(![...document.querySelectorAll("button")].some((button) => /^(Edit|Prepare admission|Probe this profile|Activate admission)/.test(button.textContent?.trim() ?? "")), "retired profile offered editing or admission");
    }
    mount(settings(singleAgentExecution));
    check(
      findButton("Probe this profile").disabled &&
        document.body.textContent?.includes(
          "A probe cannot start now: The Codex Single agent writer mode has not been qualified",
        ) &&
        !document.body.textContent.includes("Queue the probe run"),
      "an unavailable probe was offered or its reason hidden",
    );
    act(() =>
      choiceFor("TRIP", document.querySelector(".workflow-default")!).click()
    );
    click("Save default workflow");
    await settle();
    const defaulted = workflowCommands(bodies).at(-1);
    check(
      defaulted?.kind === "set_project_workflow_default" &&
        defaulted.project_id === "p1" && defaulted.expected_version === 3 &&
        defaulted.family === "trip" && workflowCommands(bodies).length === 1,
      "the project default lost its version or a probe was sent",
    );
    const available = {
      ...singleAgentExecution,
      admissions: [{
        ...singleAgentExecution.admissions[0],
        probe_available: true,
        probe_unavailable_reason: null,
      }],
    };
    rerender(settings(available));
    click("Probe this profile");
    check(
      workflowCommands(bodies).length === 1,
      "probing started without confirmation",
    );
    click("Queue the probe run");
    await settle();
    const probe = workflowCommands(bodies).at(-1);
    check(
      probe?.kind === "probe_profile_admission" &&
        probe.admission_id === "adm-1" &&
        probe.project_id === "p1",
      "the probe lost its exact admission",
    );
    check(
      ![...document.querySelectorAll("button")].some((button) =>
        button.textContent === "Activate admission"
      ),
      "activation was offered without recorded probe evidence",
    );
    const cancelledProbe = singleAgentTask(
      singleAgentRun({
        stage: "blocked",
        probe_admission_id: "adm-1",
        available_actions: [],
      }),
      { id: "cancelled-probe", lifecycle: "cancelled" },
    );
    rerender(
      settings({
        ...available,
        admissions: [{
          ...available.admissions[0],
          probe_task_id: cancelledProbe.id,
          state_reason:
            "The previous probe was cancelled. Its history is kept; choose Probe this profile to start a new explicit probe.",
        }],
      }, [cancelledProbe]),
    );
    const beforeReplacement = workflowCommands(bodies).length;
    click("Probe this profile");
    check(
      workflowCommands(bodies).length === beforeReplacement &&
        document.body.textContent?.includes("paid model call") &&
        document.body.textContent?.includes("previous probe was cancelled") &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent === "Activate admission"
        ),
      "cancelled probe history offered activation or started a replacement without explicit confirmation",
    );
    click("Don't probe");
    const probeTask = singleAgentTask(
      singleAgentRun({
        stage: "probe_evidence_recorded",
        probe_admission_id: "adm-1",
        result: null,
        available_actions: [],
      }),
      { id: "probe-task", lifecycle: "done" },
    );
    rerender(settings({
      ...available,
      admissions: [{ ...available.admissions[0], probe_task_id: "probe-task" }],
    }, [probeTask]));
    click("Activate admission");
    await settle();
    const activated = workflowCommands(bodies).at(-1);
    check(
      activated?.kind === "activate_profile_admission" &&
        activated.admission_id === "adm-1",
      "activation lost its exact admission",
    );

    // A new profile has no version fence, so a lost creation response must be
    // settled by resending that exact request before anything else is created.
    const editor = () => document.querySelector(".agent-profile-editor")!;
    const editorField = (label: string) =>
      [...editor().querySelectorAll("label")]
        .find((item) => item.textContent?.startsWith(label))!
        .querySelector<HTMLInputElement | HTMLTextAreaElement>(
          "input, textarea",
        )!;
    const editorButton = (text: string) =>
      [...editor().querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent?.includes(text))!;
    const creations = () =>
      workflowCommands(bodies).filter((command) =>
        command.kind === "save_agent_profile" && command.profile_id === null
      );
    click("Add an agent profile");
    check(![...editor().querySelectorAll("label")].some((label) => label.textContent?.startsWith("Purpose")), "retired profile creation purposes remained selectable");
    const providerSelect = [...editor().querySelectorAll("label")].find((label) => label.textContent?.trim().startsWith("Provider"))?.querySelector("select");
    check(!!providerSelect && [...providerSelect.options].map((option) => option.value).join() === "codex,claude", "profile editor lost a provider");
    change(editorField("Name"), "Reviewer");
    change(editorField("Profile exact model"), "gpt-6.1-sol");
    change(editorField("Instructions for the agent"), "Review carefully.");
    loseNextResponse = true;
    act(() => editorButton("Save profile").click());
    await settle();
    const original = creations().at(-1);
    change(editorField("Profile exact model"), "gpt-6.2-sol");
    act(() => editorButton("Save profile").click());
    await settle();
    check(
      creations().length === 1 && editorButton("Save profile").disabled &&
        editorField("Profile exact model").value === "gpt-6.2-sol" &&
        editor().textContent?.includes(
          "“Reviewer” (codex · gpt-6.1-sol · medium)",
        ),
      "an edited creation was sent while the earlier one was unresolved, or the edit was lost",
    );
    act(() => editorButton("Cancel").click());
    click("Add an agent profile");
    check(
      editorField("Profile exact model").value === "gpt-6.1-sol" &&
        editorButton("Save profile").disabled,
      "reopening the editor lost the unresolved creation",
    );
    // An expired sign-in refuses the resend before the service looks the
    // operation up, so the original creation stays unresolved.
    const storedOriginal = localStorage.getItem("llmrelay.workflow.project.p1");
    refuseNextRequest = true;
    act(() => editorButton("Check the earlier profile creation").click());
    await settle();
    const refused = creations().at(-1);
    check(
      creations().length === 2 &&
        refused?.operation_id === original?.operation_id &&
        localStorage.getItem("llmrelay.workflow.project.p1") ===
          storedOriginal &&
        editorButton("Save profile").disabled &&
        !!editorButton("Check the earlier profile creation") &&
        document.body.textContent?.includes("browser session required"),
      "a refused resend discarded the unresolved creation or allowed a new one",
    );
    act(() => editorButton("Check the earlier profile creation").click());
    await settle();
    const replay = creations().at(-1);
    check(
      creations().length === 3 &&
        replay?.operation_id === original?.operation_id &&
        JSON.stringify(replay) === JSON.stringify(original) &&
        editor().querySelector("legend")?.textContent ===
          "Edit the recovered profile",
      "recovery did not resend the exact earlier creation",
    );
    change(editorField("Instructions for the agent"), "Review very carefully.");
    act(() => editorButton("Save profile").click());
    await settle();
    const edit = workflowCommands(bodies).at(-1);
    check(
      creations().length === 3 && edit?.kind === "save_agent_profile" &&
        edit.profile_id === "profile-new" && edit.expected_version === 1 &&
        edit.operation_id !== original?.operation_id,
      "the next save after recovery did not change the recovered profile",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Providers reconciles historical requests without starting coding sessions", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  const pending = {
    id: "historical-start", preview_hash: "historical-preview",
    selections: [{ provider: "codex", model: "gpt-6.1-sol", effort: "high" }],
    authorize_model_calls: true, max_model_calls: 1,
  };
  const listedBatch = (day: number): ProviderValidationBatch => ({
    id: `batch-listed-${day}`, operation_id: `listed-${day}`,
    state: "finished", model_calls_authorized: false, max_model_calls: 0,
    created_at: `2026-05-0${day}T00:00:00Z`, updated_at: `2026-05-0${day}T00:00:00Z`,
    finished_at: `2026-05-0${day}T00:00:00Z`, checks: [],
  });
  let reply: (body: Record<string, unknown>) => unknown = () => ({
    outcome: "closed_without_start", operation_id: "another-request",
    closed_at: "2026-10-10T00:02:00Z",
  });
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
    bodies.push(body);
    if (body.kind !== "provider_validation_reconcile") throw new Error("Unexpected new provider action");
    return new Response(JSON.stringify({ result: reply(body) }));
  }) as typeof fetch;
  localStorage.setItem("llmrelay.providers.start", JSON.stringify(pending));
  try {
    mount(<ProviderSettings validation={{ batches: [1, 2, 3, 4, 5].map(listedBatch), proofs: [] }} onChanged={noop} />);
    check(bodies.length === 0, "opening Providers sent a request");
    check(!document.body.textContent?.includes("Start these checks") &&
      !document.body.textContent?.includes("Send the identical request again"),
      "Providers offered a new coding-session start");
    const stored = localStorage.getItem("llmrelay.providers.start");
    click("Check or close the earlier request");
    await settle();
    check(bodies[0].kind === "provider_validation_reconcile" &&
      bodies[0].operation_id === pending.id && bodies[0].preview_hash === pending.preview_hash &&
      bodies[0].authorize_model_calls === true && bodies[0].max_model_calls === 1 &&
      JSON.stringify(bodies[0].selections) === JSON.stringify(pending.selections) &&
      localStorage.getItem("llmrelay.providers.start") === stored,
      "reconciliation changed the historical request or a mismatched reply cleared it");
    reply = (body) => ({ outcome: "started", batch: {
      ...listedBatch(1), id: "batch-recovered", operation_id: body.operation_id,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z", finished_at: "2026-01-01T00:00:00Z",
    } });
    click("Check or close the earlier request");
    await settle();
    check(JSON.stringify(bodies[1]) === JSON.stringify(bodies[0]) &&
      localStorage.getItem("llmrelay.providers.start") === null &&
      document.querySelectorAll(".provider-batch").length === 6 &&
      document.body.textContent?.includes("The earlier request had started"),
      "the exact retry changed identity or hid an older recovered batch");

    unmount();
    localStorage.setItem("llmrelay.providers.start", JSON.stringify({ ...pending, id: "never-started" }));
    reply = (body) => ({ outcome: "closed_without_start", operation_id: body.operation_id,
      closed_at: "2026-10-10T00:03:00Z" });
    mount(<ProviderSettings validation={{ batches: [], proofs: [] }} onChanged={noop} />);
    click("Check or close the earlier request");
    await settle();
    check(bodies.at(-1)?.operation_id === "never-started" &&
      localStorage.getItem("llmrelay.providers.start") === null &&
      document.body.textContent?.includes("never started") &&
      document.body.textContent.includes("No model was contacted") &&
      bodies.every((body) => body.kind === "provider_validation_reconcile"),
      "closing a historical request started it, lost its identity or left it unresolved");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Providers inspects local facts without sessions and preserves historical refresh and cancellation", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  const providers = ["codex", "claude"] as const;
  const model = (provider: (typeof providers)[number]) =>
    provider === "codex" ? "gpt-6.1-sol" : "claude-opus-5-5";
  let history: ProviderValidationBatch = {
    id: "history-batch",
    operation_id: "history-start",
    state: "running",
    model_calls_authorized: true,
    max_model_calls: 2,
    created_at: "2026-10-12T00:00:00Z",
    updated_at: "2026-10-12T00:01:00Z",
    finished_at: null,
    checks: providers.map((provider, ordinal) => ({
      id: `history-${provider}`,
      ordinal,
      provider,
      model: model(provider),
      effort: "medium",
      state: ordinal === 0 ? "cancelled" : "running",
      reused_proof: false,
      reason: ordinal === 0
        ? "This check exceeded its five-minute limit. No result was recorded, and it was not retried."
        : null,
      proof_observed_at: null,
      proof_expires_at: null,
      updated_at: "2026-10-12T00:01:00Z",
    })),
  };
  const disabled = "PROVIDER_CHECK_PROJECT_REQUIRED: authorize coding access within a project task";
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      bodies.push(body);
      if (body.kind === "provider_validation_preview") {
        return new Response(JSON.stringify({ result: {
          preview_hash: "unavailable-preview",
          model_calls_required: 0,
          installations: providers.map((provider) => ({
            provider,
            ready: true,
            executable_path: `/fixture/${provider}`,
            executable_version: provider === "codex" ? "codex-cli 0.162.1" : "2.1.296",
            account_identity: provider === "codex" ? "account-1" : null,
            authentication: "signed in",
            model_calls_disabled_reason: disabled,
            guidance: null,
          })),
          checks: providers.map((provider, ordinal) => ({
            ordinal, provider, model: model(provider), effort: "medium",
            plan: "unavailable", reason: disabled, model_listed: true,
            proof_observed_at: null, proof_expires_at: null,
          })),
        } }));
      }
      if (body.kind === "provider_validation_inspect") {
        history = { ...history, updated_at: "2026-10-12T00:02:00Z",
          checks: history.checks.map((check) => check.state === "running"
            ? { ...check, state: "delivery_unknown", updated_at: "2026-10-12T00:02:00Z" }
            : check) };
        return new Response(JSON.stringify({ result: history }));
      }
      if (body.kind === "provider_validation_cancel") {
        history = { ...history, state: "cancel_requested", updated_at: "2026-10-12T00:03:00Z",
          checks: history.checks.map((check) => check.state === "delivery_unknown"
            ? { ...check, state: "cancel_requested", updated_at: "2026-10-12T00:03:00Z" }
            : check) };
        return new Response(JSON.stringify({ result: history }));
      }
      throw new Error("Unexpected provider-settings request");
    }) as typeof fetch;
  try {
    mount(<ProviderSettings validation={{ batches: [history], proofs: [] }} onChanged={noop} />);
    check(bodies.length === 0, "opening Providers sent a request");
    check(document.body.textContent?.includes("Other checks keep their own limits") &&
      document.body.textContent.includes("No result was recorded"),
      "the timed-out check hid its unaffected running sibling or timeout reason");
    click("Refresh this check");
    await settle();
    check(bodies.at(-1)?.kind === "provider_validation_inspect" &&
      bodies.at(-1)?.batch_id === "history-batch" &&
      document.body.textContent?.includes("possible running session stays uncertain"),
      "refresh changed the batch binding or hid the uncertain session");
    click("Cancel remaining checks");
    await settle();
    check(bodies.at(-1)?.kind === "provider_validation_cancel" &&
      bodies.at(-1)?.batch_id === "history-batch" &&
      document.body.textContent?.includes("Stop requested") &&
      document.body.textContent.includes("No replacement session"),
      "cancellation lost its exact batch or promised confirmed exit before settlement");
    act(() => document.querySelectorAll<HTMLInputElement>(".provider-row input[type=checkbox]")
      .forEach((input) => input.click()));
    field("Codex model catalog entry", model("codex"));
    field("Claude model catalog entry", model("claude"));
    click("Inspect providers");
    await settle();
    check(document.body.textContent?.includes("installed and signed in") &&
      document.body.textContent.includes("Version codex-cli 0.162.1") &&
      document.body.textContent.includes("Listed in the local model catalog; account access is not tested") &&
      document.body.textContent.includes("No new app-wide coding checks") &&
      document.body.textContent.includes("Local facts cannot replace that native permission evidence") &&
      !document.querySelector(".provider-preview input[type=checkbox]"),
      "local inspection was presented as model access, checkout authority or a coding-session approval");
    check([...document.querySelectorAll<HTMLDetailsElement>("details.technical-details")]
      .some((details) => !details.open && details.textContent?.includes(disabled)),
      "the qualification diagnostic was not retained in collapsed Technical details");
    const inspection = bodies.at(-1);
    check(inspection?.kind === "provider_validation_preview" &&
      JSON.stringify(inspection.selections) === JSON.stringify(providers.map((provider) =>
        ({ provider, model: model(provider), effort: "medium" }))) &&
      bodies.filter((body) => body.kind === "provider_validation_preview").length === 1 &&
      !bodies.some((body) => body.kind === "provider_validation_start") &&
      !document.body.textContent?.includes("Start these checks"),
      "inspection started a session, changed selections or repeated the request");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Retry stays off while an instruction file still differs, and the review path is offered", async () => {
  globalThis.fetch = (async () => new Response("[]")) as typeof fetch;
  const failed = (prerequisite: string | null) => ({
    id: "r-fail",
    attempt_id: "a1",
    session_id: null,
    state: "attention_required",
    detail: {
      kind: "coordinator_failure",
      task_id: "AJ-1",
      operation: "guidance_delivery",
      causal_identity: {},
      effect_certainty: "none",
      cause: "guidance delivery failed",
      failure_key: "key",
    },
    retry_blocked_by: [],
    ...(prerequisite ? { retry_prerequisite: prerequisite } : {}),
  });
  const action = (prerequisite: string | null): ContinuationAction => ({
    kind: "recover_failed_step",
    enabled: true,
    reason: "An automatic step failed.",
    owner: "human",
    operation: "resolve_recovery",
    binding: {
      task_id: "AJ-1",
      attempt_id: "a1",
      recovery_id: "r-fail",
      retry_enabled: prerequisite === null,
      retry_prerequisite: prerequisite,
      retry_blocked_by: [],
    },
  });
  const detail = (prerequisite: string | null) => (
    <TaskDetail
      task={task}
      state={{
        ...liveBase,
        recovery: [failed(prerequisite)],
        continuation_actions: [action(prerequisite)],
      }}
      onClose={noop}
      onChanged={noop}
    />
  );
  try {
    mount(detail("README.md differs from its approved content"));
    field("Recovery evidence", "README.md still has my edit");
    check(
      findButton("Retry failed step").disabled &&
        document.body.textContent?.includes("its cause has not changed") &&
        document.body.textContent.includes("Review changed instruction files"),
      "an unchanged cause offered Retry or hid the review path",
    );
    mount(detail(null));
    field("Recovery evidence", "README.md was restored");
    check(
      !findButton("Retry failed step").disabled,
      "a settled cause kept Retry off",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Instruction-file review labels its comparison source and keeps the complete content", async () => {
  const requests: Record<string, unknown>[] = [];
  const pin = "a".repeat(64);
  const current = "b".repeat(64);
  let malformed = false;
  const preview = () => ({
    task_id: task.id,
    attempt_id: "a1",
    expected_version: task.version,
    plan_hash: "approved-plan",
    config_revision_id: "config",
    policy_hash: "policy",
    workspace: {
      path: "/tmp/llmrelay/worktrees/AJ-1",
      base_revision: "0123456789abcdef",
    },
    files: [{
      path: "README.md",
      previous_sha256: pin,
      sha256: current,
      content: "# Title\nNew line\n",
      baseline: {
        source: "pinned",
        revision: "0123456789abcdef",
        sha256: malformed ? "c".repeat(64) : pin,
        reason: null,
      },
      diff: [
        { kind: "context", text: "# Title\n" },
        { kind: "removed", text: "Old line\n" },
        { kind: "added", text: "New line\n" },
        { kind: "unchanged", lines: 4 },
      ],
    }, {
      path: "docs/GUIDE.md",
      previous_sha256: pin,
      sha256: current,
      content: "guide\n",
      baseline: {
        source: "base_commit",
        revision: "0123456789abcdef",
        sha256: "d".repeat(64),
        reason: null,
      },
      diff: [{ kind: "added", text: "guide\n" }],
    }, {
      path: "AGENTS.md",
      previous_sha256: pin,
      sha256: current,
      content: "the whole agents file\n",
      baseline: {
        source: "unavailable",
        revision: "0123456789abcdef",
        sha256: null,
        reason: "The earlier version is larger than the preview limit.",
      },
      diff: null,
    }],
  });
  globalThis.fetch =
    (async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).endsWith("/guidance-reauthorization")) {
        return new Response(JSON.stringify(preview()));
      }
      const request = JSON.parse(String(init?.body));
      requests.push(request);
      return guidanceApprovalReceipt(request);
    }) as typeof fetch;
  const section = (path: string) =>
    [...document.querySelectorAll("details")].find((item) =>
      item.querySelector("summary")?.textContent === `Changed file: ${path}`
    );
  try {
    mount(<GuidanceRecovery task={task} onChanged={noop} />);
    click("Review planned documentation update");
    await settle();
    const diff =
      section("README.md")?.querySelector(".guidance-diff")?.textContent ?? "";
    check(
      document.body.textContent?.includes("/tmp/llmrelay/worktrees/AJ-1") &&
        section("README.md")?.textContent?.includes(
          "compared with the approved copy",
        ) &&
        diff.includes("- Old line") && diff.includes("+ New line") &&
        diff.includes("… 4 unchanged lines …"),
      "the pinned comparison or its workspace was not shown",
    );
    check(
      section("docs/GUIDE.md")?.textContent?.includes(
        "This is not the approved copy",
      ) &&
        section("AGENTS.md")?.textContent?.includes(
          "larger than the preview limit",
        ) &&
        section("AGENTS.md")?.querySelector("pre")?.textContent ===
          "the whole agents file\n",
      "a base-commit or unavailable comparison was presented as the approved copy",
    );
    click("Approve planned documentation update");
    await settle();
    check(
      requests.length === 1 &&
        JSON.stringify(requests[0].files) === JSON.stringify(
            ["README.md", "docs/GUIDE.md", "AGENTS.md"].map((path) => ({
              path,
              previous_sha256: pin,
              sha256: current,
            })),
          ),
      "approval sent comparison content as authority",
    );
    malformed = true;
    mount(<GuidanceRecovery task={task} onChanged={noop} />);
    click("Review planned documentation update");
    await settle();
    check(
      !section("README.md") &&
        ![...document.querySelectorAll("button")].some((button) =>
          button.textContent === "Approve planned documentation update"
        ),
      "a pinned comparison whose hash is not the approved pin was accepted",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Verification and replacement wait until the role's generation has settled", async () => {
  globalThis.fetch = (async (input: string | URL | Request) => {
    if (String(input).includes("/role-preparations")) {
      return new Response(JSON.stringify([{
        task_id: "AJ-1",
        role: "implementer",
        requested_revision: 1,
        config: { provider: "codex", model: "gpt-5.6-sol", effort: "high" },
        capability_key: "implementer-key",
        status: "unverified",
        reason: "verification required",
        compatibility: {
          status: "matched",
          observed_version: "codex-cli 0.155.1",
          pack_id: "codex",
          pack_revision: "1",
          contract_id: "implementer",
          contract_revision: "1",
          short_hash: "123456789abc",
          predicate_id: "codex-exact",
          missing_evidence: [],
          action: "requalify_exact_profile",
          message: "Eligible for qualification.",
        },
      }]));
    }
    return new Response("{}");
  }) as typeof fetch;
  const config = {
    provider: "codex" as const,
    model: "gpt-5.6-sol",
    effort: "high",
  };
  const configured: Task = {
    ...task,
    role_settings: [{
      id: "impl-1",
      role: "implementer",
      revision: 1,
      config,
      effective_generation_id: "g-impl",
    }, {
      id: "manager-1",
      role: "manager",
      revision: 1,
      config,
      effective_generation_id: "g1",
    }, {
      id: "manager-2",
      role: "manager",
      revision: 2,
      config: { ...config, model: "next" },
    }],
  };
  const exited = (
    id: string,
    generation: string,
    role: Session["role"],
    fields: Partial<Session>,
  ): Session => ({
    ...managerSession,
    id,
    role,
    role_generation_id: generation,
    status: "exited",
    process_group_quiescent: 1,
    ...fields,
  });
  const roles = (session: Session) => (
    <RoleSettings
      task={configured}
      project={initialized}
      sessions={[session]}
      onChanged={noop}
    />
  );
  try {
    mount(roles(exited("s-impl", "g-impl", "implementer", {
      generation_status: "stopping",
      has_newer_generation: 0,
    })));
    await settle();
    check(
      findButton("Prepare verification").disabled &&
        document.body.textContent?.includes(
          "has not yet confirmed that it fully stopped",
        ),
      "verification was offered while the generation was still stopping",
    );
    rerender(roles(exited("s-impl", "g-impl", "implementer", {
      generation_status: "exited",
      has_newer_generation: 0,
    })));
    await settle();
    check(
      !findButton("Prepare verification").disabled,
      "a settled generation kept verification off",
    );
    rerender(roles(exited("s-impl", "g-impl", "implementer", {})));
    await settle();
    check(
      findButton("Prepare verification").disabled,
      "an older snapshot without generation fields was treated as settled",
    );
    const controls = (session: Session) => (
      <WorkflowControls
        task={configured}
        sessions={[session]}
        onChanged={noop}
      />
    );
    mount(controls(exited("s1", "g1", "manager", {
      generation_status: "stopping",
      has_newer_generation: 0,
    })));
    check(
      document.body.textContent?.includes("The manager is still stopping") &&
        !document.body.textContent.includes("Change manager at safe boundary"),
      "a stopping manager could be replaced",
    );
    rerender(controls(exited("s1", "g1", "manager", {
      generation_status: "exited",
      has_newer_generation: false,
    })));
    check(
      document.body.textContent?.includes("Change manager at safe boundary"),
      "a stopped manager could not be replaced",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Attention groups one obligation's notices without merging items that have no target", () => {
  const target: AttentionTarget = {
    kind: "task",
    project_id: "p1",
    task_id: "AJ-1",
    task_version: 7,
  };
  const state: AppState = {
    ...liveBase,
    attention: [
      {
        ...railItem("first", "decision", "Plan needs review", target),
        action: { kind: "open_task", label: "Open task" },
      },
      {
        ...railItem("second", "decision", "Plan reviewer finished", target),
        action: { kind: "open_task", label: "Open task" },
      },
      railItem("old-1", "recovery", "Earlier safety record", null),
      railItem("old-2", "recovery", "Earlier safety record", null),
    ],
  };
  try {
    mount(
      <AttentionInbox
        state={state}
        onNavigate={() => undefined}
        onChanged={noop}
      />,
    );
    const related = document.querySelector(".attention-related");
    check(
      [...document.querySelectorAll("button")].filter((button) =>
            button.textContent?.startsWith("Open task")
          ).length === 1 &&
        related?.textContent?.includes("1 more notice about the same step") &&
        related.textContent.includes("Plan reviewer finished reason") &&
        !!related.querySelector('[data-attention-id="second"]'),
      "one obligation's notices were not grouped with their own reasons",
    );
    check(
      [...document.querySelectorAll("button")].filter((button) =>
        button.textContent?.startsWith("Refresh")
      ).length === 2,
      "items without a target were merged",
    );
  } finally {
    unmount();
  }
});

Deno.test("Stored draft deletions settle only from a complete snapshot, not the filtered board", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const live = liveHarness();
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  globalThis.fetch = (async () => new Response("[]")) as typeof fetch;
  const pending = (key: string) => [key, { body: "{}", id: `op-${key}` }];
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "board");
  localStorage.setItem("agenticjira.project", "p2");
  localStorage.setItem(
    "llmrelay.task.operations.AJ-del",
    JSON.stringify([
      pending("delete_draft_task:AJ-del:4:"),
      pending("add_dependency:AJ-del:4:AJ-x"),
    ]),
  );
  localStorage.setItem(
    "llmrelay.task.operations.AJ-kept",
    JSON.stringify([pending("delete_draft_task:AJ-kept:3:")]),
  );
  localStorage.setItem(
    "llmrelay.task.operations.AJ-moved",
    JSON.stringify([pending("delete_draft_task:AJ-moved:2:")]),
  );
  // A restored database can show a lower version, which proves nothing.
  localStorage.setItem(
    "llmrelay.task.operations.AJ-restored",
    JSON.stringify([pending("delete_draft_task:AJ-restored:4:")]),
  );
  // Unreadable versions are never settlement evidence, even for a missing task.
  const malformed = [
    pending("delete_draft_task:AJ-odd:abc:"),
    pending("delete_draft_task:AJ-odd:-1:"),
    pending("delete_draft_task:AJ-odd:2.5:"),
  ];
  localStorage.setItem(
    "llmrelay.task.operations.AJ-odd",
    JSON.stringify(malformed),
  );
  const draft = (id: string, version: number): Task => ({
    ...task,
    id,
    title: id,
    lifecycle: "backlog",
    active_attempt: undefined,
    version,
  });
  try {
    mount(<App />);
    await settle();
    check(
      localStorage.getItem("llmrelay.task.operations.AJ-moved") !== null,
      "stored deletions were swept before any snapshot arrived",
    );
    live.reads[0].resolve(snapshotAt("dq03", "1", {
      projects: [initialized, secondProject],
      tasks: [
        draft("AJ-kept", 3),
        draft("AJ-moved", 5),
        draft("AJ-restored", 3),
      ],
    }));
    await settle();
    check(
      !document.querySelector(".task-card"),
      "the board was not filtered to the other project",
    );
    const remaining = (taskId: string) =>
      localStorage.getItem(`llmrelay.task.operations.${taskId}`);
    check(
      remaining("AJ-del") ===
          JSON.stringify([pending("add_dependency:AJ-del:4:AJ-x")]) &&
        remaining("AJ-kept") ===
          JSON.stringify([pending("delete_draft_task:AJ-kept:3:")]) &&
        remaining("AJ-moved") === null &&
        remaining("AJ-restored") ===
          JSON.stringify([pending("delete_draft_task:AJ-restored:4:")]) &&
        remaining("AJ-odd") === JSON.stringify(malformed),
      "draft deletions were not settled exactly by the complete snapshot",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    localStorage.clear();
  }
});

Deno.test("Providers is reachable outside Projects and opening it sends nothing", async () => {
  const priorEnvironment = { ...liveEnvironment };
  const live = liveHarness();
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  const calls: string[] = [];
  globalThis.fetch = (async (input: string | URL | Request) => {
    calls.push(String(input));
    return new Response("[]");
  }) as typeof fetch;
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "workspace");
  try {
    mount(<App />);
    await settle();
    live.reads[0].resolve(snapshotAt("providers", "1", {
      provider_validation: { batches: [], proofs: [] },
    }));
    await settle();
    const before = calls.length;
    const reads = live.reads.length;
    click("Providers");
    await settle();
    check(
      document.querySelector("h1")?.textContent === "Providers" &&
        !!document.querySelector(".provider-settings") &&
        calls.length === before && live.reads.length === reads,
      "opening Providers did not show it or sent a request",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    localStorage.clear();
  }
});

for (const retry of ["Save draft", "Retry exact unresolved create"]) {
  Deno.test(`Audit task creation keeps original uncertainty after refused ${retry}`, async () => {
    localStorage.clear();
    const requests: Record<string, unknown>[] = [];
    const committed = new Set<string>();
    let saved = 0;
    globalThis.fetch =
      (async (_input: string | URL | Request, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        requests.push(body);
        if (requests.length === 2) {
          return new Response(JSON.stringify({ error: "Sign in again" }), {
            status: 401,
          });
        }
        committed.add(String(body.operation_id));
        if (requests.length === 1) {
          throw new TypeError("response lost after commit");
        }
        return new Response(
          JSON.stringify({ result: { entity_id: "AJ-original", version: 1 } }),
        );
      }) as typeof fetch;
    const form = () => (
      <TaskForm
        projects={[initialized]}
        onSaved={() => saved++}
        onClose={noop}
      />
    );
    try {
      mount(form());
      field("Title", "Do this once");
      click("Save draft");
      await settle();
      const stored = localStorage.getItem("agenticjira.new-task.operation");
      click(retry);
      await settle();
      check(
        requests.length === 2 && committed.size === 1 && saved === 0 &&
          localStorage.getItem("agenticjira.new-task.operation") === stored &&
          document.body.textContent?.includes("Retry exact unresolved create"),
        "a refused replay settled the original unknown creation",
      );
      mount(form());
      click("Retry exact unresolved create");
      await settle();
      check(
        requests.length === 3 && requests.every((item) =>
          item.operation_id === requests[0].operation_id
        ) && committed.size === 1 && saved === 1,
        "remount replay created another task or changed identity",
      );
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

Deno.test("Audit Recipes retains a refused pending draft across remount", async () => {
  sessionStorage.clear();
  const body = {
    kind: "create_draft_from_recipe",
    project_id: "p1",
    operation_id: "original-recipe-create",
    recipe_id: "recipe-1",
    recipe_revision_id: "recipe-rev-1",
    expected_recipe_version: 1,
  };
  const stored = JSON.stringify([{
    version: 1,
    resource: "p1:recipe:recipe-1",
    body,
  }]);
  const key = "llmrelay.m9.pending-commands.v1";
  sessionStorage.setItem(key, stored);
  const requests: Record<string, unknown>[] = [];
  let opened = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return requests.length === 1
        ? new Response(JSON.stringify({ error: "Sign in again" }), {
          status: 401,
        })
        : new Response(
          JSON.stringify({ result: { entity_id: "AJ-original", version: 1 } }),
        );
    }) as typeof fetch;
  const form = () => (
    <Recipes
      state={liveBase}
      project={initialized}
      onChanged={noop}
      onOpenTask={() => opened++}
    />
  );
  try {
    mount(form());
    click("Retry exact pending request");
    await settle();
    check(
      sessionStorage.getItem(key) === stored && opened === 0,
      "a refused recipe replay discarded durable uncertainty",
    );
    mount(form());
    click("Retry exact pending request");
    await settle();
    check(
      requests.length === 2 && requests.every((request) =>
        JSON.stringify(request) === JSON.stringify(body)
      ) && opened === 1 && sessionStorage.getItem(key) === "[]",
      "recipe remount did not reconcile only the original request",
    );
  } finally {
    unmount();
    sessionStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit Recipes settles only its exact journal entry after project switches", async () => {
  sessionStorage.clear();
  const key = "llmrelay.m9.pending-commands.v1";
  const projectOne: Project = {
    ...initialized,
    trip: { ...initialized.trip!, active_config_revision_id: "config-1" },
  };
  const projectTwo: Project = { ...projectOne, id: "p2", display_name: "Other project" };
  const state: AppState = { ...liveBase, projects: [projectOne, projectTwo] };
  const deferred: Array<{
    body: Record<string, unknown>;
    resolve: (response: Response) => void;
    reject: (cause: unknown) => void;
  }> = [];
  globalThis.fetch = (async (
    _input: string | URL | Request,
    init?: RequestInit,
  ) => {
    const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
    return await new Promise<Response>((resolve, reject) => {
      deferred.push({ body, resolve, reject });
    });
  }) as typeof fetch;
  const refreshed: string[] = [];
  const recipes = (project: Project) => (
    <Recipes
      state={state}
      project={project}
      onChanged={() => refreshed.push(project.id)}
      onOpenTask={noop}
    />
  );
  const journal = () =>
    JSON.stringify(
      (JSON.parse(sessionStorage.getItem(key) ?? "[]") as Array<{
        body: unknown;
      }>).map((entry) => entry.body),
    );
  const created = (id: string) =>
    new Response(JSON.stringify({ result: { entity_id: id, version: 1 } }));
  try {
    mount(recipes(projectOne));
    field("Name", "Project one profile");
    click("Save profile set");
    await settle();
    rerender(recipes(projectTwo));
    field("Name", "Project two profile");
    click("Save profile set");
    await settle();
    check(
      deferred.length === 2 &&
        journal() === JSON.stringify([deferred[0].body, deferred[1].body]),
      "a project switch blocked the next project's save or it was not saved before sending",
    );
    deferred[0].resolve(created("profile-one"));
    await settle();
    check(
      journal() === JSON.stringify([deferred[1].body]) &&
        refreshed.length === 0 &&
        !document.body.textContent?.includes("Saved.") &&
        document.querySelector("section.panel h3")?.textContent ===
          "New profile set" &&
        findButton("Save profile set").disabled,
      "the previous project's response updated the current form or its pending state",
    );
    mount(recipes(projectOne));
    field("Name", "Second project one profile");
    click("Save profile set");
    await settle();
    deferred[1].resolve(created("profile-two"));
    await settle();
    check(
      journal() === JSON.stringify([deferred[2].body]) && refreshed.length === 0,
      "a closed form's settlement removed a newer entry or refreshed its parent",
    );
    deferred[2].reject(new TypeError("Connection lost"));
    await settle();
    check(
      journal() === JSON.stringify([deferred[2].body]) &&
        refreshed.join() === "p1",
      "an uncertain result discarded its exact recovery entry",
    );
    mount(recipes(projectOne));
    click("Retry exact pending request");
    await settle();
    unmount();
    deferred[3].resolve(created("profile-one-again"));
    await settle();
    check(
      JSON.stringify(deferred[3].body) === JSON.stringify(deferred[2].body) &&
        sessionStorage.getItem(key) === "[]" && refreshed.join() === "p1",
      "the retry changed its request, kept a confirmed entry or refreshed after closing",
    );
    sessionStorage.setItem(key, "unreadable");
    mount(recipes(projectTwo));
    field("Name", "Unrecoverable profile");
    click("Save profile set");
    await settle();
    check(
      deferred.length === 4 && sessionStorage.getItem(key) === "unreadable",
      "a request was sent without recovery or the unreadable journal was replaced",
    );
  } finally {
    unmount();
    sessionStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

const legacyPreviewResult = (title: string, hash: string) =>
  new Response(JSON.stringify({
    result: {
      source_hash: hash,
      frontmatter: { title },
      validation_runs: [],
      validation_bugs: [],
    },
  }));

function openLegacyImport(): HTMLDetailsElement {
  const details = [...document.querySelectorAll("details")].find((detail) =>
    detail.firstElementChild?.textContent === "Import legacy tasks (optional)"
  );
  if (!details) throw new Error("Legacy import settings were missing");
  details.open = true;
  return details;
}

Deno.test("Legacy import previews discard late success and error after source edits", async () => {
  const project = { ...initialized, id: "legacy-preview-race" };
  const key = `llmrelay.legacy-import:${project.id}`;
  const requests: Array<{
    kind: string;
    source: string;
    operationId: unknown;
    respond: (response: Response) => void;
  }> = [];
  globalThis.fetch = (_input, init) => {
    const request = JSON.parse(String(init?.body));
    return new Promise((respond) =>
      requests.push({ kind: request.kind, source: request.source, operationId: request.operation_id, respond })
    );
  };
  try {
    mount(<ProjectSettings project={project} onChanged={noop} />);
    const panel = openLegacyImport();
    const preview = async (path: string) => {
      change(findField("Legacy task source", panel), path);
      click("Preview", panel);
      await settle();
    };

    await preview("/old.md");
    await preview("/middle.md");
    await preview("/also-old.md");
    change(findField("Legacy task source", panel), "/current.md");
    requests[0].respond(legacyPreviewResult("Old task", "a".repeat(64)));
    await settle();
    check(!panel.textContent?.includes("Import unchanged source"), "editing left a late preview actionable");

    click("Preview", panel);
    await settle();
    requests[3].respond(legacyPreviewResult("Current task", "c".repeat(64)));
    await settle();
    requests[1].respond(new Response(JSON.stringify({ error: "Old preview failed" }), { status: 409 }));
    await settle();
    check(
      requests.map(({ source }) => source).join() === "/old.md,/middle.md,/also-old.md,/current.md" &&
        panel.textContent?.includes("Current task") &&
        panel.textContent?.includes("Import unchanged source") &&
        !panel.querySelector('[role="alert"]'),
      "a stale preview failure disturbed the current actionable result",
    );
    click("Import unchanged source", panel);
    await settle();
    requests[2].respond(legacyPreviewResult("Another stale task", "a".repeat(64)));
    await settle();
    check(
      requests[4].kind === "legacy_import" && requests[4].source === "/current.md" &&
        panel.textContent?.includes("Import request in progress") &&
        !panel.textContent?.includes("Another stale task") &&
        !panel.textContent?.includes("Import unchanged source"),
      "a late preview became actionable during import",
    );
    const { operationId, respond } = requests[4];
    check(typeof operationId === "string" && operationId.length > 0, "the import request had no operation ID");
    respond(knowledgeJson({
      error: "project version is stale; preview again against current project state",
      operation_id: operationId,
      outcome_unknown: false,
    }, 409));
    await settle();
    check(
      !panel.textContent?.includes("Retry exact import") && sessionStorage.getItem(key) === null,
      "a definitive first refusal left a pending request",
    );
  } finally {
    unmount();
    sessionStorage.removeItem(key);
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Legacy import keeps the exact checked request through lost response, remount, and replay refusal", async () => {
  const project = { ...initialized, id: "legacy-import-recovery" };
  const other = { ...project, id: "legacy-import-other-project" };
  const key = `llmrelay.legacy-import:${project.id}`;
  const otherKey = `llmrelay.legacy-import:${other.id}`;
  const hash = "d".repeat(64);
  const source = "/original-alias.md";
  const imports: string[] = [];
  let outcome = "lost";
  let refreshes = 0;
  const pendingResponse: { finish?: () => void } = {};
  globalThis.fetch = async (_input, init) => {
    const raw = String(init?.body);
    const request = JSON.parse(raw);
    if (request.kind === "legacy_preview") return legacyPreviewResult("Legacy task", hash);
    imports.push(raw);
    if (outcome === "lost") throw new TypeError("Connection lost");
    if (outcome === "refuse") {
      return knowledgeJson({ error: "Source identity could not be verified", operation_id: request.operation_id, outcome_unknown: false }, 409);
    }
    if (outcome === "empty") return new Response(null);
    if (outcome === "malformed") return new Response("{");
    if (outcome === "null") return new Response("null");
    if (outcome === "wrong-shape") return new Response('{"result":{"imported":true}}');
    if (outcome === "unreadable") {
      const response = new Response();
      response.text = () => Promise.reject(new TypeError("Connection lost during response read"));
      return response;
    }
    const receipt = new Response(JSON.stringify({
      result: {
        imported: true,
        operation_id: outcome === "wrong-id" ? "wrong-operation" : request.operation_id,
        project_id: request.project_id,
        task_id: "legacy-task",
        source: "/original-canonical.md",
        source_hash: hash,
      },
    }));
    if (outcome === "in-flight") {
      return await new Promise<Response>((resolve) => { pendingResponse.finish = () => resolve(receipt); });
    }
    return receipt;
  };
  const settings = (current: Project) =>
    <ProjectSettings project={current} onChanged={() => { refreshes += 1; }} />;
  const retry = async (panel: HTMLDetailsElement) => {
    const checked = findField("I checked this project", panel);
    act(() => checked.click());
    click("Retry exact import", panel);
    await settle();
  };
  sessionStorage.removeItem(key);
  sessionStorage.setItem(otherKey, "unreadable prior state");
  try {
    mount(settings(project));
    let panel = openLegacyImport();
    change(findField("Legacy task source", panel), source);
    click("Preview", panel);
    await settle();
    click("Import unchanged source", panel);
    await settle();
    const original = JSON.parse(imports[0]);
    check(
      original.kind === "legacy_import" && typeof original.operation_id === "string" &&
        original.project_id === project.id && original.expected_project_version === project.version &&
        original.source === source && original.expected_source_hash === hash &&
        sessionStorage.getItem(key) === imports[0],
      "the lost response did not preserve the original import body",
    );

    rerender(settings(other));
    panel = openLegacyImport();
    check(
      !panel.textContent?.includes(source) && !panel.textContent?.includes("Retry exact import"),
      "one project's recovery request appeared on another project",
    );
    mount(settings({ ...project, version: project.version + 1 }));
    panel = openLegacyImport();
    click("Retry exact import", panel);
    await settle();
    check(imports.length === 1, "remount sent a retry before the outcome check");

    const replays = ["refuse", "empty", "malformed", "null", "wrong-shape", "unreadable", "wrong-id", "confirmed"];
    for (const reply of replays) {
      outcome = reply;
      await retry(panel);
      if (reply !== "confirmed") {
        check(
          sessionStorage.getItem(key) === imports[0] && refreshes === 0,
          `the ${reply} reply settled an earlier uncertain import`,
        );
      }
    }
    check(
      imports.length === replays.length + 1 && imports.every((body) => body === imports[0]) &&
        sessionStorage.getItem(key) === null && refreshes === 1 &&
        sessionStorage.getItem(otherKey) === "unreadable prior state" &&
        !panel.textContent?.includes("Import unchanged source"),
      "matching receipt did not settle only the exact original import",
    );
    outcome = "refuse";
    change(findField("Legacy task source", panel), "/second-source.md");
    click("Preview", panel); await settle();
    click("Import unchanged source", panel); await settle();
    const refused = imports.at(-1);
    check(sessionStorage.getItem(key) === null && !panel.textContent?.includes("Retry exact import"),
      "a definite fresh refusal retained an import as uncertain");
    outcome = "in-flight";
    click("Preview", panel); await settle();
    click("Import unchanged source", panel); await settle();
    const pending = imports.at(-1);
    check(pendingResponse.finish && pending !== refused && sessionStorage.getItem(key) === pending,
      "the next import did not record a distinct request before remount");
    mount(settings(project));
    panel = openLegacyImport();
    check(panel.querySelector<HTMLButtonElement>("button")?.disabled,
      "remount allowed an in-flight import to be checked again");
    await act(async () => pendingResponse.finish?.());
    await settle();
    check(imports.length === replays.length + 3 && refreshes === 1 &&
      sessionStorage.getItem(key) === null && !panel.textContent?.includes("Retry exact import") &&
      !findField("Legacy task source", panel).disabled,
      "the imported result did not unlock the mounted panel or invoked a stale refresh callback");

    if (!pending) throw new Error("missing exact import request");
    sessionStorage.setItem(key, pending);
    mount(<>
      {settings(project)}
      <SettleJournalBeforeSubscription storage={sessionStorage} storageKey={key}
        saved={pending} pendingControl="Retry exact import" />
    </>);
    panel = openLegacyImport();
    check(imports.length === replays.length + 3 && refreshes === 1 &&
      sessionStorage.getItem(key) === null && !panel.textContent?.includes("Retry exact import") &&
      !findField("Legacy task source", panel).disabled,
      "the remounted import missed settlement between its initial read and subscription");
  } finally {
    pendingResponse.finish?.();
    unmount();
    sessionStorage.removeItem(key);
    sessionStorage.removeItem(otherKey);
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit configuration editor keeps its draft and starting revision until Load latest", async () => {
  localStorage.clear();
  const bodies: Record<string, unknown>[] = [];
  let reply: "apply" | "refuse" | "lose" = "apply";
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (!init?.body) return new Response("[]");
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      bodies.push(body);
      if (reply === "lose") throw new TypeError("Connection lost");
      if (reply === "refuse") {
        return new Response(
          JSON.stringify({ error: "configuration revision changed" }),
          { status: 409 },
        );
      }
      return workflowResult(body);
    }) as typeof fetch;
  const revision = (number: number, policy: string): ProjectExecution => ({
    ...singleAgentExecution,
    configurations: [{
      ...singleAgentExecution.configurations[0],
      id: `cfg-${number}`,
      revision: number,
      configuration: {
        ...singleAgentExecution.configurations[0].configuration,
        documentation_policy: policy,
      },
    }],
  });
  const settings = (execution: ProjectExecution) => (
    <ProjectSettings
      project={initialized}
      execution={execution}
      onChanged={noop}
    />
  );
  const editor = () =>
    document.querySelector<HTMLElement>(".execution-configuration");
  const policy = () => findField("Documentation policy", editor()!);
  const saves = () =>
    workflowCommands(bodies).filter((command) =>
      command.kind === "save_execution_configuration"
    );
  const save = async (outcome: typeof reply) => {
    reply = outcome;
    click("Save configuration revision");
    await settle();
  };
  try {
    mount(settings(revision(2, "Original policy")));
    click("Create a new configuration revision");
    change(policy(), "My unsaved policy");
    rerender(settings(revision(3, "Policy saved elsewhere")));
    check(
      policy().value === "My unsaved policy" &&
        editor()!.textContent?.includes("saved while you were editing"),
      "a newer revision replaced the draft or its conflict was not shown",
    );
    await save("refuse");
    check(
      saves().length === 1 && saves()[0].expected_revision === 2 &&
        (saves()[0].configuration as Record<string, unknown>)
            .documentation_policy === "My unsaved policy" &&
        policy().value === "My unsaved policy",
      "the kept draft was sent against a newer revision or a refused save closed it",
    );
    click("Load latest configuration");
    check(
      policy().value === "Policy saved elsewhere" &&
        !editor()!.textContent?.includes("saved while you were editing"),
      "Load latest did not restart the draft from the newest revision",
    );
    await save("lose");
    check(
      saves().at(-1)?.expected_revision === 3 && !!editor() &&
        editor()!.textContent?.includes("may already have been applied"),
      "an uncertain save closed the editor or lost the reloaded revision",
    );
    await save("apply");
    check(
      saves().length === 3 && !editor(),
      "a confirmed save left the editor open",
    );
    rerender(settings(revision(4, "Policy after save")));
    click("Create a new configuration revision");
    check(
      policy().value === "Policy after save" &&
        editor()!.textContent?.includes("based on revision 4") &&
        !editor()!.textContent?.includes("saved while you were editing"),
      "reopening did not start from the current saved configuration",
    );
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Audit restored drafts retain exact workflow selections and require correction of missing choices", async () => {
  localStorage.clear();
  const alternate: ProjectExecution = {
    ...singleAgentExecution,
    default_family: "trip",
    configurations: [...singleAgentExecution.configurations, {
      ...singleAgentExecution.configurations[0],
      id: "cfg-2",
      revision: 3,
      checks: [{ id: "check-2", original_text: "Focused tests pass" }],
    }],
    profiles: [...singleAgentExecution.profiles, {
      ...singleAgentExecution.profiles[0],
      id: "profile-2",
      display_name: "Other writer",
      current_revision: {
        ...singleAgentExecution.profiles[0].current_revision!,
        id: "prof-rev-2",
      },
    }],
  };
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (!init?.body) return new Response("[]");
      const body = JSON.parse(String(init.body));
      requests.push(body);
      return workflowResult(body);
    }) as typeof fetch;
  const form = (execution: ProjectExecution) => (
    <TaskForm
      projects={[initialized]}
      workflowExecution={[execution]}
      onSaved={noop}
      onClose={noop}
    />
  );
  try {
    mount(form(alternate));
    field("Title", "Preserve my choices");
    act(() => choiceFor("Single agent · choose a preset").click());
    change(findSelect("Execution configuration"), "cfg-2");
    change(findSelect("Agent profile"), "prof-rev-2");
    act(() => choiceFor("Focused tests pass").click());
    await settle();
    mount(form(alternate));
    check(
      choiceFor("Single agent · choose a preset").checked &&
        findSelect("Execution configuration").value === "cfg-2" &&
        findSelect("Agent profile").value === "prof-rev-2" &&
        choiceFor("Focused tests pass").checked,
      "draft remount lost explicit workflow, configuration, profile, or checks",
    );
    const savedDraft = localStorage.getItem("agenticjira.new-task")!;
    mount(form(singleAgentExecution));
    check(
      findButton("Save draft").disabled &&
        findSelect("Execution configuration").value === "cfg-2" &&
        document.body.textContent?.includes("no longer available"),
      "stale configuration was replaced silently or accepted",
    );
    change(findSelect("Execution configuration"), "cfg-1");
    check(
      findButton("Save draft").disabled &&
        findSelect("Agent profile").value === "prof-rev-2",
      "stale profile was replaced silently",
    );
    change(findSelect("Agent profile"), "prof-rev-1");
    check(
      !findButton("Save draft").disabled,
      "explicit correction did not recover the saved draft",
    );
    localStorage.setItem("agenticjira.new-task", savedDraft);
    mount(
      form({
        ...alternate,
        configurations: alternate.configurations.map((config) => ({
          ...config,
          checks: [],
        })),
      }),
    );
    check(
      findButton("Save draft").disabled &&
        document.body.textContent?.includes("Remove unavailable checks"),
      "removed checks were silently dropped",
    );
    click("Remove unavailable checks");
    click("Save draft");
    await settle();
    check(
      workflowCommands(requests).length === 1,
      "corrected draft did not submit exactly once",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit New task is keyboard-modal, restores focus, and refuses Escape during save", async () => {
  localStorage.clear();
  const priorEnvironment = { ...liveEnvironment };
  let respond: (response: Response) => void = noop;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.body) {
        return await new Promise<Response>((resolve) => {
          respond = resolve;
        });
      }
      return new Response("{}");
    }) as typeof fetch;
  const escape = () =>
    act(() =>
      document.activeElement!.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      )
    );
  try {
    await mountLiveApp("board", {
      ...snapshotAt("service-a", "1"),
      projects: [initialized],
    });
    const opener = findButton("New task");
    act(() => {
      opener.focus();
      opener.click();
    });
    const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!;
    check(
      dialog?.getAttribute("aria-modal") === "true" &&
        document.activeElement === findField("Title") &&
        document.querySelector(".sidebar")?.hasAttribute("inert") &&
        document.querySelector("main")?.hasAttribute("inert"),
      "new task did not focus a modal with inert background",
    );
    const focusable = [
      ...dialog.querySelectorAll<HTMLElement>(
        "button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),summary",
      ),
    ];
    for (const element of focusable) {
      Object.defineProperty(element, "getClientRects", {
        configurable: true,
        value: () => [{}],
      });
    }
    const first = focusable[0];
    const last = focusable.at(-1)!;
    act(() => {
      last.focus();
      last.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Tab",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    check(document.activeElement === first, "Tab escaped the new-task modal");
    act(() =>
      first.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Tab",
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      )
    );
    check(
      document.activeElement === last,
      "Shift+Tab escaped the new-task modal",
    );
    escape();
    check(
      !document.querySelector('[role="dialog"]') &&
        document.activeElement === opener &&
        !document.querySelector("main")?.hasAttribute("inert"),
      "Escape did not close the form and restore its opener",
    );
    act(() => opener.click());
    field("Title", "Pending save");
    act(() => {
      findButton("Save draft").click();
      document.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await settle();
    check(
      !!document.querySelector('[role="dialog"]'),
      "Escape closed a synchronously pending save",
    );
    respond(
      new Response(
        JSON.stringify({ result: { entity_id: "AJ-modal", version: 1 } }),
      ),
    );
    await settle();
    check(
      !document.querySelector('[role="dialog"]'),
      "successful save did not close the form",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
  }
});

for (const editing of [undefined, task]) {
  Deno.test(`Task draft recovery preserves unread ${editing ? "edit" : "new"} text and keeps newer edits`, async () => {
    const realStorage = localStorage;
    realStorage.clear();
    const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
    const saved = {
      project_id: initialized.id,
      title: "Original saved title",
      description: "Original saved description",
      criteria: "Original saved criterion",
      priority: 1,
      ready: false,
      workspace_mode: "isolated_worktree",
      workflowChoice: { project_id: initialized.id, family: "single_agent" },
      singleAgentChoice: { project_id: initialized.id, selection: {
        execution_config_revision_id: "saved-configuration",
        profile_revision_id: "saved-profile",
        check_ids: ["saved-check"],
      } },
      roles: {},
      roleOverrides: Object.fromEntries(ROLES.map((role) => [role, false])),
    };
    const original = JSON.stringify(saved, null, 2);
    realStorage.setItem(key, original);
    let failedReads = 0;
    let draftWrites = 0;
    let requests = 0;
    globalThis.fetch = (async () => {
      requests++;
      return new Response("{}");
    }) as typeof fetch;
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value: {
        getItem: (name: string) => {
          if (name === key && failedReads === 0) {
            failedReads++;
            throw new DOMException("temporary read denial", "SecurityError");
          }
          return realStorage.getItem(name);
        },
        setItem: (name: string, value: string) => {
          if (name === key) draftWrites++;
          realStorage.setItem(name, value);
        },
        removeItem: (name: string) => realStorage.removeItem(name),
      },
    });
    try {
      mount(<TaskForm projects={[initialized]} editing={editing} onSaved={noop} onClose={noop} />);
      await settle();
      check(failedReads === 1 && draftWrites === 0 && realStorage.getItem(key) === original,
        "mount autosaved fallback fields over the unread draft");
      field("Title", "Newer in-memory title");
      field("Description", "Newer in-memory description");
      field("Acceptance criteria", "Newer in-memory criterion");
      change(findSelect("Priority"), "-1");
      click(editing ? "Save changes" : "Save draft");
      await settle();
      check(requests === 0 && draftWrites === 0 && realStorage.getItem(key) === original,
        "editing or saving replaced unread text or dispatched before recovery");
      click("Retry loading saved draft");
      await settle();
      check(findField("Title").value === "Newer in-memory title" &&
        realStorage.getItem(key) === original && draftWrites === 0,
        "rereading replaced the newer form or the original saved bytes");
      click("Restore saved draft");
      await settle();
      const restored = JSON.parse(realStorage.getItem(key)!);
      check(findField("Title").value === saved.title &&
        findField("Description").value === saved.description &&
        findField("Acceptance criteria").value === saved.criteria &&
        findSelect("Priority").value === "1" &&
        JSON.stringify(restored.workflowChoice) === JSON.stringify(saved.workflowChoice) &&
        JSON.stringify(restored.singleAgentChoice) === JSON.stringify(saved.singleAgentChoice) &&
        document.body.textContent?.includes("Newer in-memory title"),
        "explicit restoration lost the original fields or discarded the newer copy");
      click("Restore newer edits");
      await settle();
      const retained = JSON.parse(realStorage.getItem(key)!);
      check(findField("Title").value === "Newer in-memory title" &&
        findField("Description").value === "Newer in-memory description" &&
        findField("Acceptance criteria").value === "Newer in-memory criterion" &&
        findSelect("Priority").value === "-1" && retained.title === "Newer in-memory title" &&
        retained.criteria === "Newer in-memory criterion" && requests === 0,
        "explicit return to newer edits failed to preserve and autosave them");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: realStorage });
      realStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (const editing of [undefined, task]) {
  for (const scenario of ["normal read", "absent after failed read", "explicit replacement", "persistent denial"] as const) {
    Deno.test(`Task draft recovery ${scenario} ${editing ? "edit" : "new"}`, async () => {
      const realStorage = localStorage;
      realStorage.clear();
      const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
      const saved = {
        project_id: initialized.id,
        title: "Stored original",
        description: "Stored description",
        criteria: "Stored criterion",
        priority: 1,
        ready: false,
        workspace_mode: "isolated_worktree",
        roles: {},
        roleOverrides: {},
      };
      const original = JSON.stringify(saved, null, 2);
      if (scenario !== "absent after failed read") realStorage.setItem(key, original);
      const unsafeRequest = "Preserve this unread request";
      if (scenario === "persistent denial") realStorage.setItem(`${key}.operation`, unsafeRequest);
      let draftReads = 0;
      let writes = 0;
      let storageDenied = scenario === "persistent denial";
      let requests = 0;
      globalThis.fetch = (async () => {
        requests++;
        return new Response("{}");
      }) as typeof fetch;
      Object.defineProperty(globalThis, "localStorage", {
        configurable: true,
        writable: true,
        value: {
          getItem: (name: string) => {
            if (name === key) draftReads++;
            if (storageDenied || (name === key && draftReads === 1 && scenario !== "normal read")) {
              throw new DOMException("read denied", "SecurityError");
            }
            return realStorage.getItem(name);
          },
          setItem: (name: string, value: string) => {
            if (storageDenied) throw new DOMException("write denied", "SecurityError");
            writes++;
            realStorage.setItem(name, value);
          },
          removeItem: (name: string) => realStorage.removeItem(name),
        },
      });
      try {
        mount(<TaskForm projects={[initialized]} editing={editing} onSaved={noop} onClose={noop} />);
        if (scenario === "normal read") {
          check(findField("Title").value === saved.title &&
            findField("Description").value === saved.description &&
            findField("Acceptance criteria").value === saved.criteria &&
            !document.querySelector('[aria-label="Saved draft recovery"]'),
            "a healthy saved draft did not restore normally");
          field("Description", "Normal autosave");
          await settle();
          check(JSON.parse(realStorage.getItem(key)!).description === "Normal autosave",
            "normal-read control stopped autosaving");
          return;
        }
        field("Title", "Keep my newer text");
        field("Description", "Keep my newer description");
        check(writes === 0 && realStorage.getItem(key) === (scenario === "absent after failed read" ? null : original),
          "failed read was treated as permission to overwrite or as confirmed absence");
        if (scenario === "absent after failed read") {
          click("Retry loading saved draft");
          await settle();
          check(!document.querySelector('[aria-label="Saved draft recovery"]') &&
            JSON.parse(realStorage.getItem(key)!).title === "Keep my newer text",
            "confirmed absence did not resume autosaving the current form");
        } else if (scenario === "explicit replacement") {
          click("Replace saved draft with current form");
          await settle();
          check(!document.querySelector('[aria-label="Saved draft recovery"]') &&
            JSON.parse(realStorage.getItem(key)!).title === "Keep my newer text" &&
            findField("Description").value === "Keep my newer description",
            "explicit replacement failed or discarded the current form");
          field("Description", "Replacement autosave");
          await settle();
          check(JSON.parse(realStorage.getItem(key)!).description === "Replacement autosave",
            "explicit replacement did not resume autosave");
        } else {
          click("Retry loading saved draft");
          await settle();
          click("Replace saved draft with current form");
          await settle();
          click(editing ? "Save changes" : "Save draft");
          await settle();
          check(realStorage.getItem(key) === original && writes === 0 && requests === 0 &&
            findField("Title").value === "Keep my newer text" &&
            !!document.querySelector('[aria-label="Saved draft recovery"]'),
            "persistent denial lost either draft, cleared recovery, or sent a request");
          storageDenied = false;
          field("Description", "Still held after storage recovers");
          check(realStorage.getItem(key) === original && writes === 0,
            "storage recovery allowed typing to overwrite the unread copy");
          click("Retry loading saved draft");
          await settle();
          check(realStorage.getItem(key) === original && findField("Title").value === "Keep my newer text",
            "successful reread replaced either copy before a decision");
          click("Replace saved draft with current form");
          await settle();
          click(editing ? "Save changes" : "Save draft");
          await settle();
          check(realStorage.getItem(`${key}.operation`) === unsafeRequest && requests === 0 &&
            JSON.parse(realStorage.getItem(key)!).description === "Still held after storage recovers" &&
            document.body.textContent?.includes("Saved task requests could not be read safely"),
            "draft recovery bypassed the independent request identity safety check");
        }
        check(requests === 0, "local draft recovery sent a task request");
      } finally {
        unmount();
        Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: realStorage });
        realStorage.clear();
        globalThis.fetch = nativeFetch;
      }
    });
  }
}

Deno.test("Audit denied storage preserves navigation and keeps unsafe task requests unsent", async () => {
  const realStorage = localStorage;
  realStorage.clear();
  const priorEnvironment = { ...liveEnvironment };
  const live = liveHarness();
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  let writes = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      if (init?.body) writes++;
      return new Response("{}");
    }) as typeof fetch;
  const denied = () => {
    throw new DOMException("denied", "SecurityError");
  };
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    writable: true,
    value: {
      getItem: denied,
      setItem: denied,
      removeItem: denied,
      key: denied,
      get length() {
        return denied();
      },
    },
  });
  try {
    mount(
      <AppErrorBoundary>
        <App />
      </AppErrorBoundary>,
    );
    await settle();
    live.reads[0].resolve({
      ...snapshotAt("service-a", "1"),
      projects: [initialized],
    });
    await settle();
    click("Tasks");
    click("New task");
    field("Title", "Keep this text");
    click("Save draft");
    await settle();
    check(
      !document.body.textContent?.includes("The dashboard stopped working") &&
        document.body.textContent?.includes(
          "could not read your saved draft",
        ) && findField("Title").value === "Keep this text" && writes === 0,
      "denied storage crashed the dashboard, lost text, or dispatched a request",
    );
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value: realStorage,
    });
    realStorage.clear();
    globalThis.fetch = nativeFetch;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
  }
});

Deno.test("Audit quota failure leaves draft usable and gates request dispatch", async () => {
  const realStorage = localStorage;
  realStorage.clear();
  let requests = 0;
  globalThis.fetch = (async () => {
    requests++;
    return new Response("{}");
  }) as typeof fetch;
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    writable: true,
    value: {
      getItem: (key: string) => realStorage.getItem(key),
      setItem: () => {
        throw new DOMException("quota exceeded", "QuotaExceededError");
      },
      removeItem: (key: string) => realStorage.removeItem(key),
      key: (index: number) => realStorage.key(index),
      get length() {
        return realStorage.length;
      },
    },
  });
  try {
    mount(
      <AppErrorBoundary>
        <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />
      </AppErrorBoundary>,
    );
    field("Title", "Unsaved but retained");
    click("Save draft");
    await settle();
    check(
      requests === 0 && findField("Title").value === "Unsaved but retained" &&
        document.body.textContent?.includes("Nothing new was sent") &&
        document.body.textContent?.includes(
          "could not save your draft locally",
        ),
      "quota failure dispatched a mutation or replaced the form",
    );
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      writable: true,
      value: realStorage,
    });
    realStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit transport preserves explicit unknown mutation outcome on server failure", async () => {
  globalThis.fetch =
    (async () =>
      new Response(
        JSON.stringify({
          error: "Worker stopped before responding",
          operation_id: "unknown-operation",
          outcome_unknown: true,
        }),
        { status: 503 },
      )) as typeof fetch;
  try {
    let mutation: unknown;
    try {
      await command({ kind: "create_task", operation_id: "unknown-operation" });
    } catch (cause) {
      mutation = cause;
    }
    check(
      mutation instanceof ApiError && mutation.ambiguous &&
        mutation.operationId === "unknown-operation",
      "explicit server uncertainty became a definitive mutation refusal",
    );
    let read: unknown;
    try {
      await getState();
    } catch (cause) {
      read = cause;
    }
    check(
      read instanceof ApiError && !read.ambiguous,
      "a read failure was classified as a mutation",
    );
  } finally {
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit malformed saved task requests survive attempted saves and remounts", async () => {
  const requests: unknown[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(init?.body);
      return new Response(JSON.stringify({ result: { state: "updated" } }));
    }) as typeof fetch;
  try {
    for (const editing of [undefined, task]) {
      const key = editing
        ? `agenticjira.edit.${editing.id}.operation`
        : "agenticjira.new-task.operation";
      for (
        const stored of [
          "null",
          "",
          JSON.stringify({ body: "not JSON", id: "original-request" }),
          JSON.stringify({
            body: JSON.stringify({ kind: "unrecognized_request" }),
            id: "original-request",
          }),
          JSON.stringify({
            body: JSON.stringify({
              kind: editing ? "update_task" : "create_task",
              title: "Incomplete",
            }),
            id: "original-request",
          }),
        ]
      ) {
        localStorage.clear();
        localStorage.setItem(key, stored);
        for (let remount = 0; remount < 2; remount++) {
          mount(
            <TaskForm
              projects={[initialized]}
              editing={editing}
              onSaved={noop}
              onClose={noop}
            />,
          );
          field("Title", "Preserve the earlier request");
          click(editing ? "Save changes" : "Save draft");
          await settle();
          check(
            requests.length === 0 && localStorage.getItem(key) === stored &&
              document.body.textContent?.includes(
                "Saved task requests could not be read safely",
              ),
            "an invalid saved request was replaced, dispatched, or silently ignored",
          );
          unmount();
        }
      }
    }
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Audit a valid saved task edit reuses its original identity", async () => {
  localStorage.clear();
  const key = `agenticjira.edit.${task.id}.operation`;
  const body = {
    kind: "update_task",
    task_id: task.id,
    expected_version: task.version,
    title: task.title,
    description: task.description,
    acceptance_criteria: task.acceptance_criteria,
    priority: task.priority,
    manual_order: task.manual_order,
    role_overrides: null,
  };
  localStorage.setItem(
    key,
    JSON.stringify({ body: JSON.stringify(body), id: "original-edit" }),
  );
  const requests: Record<string, unknown>[] = [];
  let saved = 0;
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      requests.push(JSON.parse(String(init?.body)));
      return new Response(JSON.stringify({ result: { state: "updated" } }));
    }) as typeof fetch;
  try {
    mount(
      <TaskForm
        projects={[initialized]}
        editing={task}
        onSaved={() => saved++}
        onClose={noop}
      />,
    );
    click("Save changes");
    await settle();
    check(
      requests.length === 1 && saved === 1 &&
        JSON.stringify(requests[0]) ===
          JSON.stringify({ ...body, operation_id: "original-edit" }) &&
        localStorage.getItem(key) === null,
      "a valid stored edit was blocked or replaced with a new operation identity",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Board Edit opens an unstarted Single agent draft with null role overrides and saves only its fields", async () => {
  localStorage.clear();
  localStorage.setItem("agenticjira.page", "board");
  localStorage.setItem("agenticjira.project", initialized.id);
  const priorEnvironment = { ...liveEnvironment };
  const live = liveHarness();
  liveEnvironment.transport = live.environment.transport;
  liveEnvironment.scheduler = live.environment.scheduler;
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return new Response(JSON.stringify({ result: { state: "updated" } }));
  }) as typeof fetch;
  // The draft stays pinned to the older C1 while a newer C2 is approved.
  const [pinnedConfig] = singleAgentExecution.configurations;
  const execution: ProjectExecution = {
    ...singleAgentExecution,
    configurations: [{ ...pinnedConfig, id: "cfg-2", revision: 3, content_hash: "config-hash-2" }, pinnedConfig],
  };
  const started = singleAgentTask(singleAgentRun());
  const draft: Task = {
    ...started, lifecycle: "backlog", active_attempt: undefined, role_overrides: null,
    description: "Keep this description", acceptance_criteria: ["first", "second"], priority: 1,
    workflow: { ...started.workflow!, workspace_mode: "isolated_worktree", check_ids: ["check-1"],
      admission_state: "draft", run: null },
  };
  const snapshot = (revision: string, shown: Task) =>
    snapshotAt("sa-edit", revision, { projects: [initialized], tasks: [shown], workflow_execution: [execution] });
  const commands = () => requests.filter((body) => "kind" in body);
  const openEdit = async (expected: Task) => {
    act(() => document.querySelector<HTMLButtonElement>(".card-edit")!.click());
    await settle();
    check(
      !document.body.textContent?.includes("The dashboard stopped working") &&
        findField("Title").value === expected.title &&
        findField("Description").value === expected.description &&
        findField("Acceptance criteria").value === "first\nsecond" &&
        findSelect("Priority").value === "1" &&
        document.body.textContent?.includes("Workspace: Isolated worktree"),
      "Board Edit crashed on null role overrides or lost the draft's fields",
    );
  };
  try {
    mount(<AppErrorBoundary><App /></AppErrorBoundary>);
    await settle();
    live.reads[0].resolve(snapshot("1", draft));
    await settle();
    await openEdit(draft);
    field("Title", "Renamed draft");
    click("Save changes");
    for (let index = 0; index < 3; index++) await settle();
    const [sent, ...extra] = commands();
    const { operation_id, ...update } = sent ?? {};
    check(
      !extra.length && typeof operation_id === "string" &&
        JSON.stringify(update) === JSON.stringify({
          kind: "update_task",
          task_id: draft.id,
          expected_version: draft.version,
          title: "Renamed draft",
          description: draft.description,
          acceptance_criteria: draft.acceptance_criteria,
          priority: draft.priority,
          manual_order: draft.manual_order,
          role_overrides: null,
        }),
      `saving sent other than one field-only versioned update: ${JSON.stringify(commands())}`,
    );
    check(live.reads.length > 1, "saving did not reload the board");
    const saved: Task = { ...draft, title: "Renamed draft", version: draft.version + 1 };
    live.reads.at(-1)!.resolve(snapshot("2", saved));
    await settle();
    await openEdit(saved);
    check(commands().length === 1, "reopening Edit sent a workflow, Queue task, or launch request");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    liveEnvironment.transport = priorEnvironment.transport;
    liveEnvironment.scheduler = priorEnvironment.scheduler;
    localStorage.clear();
  }
});

Deno.test("Audit malformed workflow identity storage is preserved without dispatch", async () => {
  const editing: Task = {
    ...singleAgentTask(singleAgentRun()),
    lifecycle: "ready",
    active_attempt: undefined,
  };
  const key = `llmrelay.checkout.operations.${editing.id}`;
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch =
    (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      return workflowResult(body);
    }) as typeof fetch;
  const form = () => (
    <TaskForm
      projects={[initialized]}
      editing={editing}
      workflowExecution={[singleAgentExecution]}
      onSaved={noop}
      onClose={noop}
    />
  );
  const validIdentity = {
    body: JSON.stringify({ kind: "set_task_workflow", operation_id: "" }),
    id: "original-workspace",
  };
  try {
    for (
      const stored of [
        "null",
        "",
        "{}",
        "[null]",
        JSON.stringify([["workspace", { body: "{}", id: 7 }]]),
        JSON.stringify([["workspace", validIdentity, "unexpected"]]),
        JSON.stringify([["workspace", validIdentity], ["workspace", {
          ...validIdentity,
          id: "other",
        }]]),
        JSON.stringify([["unrelated", validIdentity], ["workspace", {
          body: "{}",
        }]]),
        ...[
          "{",
          "null",
          "7",
          '"request"',
          "[]",
          "{}",
          JSON.stringify({ operation_id: "" }),
          JSON.stringify({ kind: "set_task_workflow" }),
          JSON.stringify({ kind: "", operation_id: "" }),
          JSON.stringify({ kind: "set_task_workflow", operation_id: null }),
        ].map((body) =>
          JSON.stringify([["workspace", { ...validIdentity, body }]])
        ),
      ]
    ) {
      localStorage.clear();
      localStorage.setItem(key, stored);
      for (let remount = 0; remount < 2; remount++) {
        mount(form());
        act(() => choiceFor("Main checkout").click());
        click("Save workspace mode only");
        await settle();
        click("Save workspace mode only");
        await settle();
        check(
          requests.length === 0 && localStorage.getItem(key) === stored &&
            document.body.textContent?.includes(
              "Saved requests could not be read safely",
            ),
          "malformed workflow identities were skipped, overwritten, or dispatched",
        );
        unmount();
      }
    }
    localStorage.clear();
    mount(form());
    act(() => choiceFor("Main checkout").click());
    click("Save workspace mode only");
    await settle();
    check(
      requests.length === 1 &&
        workflowCommands(requests)[0]?.kind === "set_task_workflow",
      "absent recovery storage was incorrectly treated as corruption",
    );
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

for (const transition of ["single-agent", "main-checkout", "isolated-worktree"] as const) {
  Deno.test(`Task completion preserves changed creation intent: ${transition}`, async () => {
    localStorage.clear();
    const requests: Record<string, unknown>[] = [];
    let saved = 0;
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (requests.length === 1) throw new TypeError("response lost after commit");
      return body.kind === "workflow" ? workflowResult(body)
        : new Response(JSON.stringify({ result: { entity_id: "original", version: 1 } }));
    }) as typeof fetch;
    const form = () => <TaskForm projects={[initialized]}
      workflowExecution={[{ ...singleAgentExecution, default_family: "trip" }]}
      onSaved={() => saved++} onClose={noop} />;
    try {
      mount(form());
      field("Title", "Same title, different execution");
      if (transition === "isolated-worktree") act(() => choiceFor("Main checkout").click());
      click("Save draft");
      await settle();
      if (transition === "single-agent") {
        act(() => choiceFor("Single agent · choose a preset").click());
        change(findSelect("Agent profile"), "prof-rev-1");
        act(() => choiceFor("Unit tests pass").click());
      } else {
        act(() => choiceFor(transition === "main-checkout" ? "Main checkout" : "Isolated worktree").click());
      }
      await settle();
      const edited = localStorage.getItem("agenticjira.new-task");
      click("Retry exact unresolved create");
      await settle();
      check(requests.length === 2 && JSON.stringify(requests[0]) === JSON.stringify(requests[1]) && saved === 1,
        "reconciliation changed the original command or did not complete");
      check(localStorage.getItem("agenticjira.new-task") === edited,
        "reconciliation deleted the newer workflow or workspace draft");
      mount(form());
      check(transition === "single-agent"
        ? choiceFor("Single agent · choose a preset").checked && findSelect("Agent profile").value === "prof-rev-1" && choiceFor("Unit tests pass").checked
        : choiceFor(transition === "main-checkout" ? "Main checkout" : "Isolated worktree").checked,
        "the newer execution choices did not survive remount");
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (const action of ["exact-create", "workspace"] as const) {
  Deno.test(`Task completion retains unsaved fields after ${action} success`, async () => {
    const storage = localStorage;
    storage.clear();
    const editing = action === "workspace" ? { ...task, lifecycle: "backlog", active_attempt: undefined } : undefined;
    const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
    let denyDraftWrites = false;
    let saved = 0;
    const requests: Record<string, unknown>[] = [];
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
      getItem: (name: string) => storage.getItem(name),
      setItem: (name: string, value: string) => {
        if (name === key && denyDraftWrites) throw new DOMException("quota", "QuotaExceededError");
        storage.setItem(name, value);
      },
      removeItem: (name: string) => storage.removeItem(name),
    } });
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (action === "exact-create" && requests.length === 1) throw new TypeError("response lost after commit");
      return body.kind === "workflow" ? workflowResult(body)
        : new Response(JSON.stringify({ result: { entity_id: "original", version: 1 } }));
    }) as typeof fetch;
    const form = () => <TaskForm projects={[initialized]} editing={editing}
      workflowExecution={[{ ...singleAgentExecution, default_family: "trip" }]}
      onSaved={() => saved++} onClose={noop} />;
    try {
      mount(form());
      await settle();
      if (action === "exact-create") {
        field("Title", "Original submitted text");
        click("Save draft");
        await settle();
      }
      denyDraftWrites = true;
      field("Title", "Newer text only in memory");
      if (action === "workspace") act(() => choiceFor("Main checkout").click());
      click(action === "workspace" ? "Save workspace mode only" : "Retry exact unresolved create");
      await settle();
      const requestCount = requests.length;
      check(saved === 0 && findField("Title").value === "Newer text only in memory" &&
        document.body.textContent?.includes("already saved"),
        "successful recovery closed the form or lost unsaved fields");
      click("Finish saving locally");
      await settle();
      check(saved === 0 && requests.length === requestCount,
        "failed local completion closed the form or repeated a server mutation");
      denyDraftWrites = false;
      click("Finish saving locally");
      await settle();
      check(saved === 1 && requests.length === requestCount &&
        JSON.parse(storage.getItem(key)!).title === "Newer text only in memory",
        "local recovery failed to preserve fields or sent another mutation");
      mount(form());
      check(findField("Title").value === "Newer text only in memory", "newer fields did not survive remount");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
      storage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (const replay of [false, true]) {
  Deno.test(`Task completion keeps identity when draft cleanup fails after ${replay ? "replay" : "create"}`, async () => {
    const storage = localStorage;
    storage.clear();
    const key = "agenticjira.new-task";
    let refuseDraftRemoval = true;
    let saved = 0;
    const requests: Record<string, unknown>[] = [];
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
      getItem: (name: string) => storage.getItem(name),
      setItem: (name: string, value: string) => storage.setItem(name, value),
      removeItem: (name: string) => {
        if (name === key && refuseDraftRemoval) throw new DOMException("temporary denial", "SecurityError");
        storage.removeItem(name);
      },
    } });
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (replay && requests.length === 1) throw new TypeError("response lost after commit");
      return new Response(JSON.stringify({ result: { entity_id: "original", version: 1 } }));
    }) as typeof fetch;
    const form = () => <TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />;
    try {
      mount(form());
      field("Title", "Create only once");
      click("Save draft");
      await settle();
      if (replay) {
        click("Retry exact unresolved create");
        await settle();
      }
      check(saved === 0 && storage.getItem(key) !== null && storage.getItem(`${key}.operation`) !== null,
        "partial cleanup orphaned a submitted draft or closed the form");
      const count = requests.length;
      click("Save draft");
      await settle();
      check(requests.length === count, "a completed create dispatched a new request while local cleanup was pending");
      mount(form());
      refuseDraftRemoval = false;
      click("Retry exact unresolved create");
      await settle();
      check(saved === 1 && requests.every((request) => request.operation_id === requests[0].operation_id) &&
        storage.getItem(key) === null && storage.getItem(`${key}.operation`) === null,
        "remount recovery created a second task or failed to clean the original identity");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
      storage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (const action of ["create", "exact-create", "edit", "workspace"] as const) {
  Deno.test(`Task completion preserves the recovered newer copy after ${action}`, async () => {
    const storage = localStorage;
    storage.clear();
    const editing = action === "create" || action === "exact-create" ? undefined : { ...task, lifecycle: "backlog", active_attempt: undefined };
    const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
    storage.setItem(key, JSON.stringify({ project_id: initialized.id, title: "Original saved draft",
      description: "Original description", criteria: "", priority: 0, ready: false,
      workspace_mode: "isolated_worktree", roles: {}, roleOverrides: {} }));
    if (action === "exact-create") storage.setItem(`${key}.operation`, JSON.stringify({
      id: "original-create",
      body: JSON.stringify({ kind: "create_task", project_id: initialized.id, title: "Original saved draft",
        description: "Original description", acceptance_criteria: [], priority: 0, ready: false, role_overrides: {} }),
    }));
    let failedRead = false;
    let saved = 0;
    const requests: Record<string, unknown>[] = [];
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
      getItem: (name: string) => {
        if (name === key && !failedRead) {
          failedRead = true;
          throw new DOMException("temporary read denial", "SecurityError");
        }
        return storage.getItem(name);
      },
      setItem: (name: string, value: string) => storage.setItem(name, value),
      removeItem: (name: string) => storage.removeItem(name),
    } });
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      return body.kind === "workflow" ? workflowResult(body)
        : new Response(JSON.stringify({ result: { entity_id: "original", version: 1 } }));
    }) as typeof fetch;
    try {
      mount(<TaskForm projects={[initialized]} editing={editing}
        workflowExecution={[{ ...singleAgentExecution, default_family: "trip" }]}
        onSaved={() => saved++} onClose={noop} />);
      field("Title", "Recovered newer copy");
      field("Description", "Text that must survive completion");
      click("Retry loading saved draft");
      await settle();
      click("Restore saved draft");
      await settle();
      if (action === "workspace") act(() => choiceFor("Main checkout").click());
      click(action === "workspace" ? "Save workspace mode only" : action === "exact-create"
        ? "Retry exact unresolved create" : editing ? "Save changes" : "Save draft");
      await settle();
      check(saved === 0 && document.body.textContent?.includes("Recovered newer copy") && requests.length === 1,
        "successful save closed the form and destroyed its recovered newer copy");
      click("Restore newer edits");
      click("Finish saving locally");
      await settle();
      check(saved === 1 && requests.length === 1 && JSON.parse(storage.getItem(key)!).title === "Recovered newer copy",
        "finishing recovery lost the newer copy or sent it as an unintended task mutation");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
      storage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

Deno.test("Task completion preserves fields edited while the workspace request is pending", async () => {
  const storage = localStorage;
  storage.clear();
  const editing = { ...task, lifecycle: "backlog", active_attempt: undefined };
  const key = `agenticjira.edit.${editing.id}`;
  let denyDraftWrites = false;
  let saved = 0;
  let respond: (response: Response) => void = noop;
  const requests: Record<string, unknown>[] = [];
  Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
    getItem: (name: string) => storage.getItem(name),
    setItem: (name: string, value: string) => {
      if (name === key && denyDraftWrites) throw new DOMException("quota", "QuotaExceededError");
      storage.setItem(name, value);
    },
    removeItem: (name: string) => storage.removeItem(name),
  } });
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>((resolve) => { respond = resolve; });
  }) as typeof fetch;
  try {
    mount(<TaskForm projects={[initialized]} editing={editing} workflowExecution={[singleAgentExecution]}
      onSaved={() => saved++} onClose={noop} />);
    act(() => choiceFor("Main checkout").click());
    click("Save workspace mode only");
    await settle();
    denyDraftWrites = true;
    field("Description", "Typed while the workspace save was pending");
    respond(workflowResult(requests[0]));
    await settle();
    check(saved === 0 && findField("Description").value === "Typed while the workspace save was pending",
      "workspace completion used stale render state and closed over newer unsaved fields");
    denyDraftWrites = false;
    click("Finish saving locally");
    await settle();
    check(saved === 1 && requests.length === 1 &&
      JSON.parse(storage.getItem(key)!).description === "Typed while the workspace save was pending",
      "local completion failed to persist the latest in-memory fields");
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

for (const action of ["exact-create", "workspace"] as const) {
  Deno.test(`Task completion recovers another window's unsent draft after ${action}`, async () => {
    localStorage.clear();
    const editing = action === "workspace"
      ? { ...task, lifecycle: "backlog", active_attempt: undefined }
      : undefined;
    const key = editing ? `agenticjira.edit.${editing.id}` : "agenticjira.new-task";
    const requests: Record<string, unknown>[] = [];
    let saved = 0;
    let respond: (response: Response) => void = noop;
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(body);
      if (action === "exact-create" && requests.length === 1) {
        throw new TypeError("response lost after commit");
      }
      return await new Promise<Response>((resolve) => { respond = resolve; });
    }) as typeof fetch;
    try {
      mount(<TaskForm projects={[initialized]} editing={editing}
        workflowExecution={[{ ...singleAgentExecution, default_family: "trip" }]}
        onSaved={() => saved++} onClose={noop} />);
      if (action === "exact-create") {
        field("Title", "Original submitted task");
        click("Save draft");
        await settle();
      }
      field("Title", "This window's newer draft");
      if (editing) act(() => choiceFor("Main checkout").click());
      click(editing ? "Save workspace mode only" : "Retry exact unresolved create");
      await settle();
      const operation = localStorage.getItem(`${key}.operation`);
      const otherDraft = JSON.stringify({
        ...JSON.parse(localStorage.getItem(key)!),
        title: "Other window's unsent title",
        description: "Other window's unsent description",
      }, null, 2);
      // The other window only autosaves fields; it neither replaces nor creates an operation.
      localStorage.setItem(key, otherDraft);
      respond(editing ? workflowResult(requests.at(-1)!)
        : new Response(JSON.stringify({ result: { entity_id: "original", version: 1 } })));
      await settle();
      const requestCount = requests.length;
      check(saved === 0 && localStorage.getItem(key) === otherDraft &&
        localStorage.getItem(`${key}.operation`) === operation &&
        findField("Title").value === "This window's newer draft" &&
        document.body.textContent?.includes("Other window's unsent title") &&
        !!document.querySelector('[aria-label="Saved draft recovery"]'),
        "completion overwrote an unsent cross-window draft, lost this form, or cleared its request");
      field("Description", "Still editable while the conflict is held");
      click("Finish saving locally");
      await settle();
      check(saved === 0 && requests.length === requestCount &&
        localStorage.getItem(key) === otherDraft &&
        localStorage.getItem(`${key}.operation`) === operation,
        "typing or local completion overwrote the conflicting draft before an explicit choice");
      if (editing) {
        click("Restore saved draft");
        await settle();
        check(findField("Title").value === "Other window's unsent title" &&
          document.body.textContent?.includes("This window's newer draft") &&
          document.body.textContent?.includes("Still editable while the conflict is held"),
          "restoring the other window's copy discarded this window's newer fields");
        click("Finish saving locally");
        await settle();
        check(saved === 0, "completion discarded the retained alternate copy");
        click("Restore newer edits");
      } else {
        click("Replace saved draft with current form");
        await settle();
      }
      click("Finish saving locally");
      await settle();
      const retained = JSON.parse(localStorage.getItem(key)!);
      check(saved === 1 && requests.length === requestCount &&
        retained.title === "This window's newer draft" &&
        retained.description === "Still editable while the conflict is held" &&
        localStorage.getItem(`${key}.operation`) === null,
        "explicit recovery lost the chosen fields, failed to finish, or sent another mutation");
    } finally {
      unmount();
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

Deno.test("Task windows hold a foreign unresolved create before stale submission and reconcile it after remount", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  const requests: Record<string, unknown>[] = [];
  let rejectOriginal: (cause: Error) => void = noop;
  let saved = 0;
  const form = () => <TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    if (requests.length === 1) return await new Promise<Response>((_resolve, reject) => { rejectOriginal = reject; });
    return new Response(JSON.stringify({ result: { entity_id: "original-task", version: 1 } }));
  }) as typeof fetch;
  try {
    mount(form());
    field("Title", "Original task");
    await settle();
    mount(<><section data-window="a">{form()}</section><section data-window="b">{form()}</section></>);
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    click("Save draft", a);
    await settle();
    const original = localStorage.getItem(`${key}.operation`);
    const savedDraft = localStorage.getItem(key);
    click("Save draft", b);
    await settle();
    check(requests.length === 1 && localStorage.getItem(`${key}.operation`) === original &&
      localStorage.getItem(key) === savedDraft && b.textContent?.includes("Another window saved a task request"),
      "stale submission replaced the foreign request or sent a second create");
    rejectOriginal(new TypeError("response lost after commit"));
    await settle();
    change(findField("Title", b), "This window's next task");
    click("Save draft", b);
    click("Retry exact unresolved create", b);
    await settle();
    check(requests.length === 1 && localStorage.getItem(`${key}.operation`) === original &&
      localStorage.getItem(key) === savedDraft && findField("Title", b).value === "This window's next task",
      "typing or retrying while recovery was held lost either copy or sent a request");
    click("Replace saved draft with current form", b);
    await settle();
    mount(form());
    check(findField("Title").value === "This window's next task" &&
      document.body.textContent?.includes("Retry exact unresolved create"),
      "remount lost the local draft or the original unresolved identity");
    click("Save draft");
    await settle();
    check(requests.length === 1, "an edited draft bypassed the original unresolved create");
    click("Retry exact unresolved create");
    await settle();
    check(requests.length === 2 && JSON.stringify(requests[0]) === JSON.stringify(requests[1]) && saved === 1 &&
      JSON.parse(localStorage.getItem(key)!).title === "This window's next task" &&
      localStorage.getItem(`${key}.operation`) === null &&
      localStorage.getItem(`${key}.operation.${requests[0].operation_id}`) === null,
      "reconciliation changed identity, lost the chosen draft, or failed to clean its own records");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task windows hold a foreign autosaved draft until an explicit choice", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  let requests = 0;
  globalThis.fetch = (async () => { requests++; return new Response("{}"); }) as typeof fetch;
  const form = () => <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />;
  try {
    mount(<><section data-window="a">{form()}</section><section data-window="b">{form()}</section></>);
    await settle();
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    change(findField("Title", a), "Window A's unsent task");
    await settle();
    const foreignDraft = localStorage.getItem(key);
    change(findField("Title", b), "Window B's unsent task");
    await settle();
    check(localStorage.getItem(key) === foreignDraft && findField("Title", b).value === "Window B's unsent task" &&
      b.textContent?.includes("Window A's unsent task") && !!b.querySelector('[aria-label="Saved draft recovery"]'),
      "ordinary autosave replaced a foreign draft or discarded this window's fields");
    click("Save draft", b);
    await settle();
    check(requests === 0 && localStorage.getItem(key) === foreignDraft,
      "a held autosave conflict submitted or overwrote the saved copy");
    click("Restore saved draft", b);
    await settle();
    check(findField("Title", b).value === "Window A's unsent task" && b.textContent?.includes("Window B's unsent task"),
      "restoring the saved copy discarded the other window's current edits");
    click("Restore newer edits", b);
    await settle();
    check(JSON.parse(localStorage.getItem(key)!).title === "Window B's unsent task" && requests === 0,
      "explicit recovery could not save the chosen local draft without a mutation");
    mount(form());
    check(findField("Title").value === "Window B's unsent task", "the explicitly chosen draft did not survive remount");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task windows wait for the storage lock, so a second save observes the first create and sends nothing", async () => {
  const storage = localStorage;
  storage.clear();
  const key = "agenticjira.new-task";
  const requests: Record<string, unknown>[] = [];
  let interleave = false;
  let competingSave: HTMLButtonElement | undefined;
  const form = () => <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
    getItem: (name: string) => storage.getItem(name),
    setItem: (name: string, value: string) => {
      if (interleave && name.startsWith(`${key}.operation.`)) {
        interleave = false;
        // A has checked ownership but has not published its request yet.
        competingSave!.click();
      }
      storage.setItem(name, value);
    },
    removeItem: (name: string) => storage.removeItem(name),
    key: (index: number) => storage.key(index),
    get length() { return storage.length; },
  } });
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>(() => {});
  }) as typeof fetch;
  try {
    mount(form());
    field("Title", "One intentional request");
    await settle();
    mount(<><section data-window="a">{form()}</section><section data-window="b">{form()}</section></>);
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    competingSave = [...b.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === "Save draft");
    interleave = true;
    click("Save draft", a);
    await settle();
    const retainedKeys = Array.from({ length: storage.length }, (_, index) => storage.key(index))
      .filter((name) => name?.startsWith(`${key}.operation.`));
    const published = storage.getItem(`${key}.operation`);
    check(requests.length === 1 && !interleave && retainedKeys.length === 1 &&
      published === storage.getItem(`${key}.operation.${requests[0].operation_id}`) &&
      b.textContent?.includes("Another window saved a task request") &&
      b.textContent.includes("Retry exact unresolved create"),
      "the waiting window sent a second create or did not observe the first retained request");
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task windows replay and settle each retained pre-upgrade create independently", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  const createBody = (title: string) => JSON.stringify({ kind: "create_task", project_id: initialized.id, title,
    description: "", acceptance_criteria: [], priority: 0, ready: false, role_overrides: {} });
  const older = { body: createBody("Older page create"), id: "older-page-create" };
  const newer = { body: createBody("Newer page create"), id: "newer-page-create" };
  // Pages without storage locks could each publish before seeing the other.
  localStorage.setItem(`${key}.operation.${older.id}`, JSON.stringify(older));
  localStorage.setItem(`${key}.operation.${newer.id}`, JSON.stringify(newer));
  localStorage.setItem(`${key}.operation`, JSON.stringify(newer));
  const requests: Record<string, unknown>[] = [];
  let saved = 0;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return new Response(JSON.stringify({ result: { entity_id: `task-${requests.length}`, version: 1 } }));
  }) as typeof fetch;
  const form = () => <TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />;
  try {
    mount(form());
    click("Retry exact unresolved create");
    await settle();
    check(saved === 1 && requests.length === 1 &&
      JSON.stringify(requests[0]) === JSON.stringify({ ...JSON.parse(newer.body), operation_id: newer.id }) &&
      localStorage.getItem(`${key}.operation`) === null &&
      localStorage.getItem(`${key}.operation.${newer.id}`) === null &&
      localStorage.getItem(`${key}.operation.${older.id}`) === JSON.stringify(older),
      "settling one retained create changed its request or removed the other page's record");
    mount(form());
    click("Retry exact unresolved create");
    await settle();
    check(saved === 2 && requests.length === 2 &&
      JSON.stringify(requests[1]) === JSON.stringify({ ...JSON.parse(older.body), operation_id: older.id }) &&
      localStorage.getItem(`${key}.operation.${older.id}`) === null,
      "the remaining retained create was not replayed exactly and settled");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Queued draft autosaves save the latest edit, hold a peer conflict, and are dropped when the form closes", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  const form = () => <TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />;
  try {
    mount(<><section data-window="a">{form()}</section><section data-window="b">{form()}</section></>);
    await settle();
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    const shared = localStorage.getItem(key);
    const release = holdStorageLock(key);
    change(findField("Title", a), "Window A first edit");
    change(findField("Title", a), "Window A latest edit");
    change(findField("Title", b), "Window B edit");
    check(localStorage.getItem(key) === shared, "an autosave wrote while another window held the storage lock");
    release();
    await settle();
    check(JSON.parse(localStorage.getItem(key)!).title === "Window A latest edit" &&
      findField("Title", b).value === "Window B edit" &&
      b.textContent?.includes("Window A latest edit") &&
      !!b.querySelector('[aria-label="Saved draft recovery"]'),
      "queued autosaves lost the latest edit, overwrote the peer copy, or discarded this window's text");

    mount(form());
    await settle();
    const saved = localStorage.getItem(key);
    const releaseAfterClose = holdStorageLock(key);
    field("Title", "Typed just before closing");
    unmount();
    releaseAfterClose();
    await settle();
    check(localStorage.getItem(key) === saved, "a closed form's queued autosave still wrote its draft");
  } finally {
    unmount();
    localStorage.clear();
  }
});

Deno.test("Successful completion and a peer's explicit draft replacement take turns under the storage lock", async () => {
  const storage = localStorage;
  storage.clear();
  const key = "agenticjira.new-task";
  const requests: Record<string, unknown>[] = [];
  let respond: (response: Response) => void = noop;
  let saved = 0;
  let interleave = false;
  let peerReplace: HTMLButtonElement | undefined;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
    getItem: (name: string) => {
      const value = storage.getItem(name);
      if (interleave && name === key) {
        interleave = false;
        // A has read the shared draft for completion but not yet removed it.
        peerReplace!.click();
      }
      return value;
    },
    setItem: (name: string, value: string) => storage.setItem(name, value),
    removeItem: (name: string) => storage.removeItem(name),
    key: (index: number) => storage.key(index),
    get length() { return storage.length; },
  } });
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>((resolve) => { respond = resolve; });
  }) as typeof fetch;
  const form = (onSaved: () => void) => <TaskForm projects={[initialized]} onSaved={onSaved} onClose={noop} />;
  try {
    mount(<><section data-window="a">{form(() => saved++)}</section><section data-window="b">{form(noop)}</section></>);
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    await settle();
    change(findField("Title", a), "Window A submitted task");
    await settle();
    change(findField("Title", b), "Window B unsent task");
    await settle();
    click("Save draft", a);
    await settle();
    peerReplace = [...b.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent === "Replace saved draft with current form");
    interleave = true;
    respond(new Response(JSON.stringify({ result: { entity_id: "AJ-a", version: 1 } })));
    await settle();
    check(saved === 1 && requests.length === 1 && !interleave &&
      storage.getItem(key) === null && storage.getItem(`${key}.operation`) === null &&
      findField("Title", b).value === "Window B unsent task" &&
      b.textContent?.includes("The saved draft changed again") &&
      !!b.querySelector('[aria-label="Saved draft recovery"]'),
      "completion and a peer replacement interleaved, losing the peer's chosen draft or redispatching");
    click("Retry loading saved draft", b);
    await settle();
    check(JSON.parse(storage.getItem(key)!).title === "Window B unsent task" && requests.length === 1,
      "the peer could not keep its draft after the completed save cleared storage");
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

for (const failure of ["missing", "rejected"] as const) {
  Deno.test(`Task form keeps its text and sends nothing when storage locks are ${failure}`, async () => {
    localStorage.clear();
    const key = "agenticjira.new-task";
    const savedDraft = JSON.stringify({ project_id: initialized.id, title: "Saved before locks failed",
      description: "", criteria: "", priority: 0, ready: false, workspace_mode: "isolated_worktree",
      roles: {}, roleOverrides: {} });
    localStorage.setItem(key, savedDraft);
    let requests = 0;
    globalThis.fetch = (async () => {
      requests++;
      return new Response("{}");
    }) as typeof fetch;
    installStorageLocks(failure === "missing" ? undefined : {
      request: () => Promise.reject(new DOMException("lock request refused", "SecurityError")),
    });
    try {
      mount(<TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />);
      field("Title", "Typed while locks are unavailable");
      await settle();
      click("Save draft");
      await settle();
      check(requests === 0 && localStorage.getItem(key) === savedDraft &&
        localStorage.getItem(`${key}.operation`) === null &&
        findField("Title").value === "Typed while locks are unavailable" &&
        document.body.textContent?.includes("could not coordinate saving your draft") &&
        document.body.textContent.includes("nothing was saved and no new request was sent"),
        "unavailable storage locks changed storage, sent a request, or gave no recovery guidance");
    } finally {
      unmount();
      installStorageLocks(storageLocks);
      localStorage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

Deno.test("Task completion keeps Finish saving locally when storage locks fail after a successful save", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  const requests: Record<string, unknown>[] = [];
  let respond: (response: Response) => void = noop;
  let saved = 0;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>((resolve) => { respond = resolve; });
  }) as typeof fetch;
  try {
    mount(<TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />);
    field("Title", "Saved once on the server");
    click("Save draft");
    await settle();
    const operation = localStorage.getItem(`${key}.operation`);
    installStorageLocks({
      request: () => Promise.reject(new DOMException("lock request refused", "SecurityError")),
    });
    respond(new Response(JSON.stringify({ result: { entity_id: "AJ-saved", version: 1 } })));
    await settle();
    check(saved === 0 && requests.length === 1 && operation !== null &&
      localStorage.getItem(`${key}.operation`) === operation &&
      document.body.textContent?.includes("could not coordinate browser storage") &&
      !!findButton("Finish saving locally"),
      "a lock failure after success lost the completed state or its local finish");
    installStorageLocks(storageLocks);
    click("Finish saving locally");
    await settle();
    check(saved === 1 && requests.length === 1 &&
      localStorage.getItem(key) === null && localStorage.getItem(`${key}.operation`) === null,
      "finishing locally after the lock recovered resent the task or kept its records");
  } finally {
    unmount();
    installStorageLocks(storageLocks);
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Workflow command journals keep concurrent windows' identities and rebind review to the observed request", async () => {
  const storage = localStorage;
  storage.clear();
  const journal = "llmrelay.workflow.commands.journal-task";
  const runners = new Map<string, WorkflowCommandRunner>();
  function JournalWindow({ name }: { name: string }) {
    runners.set(name, useWorkflowCommands(journal, noop));
    return null;
  }
  const verify = (taskId: string, version = 1) => (operation_id: string) => ({
    kind: "verify_main_checkout" as const, operation_id, task_id: taskId, expected_version: version,
  });
  const requests: Record<string, unknown>[] = [];
  const responses = new Map<string, { resolve: (response: Response) => void; reject: (cause: Error) => void }>();
  const sent = () => requests.map((request) => request.command as Record<string, unknown>);
  let interleave = false;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
    getItem: (name: string) => storage.getItem(name),
    setItem: (name: string, value: string) => {
      if (interleave && name === journal) {
        interleave = false;
        // Alpha has read the journal but not yet written its identity.
        void runners.get("b")!.submit("beta", verify("beta-task"));
      }
      storage.setItem(name, value);
    },
    removeItem: (name: string) => storage.removeItem(name),
  } });
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    const body = JSON.parse(String(init.body)) as Record<string, unknown>;
    requests.push(body);
    const taskId = String((body.command as Record<string, unknown>).task_id);
    return await new Promise<Response>((resolve, reject) => responses.set(taskId, { resolve, reject }));
  }) as typeof fetch;
  try {
    mount(<><JournalWindow name="a" /><JournalWindow name="b" /></>);
    interleave = true;
    act(() => {
      void runners.get("a")!.submit("alpha", verify("alpha-task"));
    });
    await settle();
    const published = new Map<string, { body: string; id: string }>(JSON.parse(storage.getItem(journal)!));
    check(!interleave && sent().length === 2 && ["alpha", "beta"].every((name) =>
      sent().some((command) => command.task_id === `${name}-task` && command.operation_id === published.get(name)?.id)),
      "one window's journal publication overwrote the other's retained identity");
    const betaId = published.get("beta")!.id;
    responses.get("alpha-task")!.resolve(workflowResult(requests.find((request) =>
      (request.command as Record<string, unknown>).task_id === "alpha-task")!));
    responses.get("beta-task")!.reject(new TypeError("response lost after commit"));
    await settle();
    const remaining = JSON.parse(storage.getItem(journal)!);
    check(remaining.length === 1 && remaining[0][0] === "beta" && remaining[0][1].id === betaId &&
      ["a", "b"].every((name) => runners.get(name)!.uncertain.has("beta") &&
        !runners.get(name)!.uncertain.has("alpha")),
      "settling alpha removed beta's uncertain identity");

    act(() => {
      void runners.get("b")!.submit("beta", verify("beta-task"));
    });
    await settle();
    check(sent().length === 3 && sent()[2].operation_id === betaId, "an unchanged retry did not replay its exact identity");
    responses.get("beta-task")!.reject(new TypeError("response lost again"));
    await settle();

    act(() => {
      void runners.get("b")!.submit("beta", verify("beta-task", 2));
    });
    await settle();
    check(sent().length === 3 && runners.get("b")!.reviewed.has("beta"), "a changed request bypassed review");
    const replaced = { body: JSON.stringify(verify("beta-task", 3)("")), id: "other-window-beta" };
    storage.setItem(journal, JSON.stringify([["beta", replaced]]));
    act(() => {
      void runners.get("b")!.submit("beta", verify("beta-task", 2));
    });
    await settle();
    check(sent().length === 3 && JSON.parse(storage.getItem(journal)!)[0][1].id === replaced.id,
      "review of an earlier identity authorized replacing a different one");
    act(() => {
      void runners.get("b")!.submit("beta", verify("beta-task", 2));
    });
    await settle();
    check(sent().length === 4 && sent()[3].expected_version === 2 &&
      sent()[3].operation_id !== replaced.id && sent()[3].operation_id !== betaId,
      "reviewing the current identity did not send exactly one new request");
    responses.get("beta-task")!.resolve(workflowResult(requests[3]));
    await settle();
    check(storage.getItem(journal) === "[]" &&
      ["a", "b"].every((name) => !runners.get(name)!.uncertain.has("beta") &&
        !runners.get(name)!.reviewed.has("beta")),
      "settling the exact replay left another mounted runner showing stale uncertainty");

    act(() => { void runners.get("a")!.submit("gamma", verify("gamma-task")); });
    await settle();
    responses.get("gamma-task")!.reject(new TypeError("gamma response lost"));
    await settle();
    const gammaId = sent().at(-1)!.operation_id;
    check(runners.get("a")!.error && runners.get("b")!.uncertain.has("gamma"),
      "mounted controls lost the unresolved request status");
    act(() => { void runners.get("b")!.submit("gamma", verify("gamma-task")); });
    await settle();
    check(sent().at(-1)?.operation_id === gammaId, "a second control replaced the uncertain operation");
    responses.get("gamma-task")!.resolve(workflowResult(requests.at(-1)!));
    await settle();
    check(!runners.get("a")!.error && !runners.get("a")!.uncertain.has("gamma"),
      "a successful receipt in another mounted control left the original error visible");
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Workflow commands from a closed or rekeyed panel are not sent, and a sent one settles without callbacks", async () => {
  localStorage.clear();
  const journalA = "llmrelay.workflow.commands.panel-a";
  const journalB = "llmrelay.workflow.commands.panel-b";
  let runner: WorkflowCommandRunner | undefined;
  let changes = 0;
  function Panel({ storageKey }: { storageKey: string }) {
    runner = useWorkflowCommands(storageKey, () => changes++);
    return null;
  }
  const verify = (operation_id: string) => ({
    kind: "verify_main_checkout" as const, operation_id, task_id: "panel-task", expected_version: 1,
  });
  const requests: Record<string, unknown>[] = [];
  let respond: (response: Response) => void = noop;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return await new Promise<Response>((resolve) => { respond = resolve; });
  }) as typeof fetch;
  try {
    for (const close of ["unmount", "key change"] as const) {
      mount(<Panel storageKey={journalA} />);
      const release = holdStorageLock(journalA);
      act(() => {
        void runner!.submit("verify", verify);
      });
      if (close === "unmount") unmount();
      else rerender(<Panel storageKey={journalB} />);
      release();
      await settle();
      check(requests.length === 0 && localStorage.getItem(journalA) === null && localStorage.getItem(journalB) === null,
        `a request queued before ${close} was published or sent`);
    }
    mount(<Panel storageKey={journalA} />);
    act(() => {
      void runner!.submit("verify", verify);
    });
    await settle();
    check(requests.length === 1 && localStorage.getItem(journalA) !== "[]", "the open panel did not publish and send");
    unmount();
    respond(workflowResult(requests[0]));
    await settle();
    check(localStorage.getItem(journalA) === "[]" && changes === 0,
      "a request sent before closing was not settled, or its closed panel was refreshed");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task draft recovery choices block closing while queued and are dropped if the form is removed", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  let closes = 0;
  const form = () => <TaskForm projects={[initialized]} onSaved={noop} onClose={() => closes++} />;
  try {
    mount(<><section data-window="a">{form()}</section><section data-window="b">{form()}</section></>);
    await settle();
    const a = document.querySelector('[data-window="a"]')!;
    const b = document.querySelector('[data-window="b"]')!;
    change(findField("Title", a), "Window A saved text");
    await settle();
    change(findField("Title", b), "Window B held text");
    await settle();
    const release = holdStorageLock(key);
    click("Replace saved draft with current form", b);
    click("Cancel", b);
    check(closes === 0, "the form closed while its recovery choice was queued");
    release();
    await settle();
    check(JSON.parse(localStorage.getItem(key)!).title === "Window B held text" &&
      !b.querySelector('[aria-label="Saved draft recovery"]'),
      "the queued replacement did not complete once the lock was free");

    change(findField("Title", a), "Window A newer text");
    await settle();
    const saved = localStorage.getItem(key);
    const releaseAfterRemoval = holdStorageLock(key);
    click("Replace saved draft with current form", a);
    unmount();
    releaseAfterRemoval();
    await settle();
    check(localStorage.getItem(key) === saved, "a removed form's queued recovery choice replaced the saved draft");
  } finally {
    unmount();
    localStorage.clear();
  }
});

Deno.test("A queued task save stops when a waiting autosave finds unreadable saved requests", async () => {
  localStorage.clear();
  const key = "agenticjira.new-task";
  const malformedKey = `${key}.operation.malformed`;
  let requests = 0;
  globalThis.fetch = (async () => {
    requests++;
    return new Response("{}");
  }) as typeof fetch;
  try {
    mount(<TaskForm projects={[initialized]} onSaved={noop} onClose={noop} />);
    await settle();
    const release = holdStorageLock(key);
    field("Title", "Saved while another window holds storage");
    click("Save draft");
    localStorage.setItem(malformedKey, "not a saved request");
    release();
    await settle();
    const requestKeys = Array.from({ length: localStorage.length }, (_, index) => localStorage.key(index))
      .filter((name) => name?.startsWith(`${key}.operation`));
    check(requests === 0 && localStorage.getItem(malformedKey) === "not a saved request" &&
      JSON.stringify(requestKeys) === JSON.stringify([malformedKey]) &&
      document.body.textContent?.includes("Saved task requests could not be read safely"),
      "a queued save published or sent a request after saved requests became unreadable");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Closed task forms settle requests already sent without callbacks and drop queued autosaves", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  let respond: (response: Response) => void = noop;
  let saved = 0;
  globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
    if (!init?.body) return new Response("[]");
    requests.push(JSON.parse(String(init.body)));
    return await new Promise<Response>((resolve) => { respond = resolve; });
  }) as typeof fetch;
  try {
    const key = "agenticjira.new-task";
    mount(<TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />);
    field("Title", "Created after the form closed");
    click("Save draft");
    await settle();
    check(requests.length === 1 && localStorage.getItem(`${key}.operation`) !== null, "the create was not sent");
    unmount();
    respond(new Response(JSON.stringify({ result: { entity_id: "AJ-closed", version: 1 } })));
    await settle();
    check(saved === 0 && localStorage.getItem(key) === null && localStorage.getItem(`${key}.operation`) === null &&
      localStorage.getItem(`${key}.operation.${requests[0].operation_id}`) === null,
      "a create sent before closing kept its records or called onSaved on the closed form");

    const editing = { ...task, lifecycle: "backlog", active_attempt: undefined };
    const editKey = `agenticjira.edit.${editing.id}`;
    const journal = `llmrelay.checkout.operations.${editing.id}`;
    mount(<TaskForm projects={[initialized]} editing={editing} workflowExecution={[singleAgentExecution]}
      onSaved={() => saved++} onClose={noop} />);
    act(() => choiceFor("Main checkout").click());
    click("Save workspace mode only");
    await settle();
    const savedDraft = localStorage.getItem(editKey);
    const release = holdStorageLock(editKey);
    field("Description", "Typed while the workspace save was pending");
    unmount();
    release();
    respond(workflowResult(requests[1]));
    await settle();
    check(saved === 0 && localStorage.getItem(editKey) === savedDraft && localStorage.getItem(journal) === "[]",
      "a closed form autosaved queued text, kept its sent workspace identity, or called onSaved");
  } finally {
    unmount();
    localStorage.clear();
    globalThis.fetch = nativeFetch;
  }
});

for (const keepNewerEdits of [false, true]) {
  Deno.test(`Task windows reconcile a superseded successful create without duplicating its ${keepNewerEdits ? "newer" : "submitted"} draft`, async () => {
    const storage = localStorage;
    storage.clear();
    const key = "agenticjira.new-task";
    const requests: Record<string, unknown>[] = [];
    const committed = new Map<string, string>();
    const responses = new Map<string, { resolve: (response: Response) => void; reject: (cause: Error) => void }>();
    let saved = 0;
    let interleave = false;
    const form = () => <TaskForm projects={[initialized]} onSaved={() => saved++} onClose={noop} />;
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
      getItem: (name: string) => storage.getItem(name),
      setItem: (name: string, value: string) => {
        if (interleave && name.startsWith(`${key}.operation.`)) {
          interleave = false;
          // A page from before storage locks publishes and sends B after A
          // checked ownership but before A published its own request.
          const olderBody = { ...JSON.parse(JSON.parse(value).body), title: "Window B submitted task" };
          const olderRecord = JSON.stringify({ body: JSON.stringify(olderBody), id: "older-page-create" });
          storage.setItem(`${key}.operation.older-page-create`, olderRecord);
          storage.setItem(`${key}.operation`, olderRecord);
          command({ ...olderBody, operation_id: "older-page-create" }).catch(noop);
        }
        storage.setItem(name, value);
      },
      removeItem: (name: string) => storage.removeItem(name),
      key: (index: number) => storage.key(index),
      get length() { return storage.length; },
    } });
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(request);
      const id = String(request.operation_id);
      const body = JSON.stringify(request);
      check(!committed.has(id) || committed.get(id) === body, "reconciliation changed an operation's body");
      committed.set(id, body);
      if (requests.length <= 2) return await new Promise<Response>((resolve, reject) => {
        responses.set(String(request.title), { resolve, reject });
      });
      return new Response(JSON.stringify({ result: { entity_id: `task-${id}`, version: 1 } }));
    }) as typeof fetch;
    try {
      mount(form());
      field("Title", "Window A submitted task");
      await settle();
      const draftA = storage.getItem(key)!;
      interleave = true;
      click("Save draft");
      await settle();
      const requestA = requests.find((request) => request.title === "Window A submitted task")!;
      const requestB = requests.find((request) => request.title === "Window B submitted task")!;
      check(requests.length === 2 && !!requestA && !!requestB && requestA.operation_id !== requestB.operation_id &&
        JSON.parse(storage.getItem(`${key}.operation`)!).id === requestB.operation_id && storage.getItem(key) === draftA,
        "the distinct-body interleaving did not leave pointer B with draft A");
      const retainedA = storage.getItem(`${key}.operation.${requestA.operation_id}`);
      const retainedB = storage.getItem(`${key}.operation.${requestB.operation_id}`);
      responses.get("Window A submitted task")!.resolve(new Response(JSON.stringify({ result: { entity_id: "task-a", version: 1 } })));
      responses.get("Window B submitted task")!.reject(new TypeError("response lost after commit"));
      await settle();
      check(saved === 1 && committed.size === 2 && storage.getItem(key) === draftA &&
        storage.getItem(`${key}.operation.${requestA.operation_id}`) === retainedA &&
        storage.getItem(`${key}.operation.${requestB.operation_id}`) === retainedB &&
        JSON.parse(storage.getItem(`${key}.operation`)!).id === requestB.operation_id,
        "A's successful completion orphaned its submitted draft or removed B's recovery identity");

      mount(form());
      if (keepNewerEdits) field("Title", "A genuinely new task");
      click("Retry exact unresolved create");
      await settle();
      check(saved === 2 && requests.length === 3 && requests[2].operation_id === requestB.operation_id &&
        storage.getItem(`${key}.operation.${requestB.operation_id}`) === null &&
        storage.getItem(`${key}.operation.${requestA.operation_id}`) === retainedA,
        "B reconciliation removed A's outstanding recovery identity");
      mount(form());
      click("Save draft");
      await settle();
      if (keepNewerEdits) {
        check(requests.length === 3 && findField("Title").value === "A genuinely new task",
          "newer fields bypassed the remaining exact create reconciliation");
        click("Retry exact unresolved create");
        await settle();
      }
      check(saved === 3 && requests.length === 4 && committed.size === 2 &&
        requests[3].operation_id === requestA.operation_id &&
        storage.getItem(`${key}.operation`) === null &&
        storage.getItem(`${key}.operation.${requestA.operation_id}`) === null,
        "remount created A twice, changed its identity, or could not settle both original requests");
      if (keepNewerEdits) {
        mount(form());
        check(findField("Title").value === "A genuinely new task", "reconciliation discarded the newer unsent fields");
        click("Save draft");
        await settle();
        check(saved === 4 && requests.length === 5 && committed.size === 3 &&
          requests[4].title === "A genuinely new task" &&
          requests[4].operation_id !== requestA.operation_id && requests[4].operation_id !== requestB.operation_id,
          "settled originals left the newer draft stuck or duplicated an earlier task");
      }
      check(storage.getItem(key) === null, "completed draft text remained available as an unsent task");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
      storage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

for (const recoveryAction of ["Retry loading saved draft", "Replace saved draft with current form"]) {
  Deno.test(`Task windows retain a peer-settled create through ${recoveryAction}`, async () => {
    const storage = localStorage;
    storage.clear();
    const key = "agenticjira.new-task";
    const requests: Record<string, unknown>[] = [];
    const committed = new Set<string>();
    let denyRetention = false;
    let saved = 0;
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
      getItem: (name: string) => storage.getItem(name),
      setItem: (name: string, value: string) => {
        if (denyRetention && name.startsWith(`${key}.operation.`)) {
          throw new DOMException("request storage full", "QuotaExceededError");
        }
        storage.setItem(name, value);
      },
      removeItem: (name: string) => storage.removeItem(name),
      key: (index: number) => storage.key(index),
      get length() { return storage.length; },
    } });
    globalThis.fetch = (async (_input: string | URL | Request, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body)) as Record<string, unknown>;
      requests.push(request);
      committed.add(String(request.operation_id));
      if (requests.length === 1) throw new TypeError("response lost after commit");
      return new Response(JSON.stringify({ result: { entity_id: "original-task", version: 1 } }));
    }) as typeof fetch;
    const form = (onSaved: () => void) => <TaskForm projects={[initialized]} onSaved={onSaved} onClose={noop} />;
    function Windows() {
      const [otherOpen, setOtherOpen] = useState(false);
      return <>
        <section data-window="a">{form(() => saved++)}</section>
        <button onClick={() => setOtherOpen(true)}>Open second task window</button>
        {otherOpen && <section data-window="b">{form(() => { saved++; setOtherOpen(false); })}</section>}
      </>;
    }
    try {
      mount(<Windows />);
      const a = document.querySelector('[data-window="a"]')!;
      change(findField("Title", a), "Create once across windows");
      click("Save draft", a);
      await settle();
      const original = storage.getItem(`${key}.operation`)!;
      const retainedKey = `${key}.operation.${requests[0].operation_id}`;
      click("Open second task window");
      const b = document.querySelector('[data-window="b"]')!;
      click("Retry exact unresolved create", b);
      await settle();
      check(saved === 1 && requests.length === 2 && committed.size === 1 &&
        storage.getItem(key) === null && storage.getItem(`${key}.operation`) === null &&
        storage.getItem(retainedKey) === null,
        "the peer did not settle and clean the original request while the first window remained open");

      denyRetention = true;
      click("Save draft", a);
      await settle();
      click(recoveryAction, a);
      await settle();
      check(requests.length === 2 && storage.getItem(key) === null &&
        storage.getItem(retainedKey) === null &&
        !!a.querySelector('[aria-label="Saved draft recovery"]') &&
        findField("Title", a).value === "Create once across windows",
        "recovery resurrected submitted fields without retaining their request, or lost the held form");

      denyRetention = false;
      click(recoveryAction, a);
      await settle();
      check(storage.getItem(retainedKey) === original && storage.getItem(key) !== null &&
        requests.length === 2 && !a.querySelector('[aria-label="Saved draft recovery"]'),
        "local recovery did not retain the exact original request before resaving the draft");

      mount(form(() => saved++));
      check(document.body.textContent?.includes("Retry exact unresolved create"),
        "remount lost the resurrected draft's original operation identity");
      click(recoveryAction === "Retry loading saved draft" ? "Save draft" : "Retry exact unresolved create");
      await settle();
      check(saved === 2 && requests.length === 3 && committed.size === 1 &&
        requests.every((request) => JSON.stringify(request) === JSON.stringify(requests[0])) &&
        storage.getItem(key) === null && storage.getItem(retainedKey) === null,
        "post-recovery submission changed the original body/id, created another task, or failed to settle");
    } finally {
      unmount();
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
      storage.clear();
      globalThis.fetch = nativeFetch;
    }
  });
}

const approvalJournalKey = "llmrelay.approval.operations";
const approvalJournalState: AppState = {
  ...liveBase,
  permission_requests: [pendingPermission],
};

Deno.test("Approval journal preserves a peer's pending request when an unmounted request settles", async () => {
  localStorage.clear();
  const pending: Array<{
    body: Record<string, unknown>;
    resolve: (response: Response) => void;
    reject: (reason: unknown) => void;
  }> = [];
  globalThis.fetch = (async (_input, init) =>
    await new Promise<Response>((resolve, reject) => pending.push({
      body: JSON.parse(String(init?.body)), resolve, reject,
    }))) as typeof fetch;
  let staleChanges = 0;
  const second = { ...pendingPermission, id: "approval-peer", revision: 7 };
  try {
    mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={() => staleChanges++} />);
    click("Approve once");
    await settle();
    const firstBody = pending[0].body;
    mount(<ApprovalInbox state={{ ...liveBase, permission_requests: [second] }} onSelect={noop} onChanged={noop} />);
    click("Deny");
    await settle();
    check(pending.length === 2, "the two views did not send their independent decisions");
    const secondBody = pending[1].body;
    pending[0].resolve(new Response(JSON.stringify({ result: { state: "applied" } })));
    await settle();
    const retained = JSON.parse(localStorage.getItem(approvalJournalKey)!);
    check(retained.length === 1 && retained[0][0] === `permission:${second.id}` &&
      retained[0][1].id === secondBody.operation_id &&
      retained[0][1].id !== firstBody.operation_id && staleChanges === 0,
      "an old settlement erased the peer's entry or refreshed its closed view");
    pending[1].reject(new TypeError("Connection lost"));
    await settle();
    mount(<ApprovalInbox state={{ ...liveBase, permission_requests: [{ ...second, revision: 12 }] }} onSelect={noop} onChanged={noop} />);
    click("Deny");
    await settle();
    check(pending.length === 3 && JSON.stringify(pending[2].body) === JSON.stringify(secondBody) &&
      pending[2].body.expected_revision === 7,
      "the peer's ambiguous decision lost its original full body or operation ID");
    pending[2].resolve(new Response(JSON.stringify({ result: { state: "applied" } })));
    await settle();
    check(localStorage.getItem(approvalJournalKey) === "[]", "the exact successful replay did not settle");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Approval journal retains an ambiguous identity across a definite refused replay", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input, init) => {
    requests.push(JSON.parse(String(init?.body)));
    if (requests.length === 1) throw new TypeError("Connection lost");
    return requests.length === 2
      ? new Response(JSON.stringify({ error: "The current request is stale." }), { status: 409 })
      : new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  try {
    for (const revision of [3, 8, 11]) {
      mount(<ApprovalInbox state={{ ...approvalJournalState, permission_requests: [{ ...pendingPermission, revision }] }} onSelect={noop} onChanged={noop} />);
      click("Approve once");
      await settle();
      if (revision !== 11) {
        const journal = JSON.parse(localStorage.getItem(approvalJournalKey)!);
        check(journal.length === 1 && journal[0][1].id === requests[0].operation_id,
          "ambiguity or refusal of an unresolved replay erased its original identity");
      }
    }
    check(requests.length === 3 && requests.every((body) => JSON.stringify(body) === JSON.stringify(requests[0])) &&
      localStorage.getItem(approvalJournalKey) === "[]",
      "the successful replay changed the original full request or failed to settle it");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Approval journal settles only the exact key, ID and serialized body sent", async () => {
  const pending: Array<{ body: Record<string, unknown>; resolve: (response: Response) => void }> = [];
  globalThis.fetch = (async (_input, init) => await new Promise<Response>((resolve) =>
    pending.push({ body: JSON.parse(String(init?.body)), resolve }))) as typeof fetch;
  try {
    for (const replacement of ["new-id", "same-id-different-body"]) {
      localStorage.clear();
      const offset = pending.length;
      mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
      click("Approve once");
      await settle();
      if (replacement === "new-id") {
        mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
        click("Deny");
        await settle();
        check(pending[offset + 1].body.operation_id !== pending[offset].body.operation_id,
          "a changed decision reused the previous intent's identity");
      } else {
        const entries = JSON.parse(localStorage.getItem(approvalJournalKey)!);
        const body = JSON.parse(entries[0][1].body);
        entries[0][1].body = JSON.stringify({ ...body, reason: "peer replacement" });
        localStorage.setItem(approvalJournalKey, JSON.stringify(entries));
      }
      const saved = localStorage.getItem(approvalJournalKey);
      pending[offset].resolve(new Response(JSON.stringify({ result: { state: "applied" } })));
      await settle();
      check(localStorage.getItem(approvalJournalKey) === saved,
        `${replacement}: the old response deleted a different saved identity`);
      if (replacement === "new-id") {
        pending[offset + 1].resolve(new Response(JSON.stringify({ result: { state: "applied" } })));
        await settle();
        check(localStorage.getItem(approvalJournalKey) === "[]", "the replacement could not settle itself");
      }
    }
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Approval journal refuses unreadable, malformed, uncoordinated or unsaved publication without sending", async () => {
  const storage = localStorage;
  let requests = 0;
  globalThis.fetch = (async () => {
    requests++;
    return new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  const validIdentity = { id: "peer-id", body: JSON.stringify({ kind: "decide_permission", request_id: "peer" }) };
  const malformed = [
    "not json", "null", "{}", "[null]",
    JSON.stringify([["permission:peer", { id: "", body: "{}" }]]),
    JSON.stringify([["permission:peer", { id: "peer", body: "[]" }]]),
    JSON.stringify([["permission:peer", { id: "peer", body: "not json" }]]),
    JSON.stringify([["permission:peer", { id: "peer", body: '{"kind":""}' }]]),
    JSON.stringify([["permission:peer", { id: "peer", body: "{}" }]]),
    JSON.stringify([["permission:peer", validIdentity], ["permission:peer", validIdentity]]),
  ];
  try {
    for (const raw of malformed) {
      storage.setItem(approvalJournalKey, raw);
      mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
      click("Approve once");
      await settle();
      check(requests === 0 && storage.getItem(approvalJournalKey) === raw &&
        document.body.textContent?.includes("Saved approval requests could not be read"),
        "a malformed journal was overwritten or allowed a network mutation");
    }
    for (const failure of ["read", "write", "locks-missing", "locks-rejected"]) {
      storage.clear();
      const saved = JSON.stringify([["permission:peer", validIdentity]]);
      storage.setItem(approvalJournalKey, saved);
      Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
        getItem: (key: string) => {
          if (key === approvalJournalKey && failure === "read") throw new Error("Approval storage unavailable");
          return storage.getItem(key);
        },
        setItem: (key: string, value: string) => {
          if (key === approvalJournalKey && failure === "write") throw new Error("Approval storage full");
          storage.setItem(key, value);
        },
      } });
      if (failure === "locks-missing") installStorageLocks(undefined);
      if (failure === "locks-rejected") installStorageLocks({ request: () => Promise.reject(new Error("Lock unavailable")) });
      mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
      click("Approve once");
      await settle();
      check(requests === 0 && storage.getItem(approvalJournalKey) === saved,
        `${failure}: failed persistence or coordination sent or overwrote a request`);
      check(document.body.textContent?.includes(failure.startsWith("locks")
        ? "could not coordinate saving"
        : failure === "read" ? "Saved approval requests could not be read"
        : "could not be saved for recovery"),
        `${failure}: the blocked action did not explain the storage failure`);
      installStorageLocks(storageLocks);
    }
  } finally {
    unmount();
    installStorageLocks(storageLocks);
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Approval journal reads publication and settlement only after acquiring the storage lock", async () => {
  localStorage.clear();
  let resolve!: (response: Response) => void;
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input, init) => {
    requests.push(JSON.parse(String(init?.body)));
    return await new Promise<Response>((done) => resolve = done);
  }) as typeof fetch;
  let release = holdStorageLock(approvalJournalKey);
  try {
    mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
    click("Approve once");
    await settle();
    const peer = ["permission:peer", { id: "peer", body: JSON.stringify({ kind: "decide_permission", request_id: "peer" }) }];
    localStorage.setItem(approvalJournalKey, JSON.stringify([peer]));
    check(requests.length === 0, "publication sent while a peer held the journal lock");
    release();
    await settle();
    check(requests.length === 1 && JSON.parse(localStorage.getItem(approvalJournalKey)!).length === 2,
      "publication read before its lock grant and overwrote the peer's new entry");
    release = holdStorageLock(approvalJournalKey);
    resolve(new Response(JSON.stringify({ result: { state: "applied" } })));
    await settle();
    const entries = JSON.parse(localStorage.getItem(approvalJournalKey)!);
    check(entries.length === 2, "settlement wrote while a peer held the journal lock");
    const laterPeer = ["permission:later", { id: "later", body: JSON.stringify({ kind: "decide_permission", request_id: "later" }) }];
    localStorage.setItem(approvalJournalKey, JSON.stringify([...entries, laterPeer]));
    release();
    await settle();
    check(localStorage.getItem(approvalJournalKey) === JSON.stringify([peer, laterPeer]),
      "settlement used a pre-lock journal and lost a newer peer entry");
  } finally {
    release();
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Approval journal preserves confirmed success when settlement cannot be saved", async () => {
  const storage = localStorage;
  storage.clear();
  let failCleanup = false;
  let changes = 0;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: {
    getItem: (key: string) => storage.getItem(key),
    setItem: (key: string, value: string) => {
      if (key === approvalJournalKey && failCleanup) throw new Error("Cleanup failed");
      storage.setItem(key, value);
    },
  } });
  globalThis.fetch = (async () => {
    failCleanup = true;
    return new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  try {
    mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={() => changes++} />);
    click("Approve once");
    await settle();
    check(changes === 1 && JSON.parse(storage.getItem(approvalJournalKey)!).length === 1 &&
      document.body.textContent?.includes("Your action was confirmed") &&
      !document.querySelector(".error-notice") &&
      document.querySelector('[role="status"]')?.textContent?.includes("Your action was confirmed"),
      "cleanup failure turned a confirmed decision into a rejected action or lost recovery identity");
    check(!document.querySelector<HTMLButtonElement>(".approval-actions button")?.disabled,
      "cleanup failure left the confirmed action busy");
  } finally {
    unmount();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, writable: true, value: storage });
    storage.clear();
    globalThis.fetch = nativeFetch;
  }
});

const approvalJournalCheck: TripTaskVerification = {
  attempt_id: "a1",
  selected_revision: 2,
  check_id: "approval-journal-check",
  required: true,
  candidate_hash: "candidate",
  exact_command_hash: "command-hash",
  scope_hash: "scope-hash",
  command: { kind: "structured_argv", executable: "deno", arguments: ["check"], cwd: "." },
  authorization: {
    once_available: true,
    reusable: false,
    family: false,
    authorized: false,
    action_state: "actionable",
    state: "pending",
    source: "service_check",
    matching_rule: { id: "approval-check-rule", revision: 5, display_family: "deno", source: "service_check" },
  },
};

for (const path of [
  {
    name: "native decision",
    state: approvalJournalState,
    button: "Approve once",
    key: `permission:${pendingPermission.id}`,
    expected: { kind: "decide_permission", request_id: pendingPermission.id, expected_revision: pendingPermission.revision, decision: "approve_once", reason: "" },
  },
  {
    name: "native rule revocation",
    state: {
      ...liveBase,
      permission_rules: [{
        id: "approval-native-rule", provider: "codex", project_id: "p1", role: "manager",
        lifetime: "session", display_family: "deno", scope: {}, created_at: "2026-11-05T00:00:00Z", use_count: 1, revision: 4,
      }],
    } satisfies AppState,
    button: "Revoke",
    key: "permission-rule:approval-native-rule",
    expected: { kind: "revoke_permission_rule", rule_id: "approval-native-rule", expected_revision: 4, reason: "" },
  },
  {
    name: "service-check authorization",
    state: { ...liveBase, trip_task_verification: [approvalJournalCheck] },
    button: "Allow one check",
    key: "check:a1:approval-journal-check",
    expected: { kind: "trip", action: "authorize_check", attempt_id: "a1", check_id: "approval-journal-check", selected_revision: 2, exact_command_hash: "command-hash", scope_hash: "scope-hash", decision: "approved", lifetime: "once" },
  },
  {
    name: "service-check rule revocation",
    state: { ...liveBase, trip_task_verification: [approvalJournalCheck] },
    button: "Revoke service-check rule",
    key: "check-rule:approval-check-rule",
    expected: { kind: "trip", action: "revoke_check_permission_rule", rule_id: "approval-check-rule", expected_revision: 5 },
  },
]) {
  Deno.test(`Approval journal cancels queued ${path.name} on unmount and settles sent work without stale callbacks`, async () => {
    localStorage.clear();
    const requests: Record<string, unknown>[] = [];
    let resolve!: (response: Response) => void;
    let changes = 0;
    globalThis.fetch = (async (_input, init) => {
      requests.push(JSON.parse(String(init?.body)));
      return await new Promise<Response>((done) => resolve = done);
    }) as typeof fetch;
    let release = holdStorageLock(approvalJournalKey);
    const panel = () => <ApprovalInbox state={path.state} onSelect={noop} onChanged={() => changes++} />;
    try {
      mount(panel());
      click(path.button);
      await settle();
      unmount();
      release();
      await settle();
      check(requests.length === 0 && localStorage.getItem(approvalJournalKey) === null && changes === 0,
        "a closed inbox published, sent, or called back after its queued lock was released");
      for (const outcome of ["confirmed", "ambiguous"]) {
        localStorage.clear();
        mount(panel());
        click(path.button);
        await settle();
        check(requests.length === (outcome === "confirmed" ? 1 : 2),
          "the mounted action did not reach the shared runner");
        const saved = localStorage.getItem(approvalJournalKey)!;
        const entries = JSON.parse(saved);
        const { operation_id: id, ...body } = requests.at(-1)!;
        check(entries.length === 1 && entries[0][0] === path.key && entries[0][1].id === id &&
          entries[0][1].body === JSON.stringify(path.expected) && JSON.stringify(body) === JSON.stringify(path.expected),
          "the action was not journaled with its complete original body and operation ID before send");
        unmount();
        release = holdStorageLock(approvalJournalKey);
        resolve(outcome === "confirmed"
          ? new Response(JSON.stringify({ result: { state: "applied" } }))
          : new Response(JSON.stringify({ error: "Outcome unknown", outcome_unknown: true }), { status: 503 }));
        await settle();
        check(localStorage.getItem(approvalJournalKey) === saved, "sent settlement bypassed the shared lock");
        release();
        await settle();
        check(changes === 0 && localStorage.getItem(approvalJournalKey) === (outcome === "confirmed" ? "[]" : saved),
          "a sent action lost its outcome after unmount or called its stale UI callback");
      }
    } finally {
      release();
      unmount();
      globalThis.fetch = nativeFetch;
      localStorage.clear();
    }
  });
}

Deno.test("Approval journal clears a definite refusal of a new request before a fresh retry", async () => {
  localStorage.clear();
  const requests: Record<string, unknown>[] = [];
  globalThis.fetch = (async (_input, init) => {
    requests.push(JSON.parse(String(init?.body)));
    return requests.length === 1
      ? new Response(JSON.stringify({ error: "Decision was refused before mutation." }), { status: 400 })
      : new Response(JSON.stringify({ result: { state: "applied" } }));
  }) as typeof fetch;
  try {
    mount(<ApprovalInbox state={approvalJournalState} onSelect={noop} onChanged={noop} />);
    click("Approve once");
    await settle();
    check(requests.length === 1 && localStorage.getItem(approvalJournalKey) === "[]" &&
      document.body.textContent?.includes("Decision was refused before mutation."),
      "a definite refusal of a new request was incorrectly retained as unresolved");
    mount(<ApprovalInbox state={{ ...approvalJournalState, permission_requests: [{ ...pendingPermission, revision: 9 }] }} onSelect={noop} onChanged={noop} />);
    click("Approve once");
    await settle();
    check(requests.length === 2 && requests[0].operation_id !== requests[1].operation_id &&
      requests[1].expected_revision === 9 && localStorage.getItem(approvalJournalKey) === "[]",
      "a new retry reused a definitely refused identity or failed to settle its success");
  } finally {
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("Conversation preflight rejects JSON expansion and invalid identifiers before transport", async () => {
  const { prepareConversationMutation } = await import("./api");
  let requests = 0;
  globalThis.fetch = (async () => { requests++; throw new Error("unexpected transport"); }) as typeof fetch;
  try {
    for (const request of [
      { action: "start" as const, operation_id: "size", admission_id: "a", input: '"'.repeat(10000) },
      { action: "submit" as const, operation_id: "control", conversation_id: "c", input: "\u0001".repeat(3000) },
      { action: "resume" as const, operation_id: "id", conversation_id: "c".repeat(129) },
    ]) {
      let refused = false;
      try { await prepareConversationMutation(request); } catch { refused = true; }
      check(refused && requests === 0, "invalid serialized input reached transport");
    }
  } finally { globalThis.fetch = nativeFetch; }
});

Deno.test("Workflow comparisons keep applied filters and older-run facts through source, archived task, stale first evidence and reapply", async () => {
  const currentTask: Task = { ...task, active_attempt: { ...task.active_attempt!, id: "new-active-run" } };
  const archivedTask: Task = { ...task, id: "archived-task", title: "Archived accepted task", lifecycle: "done", archived: true, active_attempt: { ...task.active_attempt!, id: "archived-run", status: "accepted" } };
  const opened: Task[] = [];
  const requests: { url: URL; init?: RequestInit }[] = [];
  const selection: WorkflowComparisonQuery = {
    cohort: "run", group_by: "model", project_id: "p1", workflow: "trip", preset: "build_and_review", provider: "codex",
    model: "recorded-model", effort: "medium", profile_revision: "profile-r2", adapter_id: "adapter-id", adapter_hash: "adapter-hash",
    start_date: "2026-11-01", end_date: "2026-11-08", cursor: null,
  };
  const unavailableUsage: ObservedUsage = {
    status: "unavailable", partial: true, counters: null, observed_responses: 0,
    source: "recorded observations", last_observed_at: null, reason: "No saved usage for this invocation.",
  };
  const duration = { sum_millis: null, mean_millis: null, complete_samples: 0, unavailable_samples: 1, ongoing_samples: 0 };
  const page = (snapshot: string): WorkflowComparisonPage => ({
    selection, cohort: "run", total_selected_units: 2, displayed_group_units: 2, snapshot, next_cursor: null,
    date_basis: "attempts.created_at UTC", outcome_scope: "Whole selected runs; acceptance requires human evidence.",
    usage_scope: "Matching execution observations only.", timing_scope: "Observed interval latency is unmeasured.", wait_scope: "Recorded recovery waits only.",
    groups: [{
      key: "incomplete", attribution: { state: "incomplete", values: [] },
      counts: {
        units: 2, accepted: 2, cancelled: 0, failed: 0, incomplete: 0, human_changes: 1, provider_verdicts: 2, provider_negative_verdicts: 1,
        repairs_authorized: 1, repairs_started: 0, repair_classification_unavailable: 1, human_classification_unavailable: 0, provider_classification_unavailable: 0,
        infrastructure_recoveries: 1, complete_execution_epochs: 1, missing_execution_epochs: 1, ongoing_execution_epochs: 0, never_executed_epochs: 0,
        selected_checks: 2, unknown_check_matrices: 1, checks_passed: 1, checks_failed: 0, checks_running: 0, checks_not_run: 0, checks_stale: 1, checks_unavailable: 0,
        matching_sessions: 1, sessions_with_usage: 0, sessions_without_usage: 1,
      },
      elapsed_to_acceptance: duration, observed_execution_intervals: duration,
      known_partial_execution_intervals: { ...duration, sum_millis: 50, mean_millis: 50, complete_samples: 1 },
      recorded_recovery_waits: { ...duration, ongoing_samples: 1 }, check_execution: duration, usage: unavailableUsage,
    }],
  });
  const sourceKey = { task_id: task.id, attempt_id: "old-run", kind: "report" as const, id: "old-report" };
  const rows: ComparisonEvidenceRow[] = [
    { key: "old-outcome", unit_id: "old-run", task_id: task.id, attempt_id: "old-run", source: sourceKey, truncated: false,
      fact: { kind: "outcome", lifecycle: "done", run_status: "accepted", archived: false, human_acceptance_at: "2026-11-05T12:00:00Z", outcome: "accepted" } },
    { key: "old-check", unit_id: "old-run", task_id: task.id, attempt_id: "old-run", source: null, truncated: true,
      fact: { kind: "check", check_id: "selected-check", selection_revision: 2, receipt_id: "pinned-old-receipt", state: "passed", candidate_hash: "old-candidate",
        inputs_hash: "old-input", elapsed_millis: 0, selected: true, reason: null, recorded_status: "passed", freshness_state: "fresh", launch_state: "exited", exit_code: 0 } },
    { key: "archived-outcome", unit_id: "archived-run", task_id: archivedTask.id, attempt_id: "archived-run", source: null, truncated: false,
      fact: { kind: "outcome", lifecycle: "done", run_status: "accepted", archived: true, human_acceptance_at: "2026-11-05T12:00:00Z", outcome: "accepted" } },
  ];
  let snapshot = "snapshot-one";
  let staleFirstRead = false;
  let sourceMissing = false;
  let delayed = false;
  const pending: { resolve: (response: Response) => void; signal: AbortSignal | null | undefined }[] = [];
  const response = (value: unknown, status = 200) => new Response(JSON.stringify(value), { status });
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), "http://127.0.0.1");
    requests.push({ url, init });
    if (url.pathname === "/api/history/comparisons") return response(page(snapshot));
    if (url.pathname === "/api/history/comparisons/evidence") {
      if (delayed) { delayed = false; return await new Promise<Response>((resolve) => pending.push({ resolve, signal: init?.signal })); }
      if (staleFirstRead) { staleFirstRead = false; return response({ error: "Results changed. Apply again." }, 409); }
      const more = url.searchParams.get("cursor") === "evidence-next";
      const evidence: ComparisonEvidencePage = { rows: more ? rows.slice(2) : rows.slice(0, 2), total_rows: rows.length, snapshot, next_cursor: more ? null : "evidence-next" };
      return response(evidence);
    }
    if (url.pathname === "/api/history/source") return sourceMissing ? response({ error: "Historical source unavailable" }, 404) : response({
      hit: { source: sourceKey, project_id: "p1", project_name: "Saved project", task_title: "Saved old title", created_at: "2026-11-05T10:00:00Z", archived: false, snippet: "Old report" },
      text: "Exact old attempt report", truncated: false,
    });
    throw new Error(`Unexpected comparison request: ${url}`);
  };
  try {
    mount(<History tasks={[currentTask, archivedTask]} projects={[project]} incarnation="comparisons-flow" onOpen={(t) => opened.push(t)} onChanged={noop} />);
    click("Observed usage");
    change(findSelect("Counting unit"), "run");
    change(findSelect("Compare by"), "model");
    change(findSelect("Project"), "p1");
    change(findSelect("Workflow"), "trip");
    change(findSelect("Preset"), "build_and_review");
    change(findSelect("Provider"), "codex");
    for (const [label, value] of [["Exact model", "recorded-model"], ["Effort", "medium"], ["Profile revision", "profile-r2"], ["Adapter ID", "adapter-id"], ["Adapter hash", "adapter-hash"], ["From", "2026-11-01"], ["Through", "2026-11-08"]]) field(label, value);
    click("Apply");
    await settle();
    const aggregate = requests.find((r) => r.url.pathname === "/api/history/comparisons")!;
    for (const [key, value] of Object.entries(selection)) if (value !== null) check(aggregate.url.searchParams.get(key) === value, `filter ${key} was lost`);
    check(aggregate.init?.credentials === "same-origin" && new Headers(aggregate.init.headers).get("x-llmrelay-protocol")?.includes("workflow_comparisons_v1"), "comparison read lost browser auth or capability");
    check(document.body.textContent?.includes("incomplete attribution") && document.body.textContent.includes("2 human accepted") && document.body.textContent.includes("1 missing"), "coverage or human outcome was hidden");
    check(document.body.textContent?.includes("Inspect evidence for recorded identities") && !document.body.textContent.includes("No recorded values"), "incomplete summary falsely claimed recorded identities were absent");
    field("Exact model", "unapplied-model");
    change(findSelect("Compare by"), "provider");
    check(document.body.textContent?.includes("grouped by model") && document.body.textContent.includes("Displayed results keep the applied selection"), "edited controls relabeled the applied result");
    click("Inspect all evidence");
    await settle();
    const first = requests.find((r) => r.url.pathname.endsWith("/evidence"))!.url.searchParams;
    check(first.get("snapshot") === "snapshot-one" && first.get("selection") === JSON.stringify(selection) && first.get("group") === "incomplete" && first.get("metric") === "all" && !first.has("cursor"), "first evidence read was not bound to the normalized applied selection and snapshot");
    check(document.body.textContent?.includes("old-run") && document.body.textContent.includes("pinned-old-receipt") && document.body.textContent.includes("Truncated:"), "old attempt facts, exact receipts or truncation disappeared");
    click("View historical source");
    await settle();
    check(document.querySelector('[aria-label="Historical comparison source"]')?.textContent?.includes("Exact old attempt report"), "historical source was not opened");
    const sourceRequest = requests.find((r) => r.url.pathname === "/api/history/source")!.url;
    check(sourceRequest.searchParams.get("attempt_id") === "old-run" && sourceRequest.searchParams.get("id") === "old-report", "source navigation substituted the active attempt");
    click("Open task (current context)");
    check(opened[0] === currentTask && opened[0].active_attempt?.id === "new-active-run", "Open task did not use the task's current context");
    click("Load more evidence");
    await settle();
    const nextEvidence = requests.filter((r) => r.url.pathname.endsWith("/evidence")).at(-1)!.url.searchParams;
    check(nextEvidence.get("cursor") === "evidence-next" && nextEvidence.get("snapshot") === "snapshot-one" && nextEvidence.get("selection") === JSON.stringify(selection) && document.body.textContent?.includes("3 of 3 facts loaded"), "bounded evidence pagination lost its snapshot or contributors");
    const archivedRow = [...document.querySelectorAll(".comparison-fact")].find((row) => row.textContent?.includes("archived-task"));
    check(!!archivedRow, "archived task evidence was omitted");
    click("Open task (current context)", archivedRow!);
    check(opened[1] === archivedTask && opened[1].archived, "archived task context was not available from evidence");
    sourceMissing = true;
    click("View historical source");
    await settle();
    check(document.body.textContent?.includes("Frozen comparison facts and outcomes remain unchanged") && document.body.textContent.includes("pinned-old-receipt"), "missing source erased frozen outcome evidence");
    click("Close evidence");
    staleFirstRead = true;
    click("Inspect all evidence");
    await settle();
    check(!document.querySelector('[aria-label="Comparison evidence"]') && findButton("Inspect all evidence").disabled && findButton("Apply again"), "stale first evidence did not require reapply");
    field("Exact model", "recorded-model");
    change(findSelect("Compare by"), "model");
    snapshot = "snapshot-two";
    click("Apply again");
    await settle();
    delayed = true;
    click("Inspect all evidence");
    await settle();
    click("Apply");
    await settle();
    check(pending.at(-1)?.signal?.aborted, "Apply did not abort the old evidence request");
    await act(async () => pending.at(-1)?.resolve(response({ error: "Results changed. Apply again." }, 409)));
    await settle();
    check(!document.body.textContent?.includes("Saved facts changed.") && !findButton("Inspect all evidence").disabled, "a late stale failure invalidated a newer applied snapshot");
    click("Inspect all evidence");
    await settle();
    check(requests.filter((r) => r.url.pathname.endsWith("/evidence")).at(-1)?.url.searchParams.get("snapshot") === "snapshot-two" && document.body.textContent?.includes("pinned-old-receipt"), "reapplied evidence used an old snapshot");
    delayed = true;
    change(findSelect("Evidence metric"), "timing");
    await settle();
    unmount();
    check(pending.at(-1)?.signal?.aborted, "unmount did not abort the evidence request");
    await act(async () => pending.at(-1)?.resolve(response({ rows: [], total_rows: 0, snapshot, next_cursor: null })));
  } finally {
    pending.at(-1)?.resolve(response({ rows: [], total_rows: 0, snapshot, next_cursor: null }));
    unmount();
    globalThis.fetch = nativeFetch;
  }
});

Deno.test("Task comparison detail shows held schedule origin without invented execution or usage", async () => {
  const duration = { sum_millis: null, mean_millis: null, complete_samples: 0, unavailable_samples: 1, ongoing_samples: 0 };
  const page: WorkflowComparisonPage = {
    selection: { cohort: "task", group_by: "project" }, cohort: "task", total_selected_units: 1, displayed_group_units: 1,
    snapshot: "held-snapshot", next_cursor: null, date_basis: "Task creation UTC", outcome_scope: "Task outcomes",
    usage_scope: "Recorded usage only", timing_scope: "Observed intervals", wait_scope: "Recorded waits",
    groups: [{ key: "held-group", attribution: { state: "known", values: [project.id] },
      counts: { units: 1, accepted: 0, cancelled: 0, failed: 0, incomplete: 1, human_changes: 0, provider_verdicts: 0,
        provider_negative_verdicts: 0, repairs_authorized: 0, repairs_started: 0, repair_classification_unavailable: 0,
        human_classification_unavailable: 0, provider_classification_unavailable: 0, infrastructure_recoveries: 0,
        complete_execution_epochs: 0, missing_execution_epochs: 0, ongoing_execution_epochs: 0, never_executed_epochs: 0,
        selected_checks: 0, unknown_check_matrices: 0, checks_passed: 0, checks_failed: 0, checks_running: 0,
        checks_not_run: 0, checks_stale: 0, checks_unavailable: 0, matching_sessions: 0, sessions_with_usage: 0, sessions_without_usage: 0 },
      elapsed_to_acceptance: duration, observed_execution_intervals: duration, known_partial_execution_intervals: duration,
      recorded_recovery_waits: duration, check_execution: duration,
      usage: { status: "unavailable", partial: true, counters: null, observed_responses: 0, source: "Recorded observations", last_observed_at: null, reason: "No execution observations" },
    }],
  };
  const evidence: ComparisonEvidencePage = { snapshot: page.snapshot, next_cursor: null, total_rows: 1, rows: [{
    key: "held-origin", unit_id: task.id, task_id: task.id, attempt_id: null, source: null, truncated: false,
    recipe_attribution: { recipe_revision_id: "historical-recipe-r1", recipe_title: "Historical research title",
      schedule_id: "historical-schedule", scheduled_for_utc: "2026-11-10T09:00:00Z", occurrence_id: "held-occurrence",
      authorization_id: "original-grant", root_attempt_id: null, occurrence_outcome: "held", occurrence_reason: "Start window ended before execution" },
    fact: { kind: "task_timing", state: "never_executed", elapsed_millis: null, first_start_coverage_complete: false, reason: "no_human_acceptance" },
  }] };
  let malformed = false;
  globalThis.fetch = (input) => {
    const url = new URL(String(input), "http://127.0.0.1");
    if (url.pathname === "/api/history/comparisons") return Promise.resolve(new Response(JSON.stringify(page)));
    if (url.pathname === "/api/history/comparisons/evidence") return Promise.resolve(new Response(JSON.stringify(malformed ? {
      ...evidence, rows: [{ ...evidence.rows[0], recipe_attribution: { ...evidence.rows[0].recipe_attribution, authorization_id: 42 } }],
    } : evidence)));
    throw new Error(`Unexpected schedule comparison request: ${url}`);
  };
  try {
    mount(<History tasks={[task]} projects={[project]} incarnation="held-comparison" onOpen={noop} onChanged={noop} />);
    click("Observed usage");
    change(findSelect("Counting unit"), "task");
    click("Apply");
    await settle();
    click("Inspect all evidence");
    await settle();
    const detail = document.querySelector(".comparison-fact");
    check(detail?.textContent?.includes("Historical research title") && detail.textContent.includes("historical-schedule") &&
      detail.textContent.includes("original-grant") && detail.textContent.includes("held-occurrence"), "historical schedule attribution was omitted");
    check(detail?.textContent?.includes("Start window ended before execution") && detail.textContent.includes("never executed"), "nonexecution reason was lost");
    check(!detail?.textContent?.includes("tokens") && !detail?.textContent?.includes("0 ms") &&
      !detail?.textContent?.includes("Execution identity") && document.body.textContent?.includes("0 human accepted"), "held origin invented runtime, usage or success");
    click("Close evidence");
    malformed = true;
    click("Inspect all evidence");
    await settle();
    check(document.body.textContent?.includes("Saved schedule attribution could not be read") && !document.querySelector(".comparison-fact"), "malformed attribution was displayed");
  } finally { unmount(); globalThis.fetch = nativeFetch; }
});

Deno.test("History session usage keeps its endpoint, UTC filters, observed zero and unavailable coverage", async () => {
  const requests: URL[] = [];
  const zero: ObservedUsage = {
    status: "observed", partial: true, counters: { input_tokens: 0, cached_input_tokens: 0, cache_write_input_tokens: null, output_tokens: 0, reasoning_output_tokens: 0, total_tokens: 0 },
    observed_responses: 1, source: "Saved response observation", last_observed_at: null, reason: null,
  };
  globalThis.fetch = async (input) => {
    const url = new URL(String(input), "http://127.0.0.1");
    requests.push(url);
    if (url.pathname !== "/api/history/usage") throw new Error(`Unexpected session usage request: ${url}`);
    return new Response(JSON.stringify({ groups: [
      { key: "p1", label: "Fixture", sessions: 2, codex_sessions: 1, claude_sessions: 1, unknown_provider_sessions: 0, sessions_with_observations: 1, sessions_without_observations: 1, usage: zero },
    ], next_cursor: null }));
  };
  try {
    mount(<History tasks={[task]} projects={[project]} incarnation="session-usage-flow" onOpen={noop} onChanged={noop} />);
    click("Observed usage");
    change(findSelect("Project"), "p1");
    change(findSelect("Workflow"), "trip");
    change(findSelect("Role"), "implementer");
    field("From", "2026-11-01");
    field("Through", "2026-11-08");
    click("Apply");
    await settle();
    check(requests.length === 1 && requests[0].searchParams.get("role") === "implementer" && requests[0].searchParams.get("start_date") === "2026-11-01" && requests[0].searchParams.get("project_id") === "p1" && requests[0].searchParams.get("workflow") === "trip", "session filters or endpoint changed");
    check(document.body.textContent?.includes("Provider-reported observed total: 0 tokens") && document.body.textContent.includes("1 without") && document.body.textContent.includes("lifetime observations"), "session observed zero, missing coverage or lifetime scope was lost");
  } finally { unmount(); globalThis.fetch = nativeFetch; }
});

const { Knowledge, SaveKnowledgeSource } = await import("./components/Knowledge");
const { KnowledgeSelector, TaskKnowledgePanel } = await import("./components/KnowledgeSelector");
const { ConversationWorkspace } = await import("./components/ConversationWorkspace");
type KnowledgeFixtureEntry = import("./types").KnowledgeEntry;
type KnowledgeFixtureRevision = import("./types").KnowledgeRevision;
const knowledgeEntry = (): KnowledgeFixtureEntry => ({ id: "knowledge-entry", project_id: "p1", version: 3, approved_revision_id: "revision-approved", latest_draft_id: null, archived_at: null });
const knowledgeRevision = (id = "revision-approved"): KnowledgeFixtureRevision => ({ id, entry_id: "knowledge-entry", parent_revision_id: null, title: "Exact knowledge", statement: "Complete approved statement", category: "note", tags: [], author: "human_control", content_hash: "content-hash", created_at: "2026-11-09", sources: [{ selector: { kind: "historical", source: { task_id: "AJ-1", attempt_id: "old-attempt", kind: "report", id: "old-report" } }, content_hash: "original-source-hash", identity_hash: "identity-hash", repository_scope: null }] });
const knowledgeObservation = (id = "revision-approved"): import("./types").KnowledgeObservation => ({ revision_id: id, check_started_at: "2026-11-09", checked_at: "2026-11-09", state: "verified", fingerprint: "observation-current", sources: [] });
const knowledgeSelectionFixture = (): import("./types").KnowledgeSelection => ({ entry_id: "knowledge-entry", revision_id: "revision-approved", expected_entry_version: 3, observation_fingerprint: "observation-current", acknowledged_warning: false });
function knowledgePreviewFixture(request: import("./types").KnowledgePreviewRequest, omitSecond = false): import("./types").KnowledgePreview {
  return { block: request.selection.length ? "EXACT FROZEN KNOWLEDGE BLOCK" : "", block_hash: "block-hash", block_serialized_bytes: 30, block_limit: 8192, selected_count: request.selection.length, included_count: request.selection.length - (omitSecond ? 1 : 0), omitted_count: omitSecond ? 1 : 0, effective_digest: "digest", fingerprint: "preview-fingerprint", requires_consumer_validation: request.consumer.kind === "task", items: request.selection.map((selection, index) => ({ selection, content_hash: "hash", source_identity_hash: "source-hash", freshness: "verified", checked_at: "2026-11-09", warning: null, disposition: omitSecond && index === 1 ? "omitted_byte_limit" : "included", text_hash: "text-hash" })) };
}
function knowledgeJson(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
}
function toggleKnowledge(label: string): void {
  const owner = [...document.querySelectorAll("label")].find((item) => item.textContent?.includes(label));
  const input = owner?.querySelector<HTMLInputElement>('input[type="checkbox"]');
  if (!input) throw new Error(`Knowledge checkbox missing: ${label}`);
  act(() => input.click());
}
async function settleKnowledge(): Promise<void> { for (let index = 0; index < 5; index++) await settle(); }

Deno.test("knowledge source draft preserves exact selector, explicit replacement and archive history", async () => {
  localStorage.clear();
  let entry = { ...knowledgeEntry(), version: 1, approved_revision_id: null as string | null, latest_draft_id: "revision-draft" as string | null };
  const revisions = new Map<string, KnowledgeFixtureRevision>();
  const mutations: import("./types").KnowledgeCommand[] = [];
  const reads: import("./types").KnowledgeRead[] = [];
  let deferRefresh = false;
  let finishSearch: (() => void) | undefined;
  let finishEntry: (() => void) | undefined;
  const source: import("./types").KnowledgeSourceSelector = { kind: "historical", source: { task_id: "AJ-1", attempt_id: "old-attempt", kind: "report", id: "old-report" } };
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body));
    if (String(url) === "/api/knowledge/command") {
      const request = body as import("./types").KnowledgeCommand; mutations.push(request);
      if (request.kind !== "mutate") throw new Error("unexpected revalidation");
      const mutation = request.request.mutation;
      if (mutation.kind === "draft") {
        const id = mutation.entry_id ? "revision-replacement" : "revision-draft";
        revisions.set(id, { ...knowledgeRevision(id), ...mutation.body, sources: mutation.body.sources.map((selector) => ({ selector, content_hash: "source-hash", identity_hash: "source-id", repository_scope: null })) });
        entry = { ...entry, latest_draft_id: id, version: mutation.expected_version === null ? 1 : mutation.expected_version + 1 };
      } else if (mutation.kind === "approve") entry = { ...entry, version: entry.version + 1, approved_revision_id: mutation.revision_id, latest_draft_id: null };
      else entry = { ...entry, version: entry.version + 1, archived_at: "2026-11-09" };
      return knowledgeJson({ ...entry, operation_id: request.request.operation_id });
    }
    const read = body.read as import("./types").KnowledgeRead; reads.push(read);
    if (read.kind === "search") {
      const revisionId = read.search.include_drafts ? entry.latest_draft_id || entry.approved_revision_id : entry.approved_revision_id;
      const revision = revisionId ? revisions.get(revisionId) : undefined;
      const result = revision && (!entry.archived_at || read.search.include_archived) && revision.title.toLowerCase().includes(read.search.query.toLowerCase())
        ? [{ entry, revision_id: revision.id, title: revision.title }] : [];
      if (deferRefresh) return await new Promise<Response>((resolve) => { finishSearch = () => resolve(knowledgeJson(result)); });
      return knowledgeJson(result);
    }
    if (read.kind === "entry") {
      if (deferRefresh) return await new Promise<Response>((resolve) => { finishEntry = () => resolve(knowledgeJson(entry)); });
      return knowledgeJson(entry);
    }
    if (read.kind === "revision") return knowledgeJson(revisions.get(read.revision_id));
    if (read.kind === "freshness") return knowledgeJson(knowledgeObservation(read.revision_id));
    if (read.kind === "history") return knowledgeJson([{ kind: "draft", entry_version: 1, revision_id: "revision-draft", replaced_revision_id: null, actor: "human_control", created_at: "2026-11-09" }]);
    if (read.kind === "source") return knowledgeJson({ source: knowledgeRevision().sources[0], text: "Exact old report body", checked_at: "2026-11-09" });
    throw new Error("unexpected knowledge route");
  }) as typeof fetch;
  try {
    mount(<SaveKnowledgeSource projectId="p1" source={source} title="Source finding" />);
    click("Save as knowledge"); field("Knowledge statement", "User-authored statement from the source"); click("Save knowledge draft"); await settleKnowledge();
    check(mutations.length === 1 && mutations[0].kind === "mutate" && mutations[0].request.mutation.kind === "draft", "source save granted approval");
    const draft = mutations[0];
    check(draft.kind === "mutate" && draft.request.mutation.kind === "draft" && JSON.stringify(draft.request.mutation.body.sources) === JSON.stringify([source]), "source selector changed or used a snippet");
    check(!("actor" in draft), "browser supplied actor authority");
    mount(<Knowledge projectId="p1" />); await settleKnowledge();
    toggleKnowledge("Include drafts"); await settleKnowledge(); click("Source finding"); await settleKnowledge();
    check(document.body.textContent?.includes("Draft — no approval"), "draft shown as approved");
    toggleKnowledge("Approve revision revision-draft"); click("Approve named revision"); await settleKnowledge();
    click("Open exact source 1"); await settleKnowledge();
    check(document.body.textContent?.includes("Exact old report body"), "exact historical source was not opened");
    const sourceRead = reads.find((read) => read.kind === "source");
    check(sourceRead?.kind === "source" && sourceRead.entry_id === entry.id && sourceRead.revision_id === "revision-draft" && sourceRead.index === 0, "source read substituted current identity");
    click("Edit as draft"); field("Knowledge statement", "Replacement statement"); click("Save knowledge draft"); await settleKnowledge();
    check(entry.approved_revision_id === "revision-draft", "editing removed the old approval");
    toggleKnowledge("Approve revision revision-replacement and replace approved revision revision-draft"); click("Approve named revision"); await settleKnowledge();
    const approval = mutations.filter((item) => item.kind === "mutate" && item.request.mutation.kind === "approve").at(-1);
    check(approval?.kind === "mutate" && approval.request.mutation.kind === "approve" && approval.request.mutation.revision_id === "revision-replacement" && approval.request.mutation.replaces_revision_id === "revision-draft", "replacement omitted named old approval");
    toggleKnowledge("Include drafts"); await settleKnowledge();
    click("Source finding"); await settleKnowledge();
    const resultList = () => document.querySelector(".knowledge-view > ul");
    check(resultList()?.textContent?.includes("revision-replacement"), "default approved search did not open the replacement");
    deferRefresh = true;
    toggleKnowledge("Archive this entry"); click("Archive knowledge entry"); await settleKnowledge();
    check(!!entry.archived_at && revisions.has("revision-draft") && revisions.has("revision-replacement"), "archive lost historical revisions");
    check(finishSearch && finishEntry && findButton("Source finding").disabled, "archive did not retain the old hit behind the pending refresh");
    const readsBeforeNavigation = reads.length;
    click("Source finding");
    await act(async () => finishEntry?.()); await settleKnowledge();
    check(document.querySelector('[aria-label="Knowledge revision"]')?.textContent?.includes("Entry archived") && findButton("Refresh Knowledge").disabled && findButton("Search knowledge").disabled, "detail completion ended busy before the archive search settled");
    click("Source finding");
    check(findButton("Open exact source 1").disabled, "exact source navigation remained enabled during refresh");
    click("Open exact source 1");
    toggleKnowledge("Show revision and lifecycle history");
    check(findButton("Open exact revision revision-draft").disabled, "history navigation remained enabled during refresh");
    click("Open exact revision revision-draft");
    toggleKnowledge("Include drafts"); toggleKnowledge("Include archived");
    await settleKnowledge();
    check(reads.length === readsBeforeNavigation && resultList()?.textContent?.includes("Source finding"), "navigation superseded the pending archive refresh");
    await act(async () => finishSearch?.()); await settleKnowledge();
    check(!findButton("Refresh Knowledge").disabled && !findButton("Search knowledge").disabled && !findButton("Open exact source 1").disabled && !findButton("Open exact revision revision-draft").disabled, "archive refresh did not release busy after both reads settled");
    deferRefresh = false;
    check(!resultList()?.textContent?.includes("Source finding") && document.querySelector('[aria-label="Knowledge revision"]')?.textContent?.includes("Entry archived"), "archive did not refresh default hits and exact archived detail together");
    click("Open exact revision revision-draft"); await settleKnowledge();
    check(document.querySelector('[aria-label="Knowledge revision"]')?.textContent?.includes("Exact revision revision-draft"), "archive removed exact historical revision access");
    toggleKnowledge("Include archived"); await settleKnowledge();
    check(resultList()?.textContent?.includes("Archived"), "archived search hit retained its old lifecycle label");
    click("Source finding"); await settleKnowledge(); click("Open exact revision revision-draft"); await settleKnowledge();
    field("Search project notes", "Source finding");
    const externalRevision = { ...knowledgeRevision("revision-external"), title: "Updated Source finding" };
    revisions.set(externalRevision.id, externalRevision);
    entry = { ...entry, approved_revision_id: externalRevision.id, version: entry.version + 1 };
    deferRefresh = true;
    click("Refresh Knowledge"); await settleKnowledge();
    check(finishSearch && finishEntry, "Refresh Knowledge did not request both hits and detail");
    const refreshSearch = reads.filter((read) => read.kind === "search").at(-1);
    check(refreshSearch?.kind === "search" && refreshSearch.search.query === "Source finding" && refreshSearch.search.include_archived && !refreshSearch.search.include_drafts && refreshSearch.search.after_entry_id === null, "refresh changed search query, filters or first-page semantics");
    await act(async () => finishSearch?.());
    await settleKnowledge();
    check(resultList()?.textContent?.includes("Updated Source finding") && resultList()?.textContent?.includes(externalRevision.id) && resultList()?.textContent?.includes("Archived") && findButton("Refresh Knowledge").disabled, "list response was discarded or ended refresh before exact detail returned");
    await act(async () => finishEntry?.()); await settleKnowledge();
    const refreshedDetail = document.querySelector('[aria-label="Knowledge revision"]')?.textContent;
    check(refreshedDetail?.includes("Exact revision revision-draft") && refreshedDetail.includes(`version ${entry.version}`) && refreshedDetail.includes("Entry archived") && !findButton("Refresh Knowledge").disabled, "late detail response was discarded or replaced the selected historical revision");
    deferRefresh = false;
    const nonmatchingRevision = { ...knowledgeRevision("revision-nonmatching"), title: "Unrelated note" };
    revisions.set(nonmatchingRevision.id, nonmatchingRevision);
    entry = { ...entry, approved_revision_id: nonmatchingRevision.id, version: entry.version + 1 };
    click("Refresh Knowledge"); await settleKnowledge();
    check(!resultList()?.textContent?.trim() && document.querySelector('[aria-label="Knowledge revision"]')?.textContent?.includes("Exact revision revision-draft"), "refresh kept a nonmatching changed revision or dropped exact historical detail");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("knowledge uncertain mutation retains exact body and ID across close and explicit outcome check", async () => {
  localStorage.clear();
  const key = "llmrelay.knowledge.pending.p1";
  const bodies: string[] = [];
  const committed = new Map<string, string>([["other-draft-operation", "other-draft"]]);
  const pendingResponse: { finish?: (response: Response) => void } = {};
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    check(String(url) === "/api/knowledge/command", "unexpected draft request");
    const raw = String(init?.body);
    const { request: { operation_id } } = JSON.parse(raw);
    bodies.push(raw);
    if (bodies.length === 1) {
      return knowledgeJson({ error: "The request was not started.", operation_id, outcome_unknown: false }, 503);
    }
    if (bodies.length === 2) {
      committed.set(operation_id, "revision-draft");
      return knowledgeJson({ error: "The request outcome is unavailable.", operation_id, outcome_unknown: true }, 409);
    }
    if (bodies.length === 3) {
      return knowledgeJson({ error: "The request was refused.", operation_id, outcome_unknown: false }, 409);
    }
    if (bodies.length === 4) return new Response("{");
    if (bodies.length === 5) return new Response(null, { status: 204 });
    if (bodies.length === 6) {
      const response = knowledgeJson({});
      response.text = () => Promise.reject(new TypeError("Connection lost during response read"));
      return response;
    }
    if (bodies.length === 7) return knowledgeJson({
      ...knowledgeEntry(), id: "other-entry", version: 1,
      operation_id: "other-draft-operation", latest_draft_id: committed.get("other-draft-operation"),
    });
    if (bodies.length === 9) {
      committed.set(operation_id, "remounted-draft");
      return await new Promise<Response>((resolve) => { pendingResponse.finish = resolve; });
    }
    return knowledgeJson({ ...knowledgeEntry(), version: 1, operation_id, latest_draft_id: committed.get(operation_id) });
  }) as typeof fetch;
  const open = () => {
    mount(<SaveKnowledgeSource projectId="p1" source={{ kind: "user_assertion" }} title="Uncertain note" />);
    click("Save as knowledge");
  };
  const retry = "Check / retry exact saved operation";
  try {
    open();
    field("Knowledge statement", "Retained text");
    click("Save knowledge draft"); await settleKnowledge();
    check(!localStorage.getItem(key) && !findButton("Save knowledge draft").disabled &&
      findField("Knowledge statement").value === "Retained text", "admission refusal blocked the unchanged draft");
    click("Save knowledge draft"); await settleKnowledge();
    check(bodies.length === 2 && bodies[0] !== bodies[1] && localStorage.getItem(key) === bodies[1],
      "post-work conflict lost the new exact operation");
    unmount(); open(); await settleKnowledge();
    check(bodies.length === 2 && findButton(retry).disabled, "remount resent or enabled unchecked replay");
    toggleKnowledge("I refreshed and checked"); click(retry); await settleKnowledge();
    check(bodies.length === 3 && localStorage.getItem(key) === bodies[1] && findButton(retry).disabled,
      "definite refusal erased an earlier uncertain operation or skipped the next check");
    for (const attempts of [4, 5, 6, 7]) {
      toggleKnowledge("I refreshed and checked"); click(retry); await settleKnowledge();
      check(bodies.length === attempts && localStorage.getItem(key) === bodies[1] &&
        findButton(retry).disabled &&
        !document.body.textContent?.includes("Note saved as a draft."),
      "an unusable response or receipt for another same-project draft cleared the journal");
    }
    toggleKnowledge("I refreshed and checked"); click(retry); await settleKnowledge();
    check(bodies.length === 8 && bodies.slice(2).every((body) => body === bodies[1]) &&
      committed.size === 2 &&
      localStorage.getItem(key) === null && document.body.textContent?.includes("Note saved as a draft."),
      "exact replay changed the body or failed to reconcile the draft");
    open();
    field("Knowledge statement", "Closes before settlement");
    click("Save knowledge draft"); await settleKnowledge();
    check(pendingResponse.finish && localStorage.getItem(key) === bodies[8], "the pending draft was not journaled before send");
    open();
    await settleKnowledge();
    check(findButton(retry).disabled && findButton("Save knowledge draft").closest("fieldset")?.disabled,
      "the remounted editor did not protect the in-flight request");
    const { request: { operation_id } } = JSON.parse(bodies[8]);
    await act(async () => pendingResponse.finish?.(knowledgeJson({ ...knowledgeEntry(), version: 1, operation_id, latest_draft_id: committed.get(operation_id) })));
    await settleKnowledge();
    field("Knowledge statement", "New mounted draft");
    check(bodies.length === 9 && localStorage.getItem(key) === null &&
      !document.querySelector('[aria-label="Pending knowledge operation"]') &&
      !findButton("Save knowledge draft").closest("fieldset")?.disabled &&
      !document.body.textContent?.includes("Note saved as a draft."),
      "settling the original draft failed to unlock the mounted editor or updated it with the old callback");
  } finally { pendingResponse.finish?.(knowledgeJson({})); unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("task knowledge retains selection and exact recovery after refusal, interruption and wrong receipt", async () => {
  localStorage.clear();
  const selectedTask: Task = { ...task, id: "knowledge-recovery", lifecycle: "backlog", active_attempt: undefined,
    knowledge: { selection: null, preparation: null, admission_hold: null, manifests: [], preview_user_text: "canonical" } };
  const key = "llmrelay.task.knowledge.p1.knowledge-recovery";
  const writes: string[] = [];
  let refreshed = 0;
  let confirmed = 0;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const raw = String(init?.body);
    const body = JSON.parse(raw);
    if (String(url) === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body));
    check(String(url) === "/api/command", "unexpected task knowledge request");
    writes.push(raw);
    const { operation_id } = body;
    if (writes.length === 1) return knowledgeJson({ error: "Selection refused", operation_id, outcome_unknown: false }, 409);
    if (writes.length === 2) return knowledgeJson({ error: "Unclassified conflict" }, 409);
    if (writes.length === 3) return knowledgeJson({ error: "Service cannot accept work", operation_id, outcome_unknown: false }, 503);
    if (writes.length === 4) return knowledgeJson({ error: "Worker interrupted", operation_id, outcome_unknown: true }, 503);
    return knowledgeJson({ result: {
      operation_id: writes.length === 5 ? "different-operation" : operation_id,
      entity_kind: "task", entity_id: selectedTask.id, version: selectedTask.version + 1, state: "knowledge_saved",
    } });
  }) as typeof fetch;
  const view = () => <TaskKnowledgePanel task={selectedTask} initialSelection={[knowledgeSelectionFixture()]}
    onChanged={() => { refreshed++; }} onConfirmed={() => { confirmed++; }} />;
  const save = "Save confirmed task knowledge";
  const retry = "Retry exact task knowledge operation";
  try {
    mount(view());
    click("Preview knowledge attachment"); await settleKnowledge();
    toggleKnowledge("I confirm these exact included revisions");
    click(save); await settleKnowledge();
    check(localStorage.getItem(key) === null && !findButton(save).disabled, "fresh refusal lost the confirmed selection");
    click(save); await settleKnowledge();
    check(writes.length === 2 && localStorage.getItem(key) === writes[1] &&
      JSON.parse(writes[1]).request.selection[0].revision_id === "revision-approved",
      "unclassified conflict lost the task request or changed the selected revision");
    unmount(); mount(view()); await settleKnowledge();
    check(writes.length === 2 && findButton(retry).disabled, "remount resent or enabled unchecked task replay");
    click("Refresh task outcome");
    for (const attempts of [3, 4, 5]) {
      toggleKnowledge("I checked the task outcome."); click(retry); await settleKnowledge();
      check(writes.length === attempts && localStorage.getItem(key) === writes[1] &&
        findButton(retry).disabled && confirmed === 0, "refusal, interruption or wrong receipt resolved task recovery");
    }
    toggleKnowledge("I checked the task outcome."); click(retry); await settleKnowledge();
    check(writes.length === 6 && writes.slice(2).every((body) => body === writes[1]) &&
      !localStorage.getItem(key) && confirmed === 1 && refreshed === 2 &&
      document.body.textContent?.includes("Knowledge saved."), "task replay did not confirm the exact operation once");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("knowledge task selection confirms whole-entry omission and refuses stale task preview", async () => {
  localStorage.clear(); const commands: Record<string, unknown>[] = [];
  const second = { ...knowledgeSelectionFixture(), entry_id: "entry-two", revision_id: "revision-two" };
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body));
    if (String(url) === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body, true));
    if (String(url) === "/api/command") { commands.push(body); return knowledgeJson({ result: { operation_id: body.operation_id, entity_kind: "task", version: 9, entity_id: task.id, state: "knowledge_saved" } }); }
    throw new Error("Unexpected task knowledge request");
  }) as typeof fetch;
  let current: Task = { ...task, active_attempt: undefined, lifecycle: "backlog", knowledge: { selection: null, preparation: null, admission_hold: null, manifests: [], preview_user_text: "HOST-CANONICAL-TASK-INPUT" } };
  const view = () => <TaskKnowledgePanel task={current} initialSelection={[knowledgeSelectionFixture(), second]} onChanged={noop} />;
  try {
    mount(view()); click("Preview knowledge attachment"); await settleKnowledge();
    check(document.body.textContent?.includes("revision-two: Omitted in full: byte limit"), "whole entry omission missing");
    toggleKnowledge("I confirm these exact included revisions");
    current = { ...current, version: 8 }; rerender(view()); await settleKnowledge();
    click("Save confirmed task knowledge"); await settleKnowledge(); check(commands.length === 0, "stale preview dispatched");
    click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save confirmed task knowledge"); await settleKnowledge();
    check(commands.length === 1, "confirmed selection did not dispatch once");
    const request = commands[0].request as import("./types").KnowledgePreviewRequest;
    check(request.expected_consumer_version === 8 && request.user_text === "HOST-CANONICAL-TASK-INPUT" && request.selection.length === 2 && !("block" in commands[0]), "task command used rendered authority or stale input");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("knowledge-held rework has reachable save-only and exact explicit continuation", async () => {
  localStorage.clear(); const commands: Record<string, unknown>[] = [];
  let held: Task = { ...task, knowledge: { selection: null, admission_hold: null, preview_user_text: "canonical-task", manifests: [], preparation: { version: 4, parent_attempt_id: "a1", continuation_kind: "single_agent_repair", parent_result_binding_id: "settled-result", parent_review_binding_id: "settled-review", expected_task_version: 7, confirmation: null, hold_reason: "Prepare next-run knowledge: archived inherited revision" } } };
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body));
    if (String(url) === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body));
    commands.push(body);
    const request = body.request as import("./types").PrepareNextRunKnowledge;
    const continuation = request.action === "save_and_continue_rework";
    return knowledgeJson({ result: {
      operation_id: request.operation_id, entity_kind: continuation ? "attempt" : "task",
      version: request.expected_task_version + Number(continuation),
      entity_id: continuation ? "child" : request.task_id,
      state: continuation ? "rework_created" : "knowledge_prepared",
      detail: { child_attempt_id: continuation ? "child" : null, parent_attempt_id: request.parent_attempt_id, preparation_version: 5 },
    } });
  }) as typeof fetch;
  try {
    mount(<TaskKnowledgePanel task={held} onChanged={noop} />);
    check(document.body.textContent?.includes("archived inherited revision"), "existing hold reason was hidden");
    click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save next-run knowledge only"); await settleKnowledge();
    const save = commands[0].request as import("./types").PrepareNextRunKnowledge;
    check(save.action === "save_only" && save.parent_attempt_id === "a1" && save.parent_result_binding_id === "settled-result" && save.parent_review_binding_id === "settled-review" && save.expected_preparation_version === 4, "save-only lost settled parent bindings");
    click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save and continue rework"); await settleKnowledge();
    const continuation = commands[1].request as import("./types").PrepareNextRunKnowledge;
    check(continuation.action === "save_and_continue_rework" && continuation.continuation_kind === "single_agent_repair" && continuation.expected_task_version === 7 && !commands.some((item) => item.kind === "update_task"), "continuation used an unreachable backlog-only command");
    held = { ...held, version: 8, lifecycle: "in_progress", workflow: undefined,
      active_attempt: { ...task.active_attempt!, id: "child-b", phase: "implementing" },
      knowledge: { ...held.knowledge!, preparation: null } };
    rerender(<TaskKnowledgePanel task={held} onChanged={noop} />); await settleKnowledge();
    check(!Array.from(document.querySelectorAll("button")).some((button) => button.textContent?.includes("Save and continue rework")), "consumed parent A controls remained actionable while B ran");
    held = { ...held, lifecycle: "awaiting_review", active_attempt: { ...held.active_attempt!, accepted_snapshot_id: "b-result" } };
    rerender(<TaskKnowledgePanel task={held} onChanged={noop} />); await settleKnowledge();
    click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save next-run knowledge only"); await settleKnowledge();
    const next = commands[2].request as import("./types").PrepareNextRunKnowledge;
    check(next.parent_attempt_id === "child-b" && next.parent_result_binding_id === "b-result" && next.expected_preparation_version === null, "B review preparation reused consumed A identity");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("knowledge exact source unavailable retains original revision identity without current-source fallback", async () => {
  localStorage.clear(); const sourceReads: import("./types").KnowledgeRead[] = [];
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    check(String(url) === "/api/knowledge/read", "missing source triggered a fallback service");
    const { read } = JSON.parse(String(init?.body)) as { read: import("./types").KnowledgeRead };
    if (read.kind === "search") return knowledgeJson([{ entry: knowledgeEntry(), revision_id: "revision-approved", title: "Exact knowledge" }]);
    if (read.kind === "entry") return knowledgeJson(knowledgeEntry());
    if (read.kind === "revision") return knowledgeJson(knowledgeRevision());
    if (read.kind === "freshness") return knowledgeJson(knowledgeObservation());
    if (read.kind === "history") return knowledgeJson([]);
    sourceReads.push(read); return knowledgeJson({ error: "exact original report was removed" }, 409);
  }) as typeof fetch;
  try {
    mount(<Knowledge projectId="p1" />); await settleKnowledge(); click("Exact knowledge"); await settleKnowledge(); click("Open exact source 1"); await settleKnowledge();
    check(sourceReads.length === 1 && sourceReads[0].kind === "source" && sourceReads[0].revision_id === "revision-approved", "exact source identity changed");
    check(document.body.textContent?.includes("no current source was substituted") && document.body.textContent.includes("Complete approved statement"), "missing source hid approved text or claimed current replacement");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("project knowledge revalidation keeps the open revision until an exact response confirms it", async () => {
  localStorage.clear();
  const key = "llmrelay.knowledge.pending.p1";
  const writes: string[] = [];
  const otherOperation = "other-revalidation";
  const boundedSource = {
    identity_hash: "source-identity", original_content_hash: "original-content",
    observed_content_hash: "original-content", state: "verified" as const,
    reason: "Full source freshness detail",
  };
  const oversizedSources = Array.from({ length: 16 }, (_, index) => ({
    ...boundedSource, identity_hash: `source-${index}`,
    state: "needs_revalidation" as const,
    reason: `Repository scope changed: /${"directory/".repeat(450)}`,
  }));
  const revision: KnowledgeFixtureRevision = {
    ...knowledgeRevision(),
    sources: oversizedSources.map((source, index) => ({
      selector: { kind: "repository", commit: "abc", path: `docs/source-${index}.md` },
      content_hash: source.original_content_hash, identity_hash: source.identity_hash,
      repository_scope: {
        repository_path: "/fixture", repository_identity: "/fixture/.git", registered_revision: "abc",
      },
    })),
  };
  check(new TextEncoder().encode(JSON.stringify(oversizedSources)).byteLength > 64 * 1024,
    "the stored source details must exceed the freshness response limit");
  const observations = new Map<string, import("./types").KnowledgeObservation & { operation_id: string }>([[otherOperation, {
    ...knowledgeObservation(revision.id), operation_id: otherOperation,
    fingerprint: "other-observation", sources: oversizedSources.map(({ identity_hash }) => ({
      ...boundedSource, identity_hash,
    })),
  }]]);
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const raw = String(init?.body);
    if (String(url) === "/api/knowledge/command") {
      writes.push(raw);
      const { operation_id, project_id, entry_id, revision_id } = JSON.parse(raw);
      if (!observations.has(operation_id)) observations.set(operation_id, {
        ...knowledgeObservation(revision_id), operation_id, fingerprint: `observation-${observations.size}`,
        checked_at: "2026-11-17T10:00:00Z",
        state: "needs_revalidation", sources: oversizedSources,
      });
      if (writes.length === 1) return knowledgeJson(observations.get(otherOperation));
      const confirmation = {
        kind: "revalidation_confirmed", operation_id, project_id, entry_id, revision_id,
        fingerprint: observations.get(operation_id)?.fingerprint,
      };
      return knowledgeJson(writes.length === 2 ? { ...confirmation, entry_id: "other-entry" } : confirmation);
    }
    const { read } = JSON.parse(raw) as { read: import("./types").KnowledgeRead };
    if (read.kind === "search") return knowledgeJson([{ entry: knowledgeEntry(), revision_id: revision.id, title: revision.title }]);
    if (read.kind === "entry") return knowledgeJson(knowledgeEntry());
    if (read.kind === "revision") return knowledgeJson(revision);
    if (read.kind === "freshness") {
      const { operation_id: _operation, ...latest } = [...observations.values()].at(-1)!;
      return knowledgeJson(latest.sources === oversizedSources
        ? { ...latest, sources: [], sources_omitted: latest.sources.length }
        : latest);
    }
    if (read.kind === "history") return knowledgeJson([]);
    throw new Error("unexpected project knowledge read");
  }) as typeof fetch;
  const detail = () => document.querySelector('[aria-label="Knowledge revision"]')?.textContent;
  const showsCompactFreshness = () => {
    const text = detail() ?? "";
    const omission = text.match(/[^.\n]*\b(?:omitted|too large)\b[^.\n]*/i)?.[0] ?? "";
    return text.includes(revision.id) && text.includes("needs revalidation") &&
      text.includes("2026-11-17T10:00:00Z") &&
      /source|detail/i.test(omission) && omission.includes(String(oversizedSources.length));
  };
  try {
    mount(<Knowledge projectId="p1" />);
    await settleKnowledge(); click(revision.title); await settleKnowledge();
    check(detail()?.includes(boundedSource.reason), "the ordinary read lost source freshness detail");
    click("Revalidate exact revision"); await settleKnowledge();
    const command: import("./types").KnowledgeCommand = JSON.parse(writes[0]);
    check(command.kind === "revalidate" && command.revision_id === revision.id &&
      command.expected_observation === "other-observation" &&
      localStorage.getItem(key) === writes[0] && detail()?.includes(revision.id) &&
      findButton("Edit as draft").disabled && observations.size === 2,
      "another operation's valid observation for the same revision settled the original request");
    click("Refresh Knowledge"); await settleKnowledge();
    check(showsCompactFreshness(), "refresh did not show current freshness and explain omitted details");
    toggleKnowledge("I refreshed and checked");
    click("Check / retry exact saved operation"); await settleKnowledge();
    check(writes.length === 2 && localStorage.getItem(key) === writes[0] &&
      findButton("Edit as draft").disabled,
      "compact confirmation for a different entry settled the original request");
    toggleKnowledge("I refreshed and checked");
    click("Check / retry exact saved operation"); await settleKnowledge();
    check(writes.length === 3 && writes.every((body) => body === writes[0]) &&
      observations.size === 2 && !localStorage.getItem(key) && showsCompactFreshness() &&
      !findButton("Edit as draft").disabled && !document.querySelector('[aria-label="Pending knowledge operation"]'),
      "exact compact confirmation failed to unlock edits or replay created another observation");
    unmount();
    mount(<Knowledge projectId="p1" />);
    await settleKnowledge(); click(revision.title); await settleKnowledge();
    check(showsCompactFreshness() && !findButton("Revalidate exact revision").disabled &&
      writes.length === 3 && observations.size === 2,
      "the same revision did not reopen with its still-oversized freshness observation");
    click("Revalidate exact revision"); await settleKnowledge();
    check(writes.length === 4 && command.kind === "revalidate" &&
      JSON.parse(writes[3]).operation_id !== command.operation_id &&
      observations.size === 3 &&
      JSON.parse(writes[3]).expected_observation === "observation-1" &&
      !localStorage.getItem(key) && showsCompactFreshness(),
      "the next revalidation did not use the current compact observation fingerprint");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("W04 conversation drafts follow selection through a late follow-up receipt", async () => {
  const previousProtocolResponder = protocolFixtureResponder;
  const previousFetch = globalThis.fetch;
  const instanceId = "conversation-draft-fixture";
  protocolFixtureResponder = () => Promise.resolve(protocolFixture([...allFeatures, "conversation_v1"], instanceId));
  localStorage.clear();
  const profile: import("./types").ConversationProfile = {
    id: "profile", project_id: "p1", execution_config_revision_id: "config", model: "gpt-6.1-sol",
    effort: "medium", instructions: "", instructions_hash: "instructions", profile_hash: "profile-hash",
  };
  const admission: import("./types").ConversationAdmission = {
    id: "admission", profile_revision_id: profile.id, recorded_state: "active", evidence_hash: "evidence",
    probe_invocation_id: "probe", live_eligibility_checked: false,
  };
  const conversations: import("./types").ConversationSummary[] = ["a", "b"].map((id) => ({
    id, project_id: "p1", admission_id: admission.id, state: "idle", generation: `generation-${id}`,
    session_id: `session-${id}`, reservation_state: "running", active_turn_id: null,
    binding_valid: true, is_probe: false, created_at: "2026-11-09", updated_at: "2026-11-09",
  }));
  let finishRelease: (() => void) | undefined;
  let receiptChecks = 0;
  const sent: import("./types").ConversationMutation[] = [];
  const composer = () => document.querySelector<HTMLTextAreaElement>("#conversation-input")!;
  const view = (sourceConversationId: string) => <ConversationWorkspace projectId="p1" revision="1"
    sourceConversationId={sourceConversationId} onOpenSetup={noop} onOpenProviders={noop} onPromote={noop} />;
  try {
    globalThis.fetch = (async () => knowledgeJson(snapshotAt(instanceId, "1"))) as typeof fetch;
    await getState();
    globalThis.fetch = (async (_url, init) => {
      const { operation } = JSON.parse(String(init?.body)) as {
        operation: import("./types").ConversationRead | import("./types").ConversationMutation;
      };
      if (operation.action === "workspace_identity") return knowledgeJson({ result: { project_id: "p1", storage_scope: "d".repeat(64) } });
      if (operation.action === "list") return knowledgeJson({ result: { items: conversations, next_cursor: null } });
      if (operation.action === "profiles") return knowledgeJson({ result: { items: [profile], next_cursor: null } });
      if (operation.action === "admissions") return knowledgeJson({ result: { items: [admission], next_cursor: null } });
      if (operation.action === "messages") return knowledgeJson({ result: { messages: [], through_sequence: 0, history_coverage: "partial" } });
      if (operation.action === "detail") {
        const conversation = conversations.find((item) => item.id === operation.conversation_id);
        return knowledgeJson({ result: { conversation, profile, admission, unresolved_operation: false,
          unresolved_operation_id: null, requests: [], events: [], next_after: 0, has_more: false,
          history_coverage: "partial" } });
      }
      if (operation.action === "receipt") {
        if (++receiptChecks === 2) await new Promise<void>((resolve) => { finishRelease = resolve; });
        return knowledgeJson({ result: { operation_id: operation.operation_id, request_hash: operation.request_hash,
          found: true, kind: "submit", delivery_state: "bound", conversation_id: "b", generation: "generation-b",
          profile_revision_id: profile.id, admission_id: admission.id, state: "completed", quiescence: null } });
      }
      if (operation.action !== "submit") throw new Error("Unexpected conversation operation");
      sent.push(operation);
      return knowledgeJson({ result: { conversation_id: "b" } });
    }) as typeof fetch;
    mount(view("a"));
    await settleKnowledge();
    change(composer(), "Draft for A");
    const list = document.querySelector('[aria-label="Saved conversations"]')!;
    const [openA, openB] = list.querySelectorAll<HTMLButtonElement>("li button");
    act(() => openB.click());
    await settleKnowledge();
    check(composer().value === "" && sent.length === 0,
      "switching to B carried A's draft or dispatched a mutation");
    change(composer(), "Send only to B");
    click("Send follow-up");
    await settleKnowledge();
    check(sent.length === 1 && sent[0].action === "submit" && sent[0].conversation_id === "b" &&
      sent[0].input === "Send only to B", "Send follow-up used a different conversation or draft");
    click("Continue after confirmed outcome");
    await settleKnowledge();
    check(!!finishRelease, "the second receipt did not defer");
    change(composer(), "New draft for B");
    change(composer(), "Send only to B");
    rerender(view("b"));
    rerender(view("a"));
    await settleKnowledge();
    check(composer().value === "Draft for A",
      "returning to A lost its draft before the receipt arrived");
    finishRelease?.();
    await settleKnowledge();
    check(openA.getAttribute("aria-current") === "true" &&
      composer().value === "Draft for A" && sent.length === 1,
      "B's late receipt replaced A's draft or resent an operation");
    act(() => openB.click());
    await settleKnowledge();
    check(composer().value === "Send only to B", "B's late receipt erased a newer draft with identical text");
  } finally {
    finishRelease?.();
    unmount();
    localStorage.clear();
    protocolFixtureResponder = previousProtocolResponder;
    globalThis.fetch = (async () => knowledgeJson(snapshotAt("test-instance", "1"))) as typeof fetch;
    try { await getState(); } finally { globalThis.fetch = previousFetch; }
  }
});

Deno.test("conversation knowledge start submit and steer bind original operation and keep uncertain identity", async () => {
  const previousProtocolResponder = protocolFixtureResponder;
  const previousFetch = globalThis.fetch;
  protocolFixtureResponder = () => Promise.resolve(protocolFixture([...allFeatures, "conversation_v1"], "knowledge-conversation-fixture"));
  try {
  globalThis.fetch = (async () => knowledgeJson(snapshotAt("knowledge-conversation-fixture", "1"))) as typeof fetch;
  await getState();
  const profile: import("./types").ConversationProfile = { id: "profile", project_id: "p1", execution_config_revision_id: "config", model: "gpt-6.1-sol", effort: "medium", instructions: "", instructions_hash: "instructions", profile_hash: "profile-hash" };
  const admission: import("./types").ConversationAdmission = { id: "admission", profile_revision_id: profile.id, recorded_state: "active", evidence_hash: "evidence", probe_invocation_id: "probe", live_eligibility_checked: false };
  for (const action of ["start", "submit", "steer"] as const) {
    localStorage.clear();
    let version = 9; const previews: import("./types").KnowledgePreviewRequest[] = [];
    const sent: import("./types").ConversationMutation[] = [];
    const conversation: import("./types").ConversationSummary = { id: "conversation", project_id: "p1", admission_id: admission.id, state: action === "steer" ? "running" : "idle", generation: "generation", session_id: "session", reservation_state: "running", active_turn_id: action === "steer" ? "turn-exact" : null, binding_valid: true, is_probe: false, created_at: "2026-11-09", updated_at: "2026-11-09" };
    globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body));
      if (String(url) === "/api/knowledge/read") {
        const read = body.read as import("./types").KnowledgeRead;
        if (read.kind === "search") return knowledgeJson([{ entry: knowledgeEntry(), title: "Exact knowledge", revision_id: "revision-approved" }]);
        if (read.kind === "revision") return knowledgeJson(knowledgeRevision());
        if (read.kind === "freshness") return knowledgeJson(knowledgeObservation());
        if (read.kind === "conversation_consumer") return knowledgeJson({ conversation_id: conversation.id, expected_consumer_version: version, state: conversation.state, generation: conversation.generation, active_turn_id: conversation.active_turn_id, binding_valid: true });
        if (read.kind === "manifest") return knowledgeJson({ id: read.manifest_id, project_id: "p1",
          binding: { kind: "conversation_operation", operation_id: read.manifest_id === "confirmed-manifest" ? "old-operation" : "unresolved-operation", assembled_input_hash: "assembled", complete_operation_hash: "complete" },
          preview: { block: "Frozen exact knowledge evidence", items: [] }, sources: [], created_at: "2026-11-09" });
      }
      if (String(url) === "/api/knowledge/preview") { previews.push(body); return knowledgeJson(knowledgePreviewFixture(body)); }
      const operation = body.operation as import("./types").ConversationRead | import("./types").ConversationMutation;
      if (operation.action === "workspace_identity") return knowledgeJson({ result: { project_id: "p1", storage_scope: "c".repeat(64) } });
      if (operation.action === "list") return knowledgeJson({ result: { items: action === "start" ? [] : [conversation], next_cursor: null } });
      if (operation.action === "profiles") return knowledgeJson({ result: { items: [profile], next_cursor: null } });
      if (operation.action === "admissions") return knowledgeJson({ result: { items: [admission], next_cursor: null } });
      if (operation.action === "messages") return knowledgeJson({ result: { messages: [{ id: "confirmed-message", source: { kind: "user", conversation_id: conversation.id, operation_id: "old-operation" }, first_sequence: 1, last_sequence: 1, text: "Original visible user message", content_hash: "message-hash", selectable: true, coverage: "confirmed" }], through_sequence: 1, history_coverage: "partial" } });
      if (operation.action === "detail") {
        const pending = sent.find((item) => item.action === "with_knowledge");
        return knowledgeJson({ result: { conversation, profile, admission, unresolved_operation: !!pending, unresolved_operation_id: pending?.operation_id ?? null, requests: [], events: [
        { sequence: 1, kind: "user_message", operation_id: "old-operation", turn_id: "old-turn", observed_at: "2026-11-09", payload: { input: "Original visible user message", knowledge_manifest_id: "confirmed-manifest" } },
        ...(pending ? [{ sequence: 2, kind: "user_message", operation_id: pending.operation_id, turn_id: null, observed_at: "2026-11-09", payload: { input: "Original send input", knowledge_manifest_id: "unresolved-manifest" } }] : []),
      ], next_after: 2, has_more: false, history_coverage: "partial" } });
      }
      if (operation.action === "receipt") return knowledgeJson({ result: { operation_id: operation.operation_id, request_hash: operation.request_hash, found: false, kind: null, delivery_state: null, conversation_id: null, generation: null, profile_revision_id: null, admission_id: null, state: null, quiescence: null } });
      sent.push(operation as import("./types").ConversationMutation);
      throw new TypeError("response lost after reservation");
    }) as typeof fetch;
    const view = () => <ConversationWorkspace projectId="p1" revision="revision" sourceConversationId={action === "start" ? undefined : conversation.id} onOpenSetup={noop} onOpenProviders={noop} onPromote={noop} />;
    try {
      mount(view()); await settleKnowledge();
      if (action === "start") change(findSelect("Verified conversation profile"), "admission");
      change(document.querySelector<HTMLTextAreaElement>("#conversation-input")!, "Original send input");
      click("Find approved notes"); await settleKnowledge(); click("Exact knowledge"); await settleKnowledge();
      click(action === "steer" ? "Prepare steer with knowledge" : action === "start" ? "Prepare start with knowledge" : "Prepare follow-up with knowledge"); await settleKnowledge();
      click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions");
      if (action !== "start") {
        version++;
        click(action === "steer" ? "Steer active turn" : "Send follow-up"); await settleKnowledge();
        check(sent.length === 0 && document.body.textContent?.includes("Prepare, preview and confirm again"), "stale consumer dispatched");
        click(action === "steer" ? "Prepare steer with knowledge" : "Prepare follow-up with knowledge"); await settleKnowledge(); click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions");
      }
      click(action === "start" ? "Ask / start conversation" : action === "submit" ? "Send follow-up" : "Steer active turn"); await settleKnowledge();
      check(sent.length === 1 && sent[0].action === "with_knowledge", "selected operation bypassed wrapper");
      const wrapper = sent[0] as Extract<import("./types").ConversationMutation, { action: "with_knowledge" }>;
      const preview = previews.at(-1)!;
      check(preview.consumer.kind === "conversation" && JSON.stringify(preview.consumer.operation) === JSON.stringify(wrapper.operation) && wrapper.operation_id === wrapper.operation.operation_id && wrapper.operation.input === "Original send input", "preview and confirmation operation differ");
      check(wrapper.expected_consumer_version === (action === "start" ? 0 : version) && wrapper.preview_fingerprint === "preview-fingerprint" && wrapper.selection[0].revision_id === "revision-approved" && !("block" in wrapper), "conversation used rendered attachment authority");
      const journalKey = Array.from({ length: localStorage.length }, (_, index) => localStorage.key(index)).find((key) => key?.startsWith("llmrelay.conversation.request."));
      check(!!journalKey, "unknown operation was not retained");
      const retained = localStorage.getItem(journalKey!);
      check(!!retained?.includes(wrapper.operation_id), "retained operation identity changed");
      unmount(); mount(view()); await settleKnowledge();
      check(sent.length === 1 && localStorage.getItem(journalKey!)?.includes(wrapper.operation_id), "reload resubmitted or regenerated an unknown operation");
      if (action !== "start") {
        check(document.body.textContent?.includes("Original visible user message"), "user text replaced by assembled knowledge");
        check(document.body.textContent?.includes("Operation delivery confirmed; provider reading and understanding unverified"), "confirmed operation projection lost its delivery label");
        check(document.body.textContent?.includes("Reserved input recorded; delivery unverified"), "sending event was mislabeled as confirmed delivery");
        check(document.body.textContent?.includes("Frozen exact knowledge evidence"), "unverified delivery hid frozen manifest evidence");
        check(!document.body.textContent?.includes("Confirmed user-message event recorded"), "raw send intent claimed confirmation");
        const originalJournal = JSON.parse(retained!);
        const currentJournal = JSON.parse(localStorage.getItem(journalKey!)!);
        check(sent.length === 1 && currentJournal.body === originalJournal.body && currentJournal.hash === originalJournal.hash, "delivery inspection changed uncertain identity or resent input");
      }
    } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
  }
  } finally {
    protocolFixtureResponder = previousProtocolResponder;
    // A state observation fences the cached opt-in descriptor through the real API.
    globalThis.fetch = (async () => knowledgeJson(snapshotAt("test-instance", "1"))) as typeof fetch;
    try { await getState(); } finally { globalThis.fetch = previousFetch; }
  }
});

Deno.test("task creation with knowledge creates reachable draft before canonical preview and confirmation", async () => {
  localStorage.clear(); const calls: Array<{ path: string; body: Record<string, unknown> }> = [];
  const created: Task = { ...task, id: "created-knowledge-draft", active_attempt: undefined, lifecycle: "backlog", version: 1, knowledge: { selection: null, preparation: null, admission_hold: null, manifests: [], preview_user_text: "HOST-CANONICAL-CREATED-TASK" } };
  let savedId: string | undefined;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const path = String(url); const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
    calls.push({ path, body });
    if (path === "/api/state") return knowledgeJson({ ...liveBase, tasks: [created], projects: [project] });
    if (path === "/api/knowledge/read") {
      const read = body.read as import("./types").KnowledgeRead;
      if (read.kind === "search") return knowledgeJson([{ entry: knowledgeEntry(), title: "Exact knowledge", revision_id: "revision-approved" }]);
      if (read.kind === "revision") return knowledgeJson(knowledgeRevision());
      if (read.kind === "freshness") return knowledgeJson(knowledgeObservation());
    }
    if (path === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body as unknown as import("./types").KnowledgePreviewRequest));
    if (path === "/api/command" && body.kind === "create_task") return knowledgeJson({ result: { entity_kind: "task", entity_id: created.id, version: 1, state: "created" } });
    if (path === "/api/command" && body.kind === "set_task_knowledge") return knowledgeJson({ result: { operation_id: body.operation_id, entity_kind: "task", entity_id: created.id, version: 2, state: "knowledge_saved" } });
    throw new Error(`Unexpected knowledge create route ${path}`);
  }) as typeof fetch;
  try {
    mount(<TaskForm projects={[project]} selectedProjectId="p1" onClose={noop} onSaved={(id) => { savedId = id; }} />);
    field("Title", "Task with knowledge"); click("Find approved notes"); await settleKnowledge(); click("Exact knowledge"); await settleKnowledge(); click("Save draft"); await settleKnowledge();
    const create = calls.find((call) => call.body.kind === "create_task");
    check(create?.body.ready === false && !calls.some((call) => call.body.kind === "make_ready"), "selection dispatched work before confirmation");
    check(document.body.textContent?.includes(created.id), "failed attachment would leave an unreachable draft");
    click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save confirmed task knowledge"); await settleKnowledge();
    const saved = calls.find((call) => call.body.kind === "set_task_knowledge");
    const request = saved?.body.request as import("./types").KnowledgePreviewRequest | undefined;
    check(request?.user_text === "HOST-CANONICAL-CREATED-TASK" && request.expected_consumer_version === 1 && savedId === created.id, "task creation failed canonical preview-before-confirmation sequence");
    check(!calls.some((call) => call.body.kind === "make_ready"), "knowledge save implicitly made work ready");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("W07 knowledge attachment advances the cursor and keeps later-page selections through a new query", async () => {
  localStorage.clear();
  const selectedTask: Task = { ...task, id: "knowledge-pagination-task", lifecycle: "backlog",
    active_attempt: undefined, knowledge: { selection: null, preparation: null, admission_hold: null,
      manifests: [], preview_user_text: "Canonical attachment destination" } };
  const hit = (index: number) => {
    const id = String(index).padStart(3, "0");
    const revision_id = `revision-${id}`;
    return { entry: { ...knowledgeEntry(), id: `entry-${id}`, approved_revision_id: revision_id },
      revision_id, title: `Approved entry ${id}` };
  };
  const later = hit(51);
  const projectUnavailable = "The project is unavailable; select an existing project";
  const searches: import("./types").KnowledgeSearch[] = [];
  const saves: import("./types").Command[] = [];
  let finishStaleSearch: ((response: Response) => void) | undefined;
  globalThis.fetch = (async (url, init) => {
    const body = JSON.parse(String(init?.body));
    if (String(url) === "/api/command") {
      saves.push(body);
      return knowledgeJson({ result: { operation_id: body.operation_id, entity_kind: "task", entity_id: selectedTask.id, version: 8, state: "knowledge_saved" } });
    }
    if (String(url) === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body));
    const read = body.read as import("./types").KnowledgeRead;
    if (read.kind === "search") {
      searches.push(read.search);
      if (read.search.query === "unavailable project") return knowledgeJson({ error: projectUnavailable }, 409);
      if (read.search.query === "replacement") return knowledgeJson([hit(200)]);
      if (!read.search.after_entry_id) return knowledgeJson(Array.from({ length: 50 }, (_, index) => hit(index + 1)));
      if (read.search.after_entry_id === "entry-050") return knowledgeJson(Array.from({ length: 50 }, (_, index) => hit(index + 51)));
      return await new Promise<Response>((resolve) => { finishStaleSearch = resolve; });
    }
    if (read.kind === "revision") return knowledgeJson({ ...knowledgeRevision(later.revision_id),
      entry_id: later.entry.id, title: later.title });
    if (read.kind === "freshness") return knowledgeJson(knowledgeObservation(later.revision_id));
    throw new Error("Unexpected knowledge paging request");
  }) as typeof fetch;
  try {
    mount(<TaskKnowledgePanel task={selectedTask} onChanged={noop} />);
    click("Find approved notes");
    await settleKnowledge();
    click("Load more approved knowledge");
    await settleKnowledge();
    click(later.title);
    await settleKnowledge();
    click("Load more approved knowledge");
    await settleKnowledge();
    check(!!finishStaleSearch, "the third page did not defer");
    field("Find approved notes", "replacement");
    click("Find approved notes");
    await settleKnowledge();
    finishStaleSearch?.(knowledgeJson([hit(101)]));
    await settleKnowledge();
    check(searches.map((search) => search.after_entry_id).join("|") === "|entry-050|entry-100|" &&
      searches.every((search) => search.limit === 50 && !search.include_drafts && !search.include_archived) &&
      document.body.textContent?.includes("Approved entry 200") &&
      !document.body.textContent.includes("Approved entry 101") &&
      !document.body.textContent.includes("Load more approved knowledge") &&
      findButton(`Remove revision ${later.revision_id}`),
      "changing search accepted a late page, carried its cursor, or discarded the selection");
    click("Preview knowledge attachment");
    await settleKnowledge();
    toggleKnowledge("I confirm these exact included revisions");
    click("Save confirmed task knowledge");
    await settleKnowledge();
    const saved = saves[0];
    const request = saved?.request as import("./types").KnowledgePreviewRequest | undefined;
    check(saves.length === 1 && saved?.kind === "set_task_knowledge" &&
      request?.consumer.kind === "task" && request.consumer.task_id === selectedTask.id &&
      request.user_text === "Canonical attachment destination" &&
      request.selection.length === 1 && request.selection[0].entry_id === later.entry.id &&
      request.selection[0].revision_id === later.revision_id,
      "later-page selection did not reach the exact task attachment");
    field("Find approved notes", "unavailable project");
    click("Find approved notes");
    await settleKnowledge();
    check(document.querySelector(".knowledge-selector .error-notice pre")?.textContent === projectUnavailable,
      "knowledge search changed the service error text before passing it to ErrorNotice");
  } finally {
    finishStaleSearch?.(knowledgeJson([]));
    unmount();
    globalThis.fetch = nativeFetch;
    localStorage.clear();
  }
});

Deno.test("knowledge restored observation requires explicit revalidation before preview despite prior acknowledgement", async () => {
  localStorage.clear(); let previews = 0;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body));
    if (String(url) === "/api/knowledge/preview") { previews++; return knowledgeJson(knowledgePreviewFixture(body)); }
    const read = body.read as import("./types").KnowledgeRead;
    if (read.kind === "search") return knowledgeJson([{ entry: knowledgeEntry(), title: "Exact knowledge", revision_id: "revision-approved" }]);
    if (read.kind === "revision") return knowledgeJson(knowledgeRevision());
    if (read.kind === "freshness") return knowledgeJson({ ...knowledgeObservation(), state: "needs_revalidation", restore_operation_id: "restore-exact", sources: [{ state: "needs_revalidation", reason: "restored environment", identity_hash: "source", original_content_hash: "original", observed_content_hash: null }] });
    throw new Error("Unexpected restored selection request");
  }) as typeof fetch;
  try {
    mount(<KnowledgeSelector projectId="p1" consumer={{ project_id: "p1", consumer: { kind: "task", task_id: task.id, parent_attempt_id: null, continuation: null, parent_binding_id: null }, expected_consumer_version: 7, user_text: "canonical-task" }} onConfirm={noop} />);
    click("Find approved notes"); await settleKnowledge(); click("Exact knowledge"); await settleKnowledge();
    check(document.body.textContent?.includes("requires a new explicit Revalidate"), "restore remedy missing");
    click("Preview knowledge attachment"); await settleKnowledge(); check(previews === 0, "restore marker accepted a warning acknowledgement");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});

Deno.test("report source action keeps the historical attempt and never prefills a report preview as complete evidence", async () => {
  localStorage.clear(); const { ReportList } = await import("./components/TaskReports");
  const saved: import("./types").KnowledgeCommand[] = [];
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => { saved.push(JSON.parse(String(init?.body))); return knowledgeJson({ ...knowledgeEntry(), version: 1, latest_draft_id: "draft-from-report" }); }) as typeof fetch;
  try {
    mount(<ReportList projectId="p1" taskId="AJ-1" attemptId="historical-attempt" started error="" content={{ task_id: "AJ-1", attempt_id: "historical-attempt", content_revision: "old-content", truncated: true, records: [{ kind: "report", id: "historical-report", role: "implementer", created_at: "2026-11-09", outcome: "candidate_ready", summary: "Bounded report preview" }] }} />);
    click("Save as knowledge"); check(findField("Knowledge statement").value === "", "bounded report preview was presented as a complete statement");
    field("Knowledge statement", "My explicit source-based statement"); click("Save knowledge draft"); await settleKnowledge();
    const command = saved[0];
    check(command.kind === "mutate" && command.request.mutation.kind === "draft" && command.request.mutation.body.sources[0].kind === "historical" && command.request.mutation.body.sources[0].source.attempt_id === "historical-attempt" && command.request.mutation.body.sources[0].source.id === "historical-report", "source action redirected to the current attempt");
  } finally { unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
});


Deno.test("knowledge mutation late completions cannot close a new project editor or replace its pending operation", async () => {
  for (const outcome of ["success", "refusal", "uncertain"] as const) {
    localStorage.clear();
    let finish: ((response: Response) => void) | undefined;
    let fail: ((cause: Error) => void) | undefined;
    let originalBody = "";
    let sends = 0;
    const destination: import("./types").KnowledgeCommand = { kind: "mutate", request: { operation_id: "destination-operation", project_id: "p2", mutation: { kind: "draft", entry_id: null, expected_version: null, body: { title: "Destination note", statement: "Destination text", category: "note", tags: [], sources: [{ kind: "user_assertion" }] } } } };
    const destinationBody = JSON.stringify(destination);
    const oldKey = "llmrelay.knowledge.pending.p1";
    const newKey = "llmrelay.knowledge.pending.p2";
    globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
      check(String(url) === "/api/knowledge/command", "scope-switch flow issued an unexpected read or mutation");
      sends++; originalBody = String(init?.body);
      return await new Promise<Response>((resolve, reject) => { finish = resolve; fail = reject; });
    }) as typeof fetch;
    const view = (projectId: string) => <SaveKnowledgeSource projectId={projectId} source={{ kind: "user_assertion" }} title="Scoped note" />;
    try {
      mount(view("p1")); click("Save as knowledge"); field("Knowledge statement", "Original text"); click("Save knowledge draft"); await settleKnowledge();
      check(!!finish && localStorage.getItem(oldKey) === originalBody, "original operation was not published before switching");
      localStorage.setItem(newKey, destinationBody);
      rerender(view("p2")); await settleKnowledge();
      check(document.querySelector('[aria-label="Pending knowledge operation"]')?.textContent?.includes("destination-operation"), "destination did not load its own pending operation");
      await act(async () => {
        if (outcome === "uncertain") fail?.(new TypeError("old scope response lost"));
        else {
          const { request: { operation_id } } = JSON.parse(originalBody);
          finish?.(outcome === "refusal"
            ? knowledgeJson({ error: "old scope refused", operation_id, outcome_unknown: false }, 409)
            : knowledgeJson({ ...knowledgeEntry(), operation_id, version: 1, latest_draft_id: "old-draft" }));
        }
      });
      await settleKnowledge();
      check(localStorage.getItem(newKey) === destinationBody && document.querySelector('[aria-label="Pending knowledge operation"]')?.textContent?.includes("destination-operation"), `${outcome} completion discarded the destination operation or closed its editor`);
      check(!document.body.textContent?.includes("Note saved as a draft.") && !document.body.textContent?.includes("old scope"), `${outcome} completion wrote status or invoked callbacks in the new scope`);
      check(sends === 1, "scope switching retried or dispatched another operation");
      check(localStorage.getItem(oldKey) === (outcome === "uncertain" ? originalBody : null), `${outcome} completion changed old-scope retention semantics`);
    } finally { fail?.(new TypeError("scope flow cleanup")); unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
  }
});

Deno.test("task knowledge late completions preserve new task state callbacks and pending storage", async () => {
  for (const outcome of ["success", "refusal", "uncertain"] as const) {
    localStorage.clear();
    let finish: ((response: Response) => void) | undefined;
    let fail: ((cause: Error) => void) | undefined;
    let originalBody = "";
    let sends = 0;
    const callbacks: string[] = [];
    const first: Task = { ...task, id: "scope-a", active_attempt: undefined, lifecycle: "backlog", knowledge: { selection: null, preparation: null, admission_hold: null, manifests: [], preview_user_text: "canonical-a" } };
    // Keep the project fixed so this exercises task identity, independently of project switching.
    const second: Task = { ...first, id: "scope-b" };
    const destination: import("./types").Command = { kind: "set_task_knowledge", operation_id: "destination-task-operation", request: { project_id: "p1", user_text: "canonical-b", expected_consumer_version: second.version, consumer: { kind: "task", task_id: second.id, parent_attempt_id: null, continuation: null, parent_binding_id: null }, selection: [] }, preview_fingerprint: "destination-preview" };
    const destinationBody = JSON.stringify(destination);
    const oldKey = "llmrelay.task.knowledge.p1.scope-a";
    const newKey = "llmrelay.task.knowledge.p1.scope-b";
    globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body));
      if (String(url) === "/api/knowledge/preview") return knowledgeJson(knowledgePreviewFixture(body));
      check(String(url) === "/api/command", "task scope-switch flow issued an unexpected request");
      sends++; originalBody = String(init?.body);
      return await new Promise<Response>((resolve, reject) => { finish = resolve; fail = reject; });
    }) as typeof fetch;
    const view = (current: Task) => <TaskKnowledgePanel task={current} onChanged={() => { callbacks.push(`changed:${current.id}`); }} onConfirmed={() => { callbacks.push(`confirmed:${current.id}`); }} />;
    try {
      mount(view(first)); click("Preview knowledge attachment"); await settleKnowledge(); toggleKnowledge("I confirm these exact included revisions"); click("Save confirmed task knowledge"); await settleKnowledge();
      check(!!finish && localStorage.getItem(oldKey) === originalBody, "task operation was not published before switching");
      localStorage.setItem(newKey, destinationBody);
      rerender(view(second)); await settleKnowledge();
      check(document.body.textContent?.includes("destination-task-operation"), "new task did not load its own pending operation");
      await act(async () => {
        if (outcome === "uncertain") fail?.(new TypeError("old task response lost"));
        else finish?.(outcome === "refusal" ? knowledgeJson({ error: "old task refused", operation_id: JSON.parse(originalBody).operation_id, outcome_unknown: false }, 409) : knowledgeJson({ result: { operation_id: JSON.parse(originalBody).operation_id, entity_kind: "task", version: first.version + 1, entity_id: first.id, state: "knowledge_saved" } }));
      });
      await settleKnowledge();
      check(callbacks.length === 0 && !document.body.textContent?.includes("Knowledge saved.") && !document.body.textContent?.includes("old task"), `${outcome} completion updated the new task or invoked callbacks`);
      check(localStorage.getItem(newKey) === destinationBody && document.body.textContent?.includes("destination-task-operation") && findButton("Save confirmed task knowledge").disabled, `${outcome} completion discarded the new task's pending operation`);
      check(sends === 1, "scope switching retried or dispatched another operation");
      check(localStorage.getItem(oldKey) === (outcome === "uncertain" ? originalBody : null), `${outcome} completion changed task retention semantics`);
    } finally { fail?.(new TypeError("task scope flow cleanup")); unmount(); globalThis.fetch = nativeFetch; localStorage.clear(); }
  }
});

const { registerScheduleTests } = await import("./scheduleTests/schedules");
registerScheduleTests({
  Recipes, liveBase, initialized, noop, knowledgePreviewFixture, knowledgeJson,
  mount, unmount, rerender, check, click, findButton, settleKnowledge, toggleKnowledge,
  nativeFetch, command, getState, recipeScheduleExecutionPreview, protocolFixture,
  allFeatures, ProtocolError, ApiError, snapshotAt,
  getProtocolFixtureResponder: () => protocolFixtureResponder,
  setProtocolFixtureResponder: (responder) => { protocolFixtureResponder = responder; },
});
