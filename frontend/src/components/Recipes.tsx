import { localTime } from "../localTime";
import { isWorkflowProvider } from "../types";
import { ErrorNotice } from "./ErrorNotice";
import { useEffect, useRef, useState } from "react";
import { ApiError, command, operationId, scheduleExecutionCommandIsCurrent } from "../api";
import { SingleAgentSelectionFields, emptySingleAgentSelection, type SingleAgentSelection } from "./RoleSettings";
import {
  type AppState,
  type ProfileSet,
  type Project,
  type RecipeSchedule,
  type ScheduleExecutionCommand,
  type Role,
  type RoleConfig,
  roleLabel,
  ROLES,
  type TaskRecipe,
} from "../types";

const blankRoles = (): Record<Role, RoleConfig> =>
  Object.fromEntries(
    ROLES.map((
      role,
    ) => [role, { provider: "codex", model: "", effort: "medium" }]),
  ) as Record<Role, RoleConfig>;
type ProfileDraft = {
  id?: string;
  version?: number;
  name: string;
  roles: Record<Role, RoleConfig>;
};
type RecipeDraft = {
  family?: "trip" | "single_agent";
  selection?: SingleAgentSelection;
  id?: string;
  version?: number;
  name: string;
  title: string;
  description: string;
  criteria: string;
  priority: number;
  profileRevisionId: string;
  checkIds: string[];
};
type ScheduleDraft = {
  id?: string;
  version?: number;
  name: string;
  recipeRevisionId: string;
  cadence: "daily" | "weekly";
  anchorUtc: string;
};
const blankRecipe = (): RecipeDraft => ({
  name: "",
  title: "",
  description: "",
  criteria: "",
  priority: 0,
  profileRevisionId: "",
  checkIds: [],
});
const blankSchedule = (): ScheduleDraft => ({
  name: "",
  recipeRevisionId: "",
  cadence: "daily",
  anchorUtc: "",
});

type PendingRecipeCommand = {
  version: 1;
  resource: string;
  body: { kind: string; project_id: string; operation_id: string; [key: string]: unknown };
};
const pendingStorageKey = "llmrelay.m9.pending-commands.v1";
const commandFields: Record<string, string[]> = {
  upsert_profile_set: ["profile_set_id", "expected_version", "name", "roles"],
  archive_profile_set: ["profile_set_id", "expected_version"],
  upsert_task_recipe: ["recipe_id", "expected_version", "name", "title", "description", "acceptance_criteria", "priority", "profile_revision_id", "required_check_ids"],
  upsert_single_agent_recipe: ["recipe_id", "expected_version", "recipe"],
  archive_task_recipe: ["recipe_id", "expected_version"],
  create_draft_from_recipe: ["recipe_id", "recipe_revision_id", "expected_recipe_version"],
  upsert_recipe_schedule: ["schedule_id", "expected_version", "name", "recipe_revision_id", "cadence", "anchor_utc"],
  pause_recipe_schedule: ["schedule_id", "expected_version"],
  resume_recipe_schedule: ["schedule_id", "expected_version"],
  archive_recipe_schedule: ["schedule_id", "expected_version"],
  authorize_recipe_schedule_execution: ["request", "preview_digest"],
  stop_recipe_schedule_occurrence: ["schedule_id", "expected_version", "binding"],
  request_recipe_schedule_occurrence_stop: ["intent"],
};
const resourceFor = (body: PendingRecipeCommand["body"]): string => {
  const type = body.kind.includes("profile_set") ? "profile" :
    body.kind.includes("schedule") ? "schedule" : "recipe";
  const request = body.kind === "request_recipe_schedule_occurrence_stop" ? body.intent : body.request;
  const id = ["authorize_recipe_schedule_execution", "request_recipe_schedule_occurrence_stop"].includes(body.kind) && request && typeof request === "object" && "schedule_id" in request ? request.schedule_id : type === "profile" ? body.profile_set_id :
    type === "schedule" ? body.schedule_id : body.recipe_id;
  return `${body.project_id}:${type}:${typeof id === "string" ? id : "new"}`;
};
const stoppedOccurrenceKey = (body: PendingRecipeCommand["body"]): string | undefined => {
  const target = body.kind === "request_recipe_schedule_occurrence_stop" ? body.intent :
    body.kind === "stop_recipe_schedule_occurrence" ? body.binding : undefined;
  return target && typeof target === "object" && "occurrence_id" in target && typeof target.occurrence_id === "string"
    ? `${body.project_id}:${target.occurrence_id}` : undefined;
};
const validPending = (value: unknown): value is PendingRecipeCommand => {
  if (!value || typeof value !== "object") return false;
  const entry = value as Record<string, unknown>;
  if (entry.version !== 1 || !entry.body || typeof entry.body !== "object") return false;
  const body = entry.body as Record<string, unknown>;
  const fields = typeof body.kind === "string" ? commandFields[body.kind] : undefined;
  if (!fields || typeof body.project_id !== "string" || !body.project_id ||
    typeof body.operation_id !== "string" || !body.operation_id ||
    Object.keys(body).sort().join() !== ["kind", "project_id", "operation_id", ...fields].sort().join() ||
    fields.some((field) => body[field] === undefined)) return false;
  if (["authorize_recipe_schedule_execution", "stop_recipe_schedule_occurrence", "request_recipe_schedule_occurrence_stop"].includes(String(body.kind)) && !scheduleExecutionCommandIsCurrent(body)) return false;
  const id = body.profile_set_id ?? body.recipe_id ?? body.schedule_id;
  if (id !== undefined && id !== null && typeof id !== "string") return false;
  if (String(body.kind).startsWith("archive_") || body.kind === "pause_recipe_schedule" ||
    body.kind === "resume_recipe_schedule" || body.kind === "create_draft_from_recipe") {
    if (typeof id !== "string" || !id) return false;
  }
  const expected = body.expected_version ?? body.expected_recipe_version;
  if (expected !== undefined && expected !== null &&
    (!Number.isSafeInteger(expected) || Number(expected) < 1)) return false;
  if (String(body.kind).startsWith("archive_") || body.kind === "pause_recipe_schedule" ||
    body.kind === "resume_recipe_schedule" || body.kind === "create_draft_from_recipe") {
    if (typeof expected !== "number") return false;
  }
  if (body.kind === "upsert_profile_set" &&
    (typeof body.name !== "string" || !body.roles || typeof body.roles !== "object" ||
      Array.isArray(body.roles) || Object.keys(body.roles).sort().join() !== [...ROLES].sort().join() ||
      ROLES.some((role) => {
        const config = (body.roles as Record<string, unknown>)[role];
        if (!config || typeof config !== "object" || Array.isArray(config)) return true;
        const fields = config as Record<string, unknown>;
        return Object.keys(fields).sort().join() !== "effort,model,provider" ||
          !isWorkflowProvider(fields.provider) ||
          typeof fields.model !== "string" || typeof fields.effort !== "string";
      }))) return false;
  if (body.kind === "upsert_single_agent_recipe") {
    if (!body.recipe || typeof body.recipe !== "object" || Array.isArray(body.recipe)) return false;
    const recipe = body.recipe as Record<string, unknown>;
    if (["name", "title", "description"].some((key) => typeof recipe[key] !== "string") || !Number.isSafeInteger(recipe.priority) || !Array.isArray(recipe.acceptance_criteria) || recipe.acceptance_criteria.some((item) => typeof item !== "string") || !recipe.selection || typeof recipe.selection !== "object" || Array.isArray(recipe.selection)) return false;
    const selection = recipe.selection as Record<string, unknown>;
    if (selection.family !== "single_agent" || selection.workspace_mode !== "isolated_worktree" || typeof selection.execution_config_revision_id !== "string" || typeof selection.profile_revision_id !== "string" || !Array.isArray(selection.check_ids) || selection.check_ids.some((id) => typeof id !== "string") || (selection.preset !== undefined && !["single_agent", "repository_research", "build_and_review"].includes(String(selection.preset))) || (selection.reviewer_profile_revision_id !== undefined && typeof selection.reviewer_profile_revision_id !== "string")) return false;
  }
  if (body.kind === "upsert_task_recipe" &&
    (["name", "title", "description", "profile_revision_id"].some((field) => typeof body[field] !== "string") ||
      !Array.isArray(body.acceptance_criteria) || body.acceptance_criteria.some((item) => typeof item !== "string") ||
      !Array.isArray(body.required_check_ids) || body.required_check_ids.some((item) => typeof item !== "string") ||
      typeof body.priority !== "number" || !Number.isFinite(body.priority))) return false;
  if (body.kind === "upsert_recipe_schedule" &&
    (["name", "recipe_revision_id", "anchor_utc"].some((field) => typeof body[field] !== "string") ||
      !["daily", "weekly"].includes(String(body.cadence)))) return false;
  if (body.kind === "create_draft_from_recipe" && typeof body.recipe_revision_id !== "string") return false;
  return entry.resource === resourceFor(body as PendingRecipeCommand["body"]);
};
const readPending = (): PendingRecipeCommand[] => {
  const raw = sessionStorage.getItem(pendingStorageKey);
  if (!raw) return [];
  const entries: unknown = JSON.parse(raw);
  if (!Array.isArray(entries) || entries.length > 100 || !entries.every(validPending) ||
    new Set(entries.map((entry) => entry.resource)).size !== entries.length) {
    throw new Error("Saved recipe recovery data is invalid. Mutations are blocked until it is inspected.");
  }
  return entries;
};
const writePending = (entries: PendingRecipeCommand[]) =>
  sessionStorage.setItem(pendingStorageKey, JSON.stringify(entries));
const samePending = (left: PendingRecipeCommand, right: PendingRecipeCommand) =>
  left.resource === right.resource &&
  JSON.stringify(left.body) === JSON.stringify(right.body);
const receiptIdentity = (entry: PendingRecipeCommand): string => JSON.stringify(entry);
// Removes only this exact request from the current journal, so entries added
// meanwhile by another form instance survive. On storage failure it is kept.
const settlePending = (settled: PendingRecipeCommand): boolean => {
  try {
    const entries = readPending();
    const remaining = entries.filter((entry) => !samePending(entry, settled));
    if (remaining.length !== entries.length) writePending(remaining);
    return true;
  } catch {
    return false;
  }
};
const unsettledMessage =
  "The request finished, but this browser could not clear its saved recovery copy. Refresh and check the current state; Retry exact pending request sends that same request again, not a new one.";

export function Recipes({ state, project, onChanged, onOpenTask }: {
  state: AppState;
  project?: Project;
  onChanged: () => void;
  onOpenTask: (taskId: string) => void;
}) {
  const [profile, setProfile] = useState<ProfileDraft>({
    name: "",
    roles: blankRoles(),
  });
  const [recipe, setRecipe] = useState<RecipeDraft>(blankRecipe);
  const [schedule, setSchedule] = useState<ScheduleDraft>(blankSchedule);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState(false);
  const [checkedReceipts, setCheckedReceipts] = useState<string[]>([]);
  const [requestedStops, setRequestedStops] = useState<string[]>([]);
  const identities = useRef(new Map<string, string>());
  const projectId = project?.id;
  const execution = state.workflow_execution?.find((item) => item.project_id === projectId);
  const [formProjectId, setFormProjectId] = useState(projectId);
  // Aborted on unmount or project change: a request already sent still
  // settles its journal entry, but no longer updates this form or navigates.
  const lifecycle = useRef(new AbortController());
  useEffect(() => {
    const current = new AbortController();
    lifecycle.current = current;
    return () => current.abort();
  }, [projectId]);
  let journal: { entries: PendingRecipeCommand[]; fault: string };
  try {
    journal = { entries: readPending(), fault: "" };
  } catch (cause) {
    journal = { entries: [], fault: cause instanceof Error ? cause.message : String(cause) };
  }
  if (formProjectId !== projectId) {
    setFormProjectId(projectId);
    setProfile({ name: "", roles: blankRoles() });
    setRecipe(blankRecipe());
    setSchedule(blankSchedule());
    setError("");
    setNotice("");
    setPending(false);
    setCheckedReceipts([]);
    setRequestedStops([]);
    identities.current.clear();
  }
  const profiles = state.profile_sets.filter((item) =>
    item.project_id === projectId
  );
  const recipes = state.task_recipes.filter((item) =>
    item.project_id === projectId
  );
  const schedules = state.recipe_schedules.filter((item) =>
    item.project_id === projectId
  );
  const checks = (state.trip_checks || []).filter((item) =>
    item.project_id === projectId &&
    (item.enabled === true || item.enabled === 1)
  );
  const currentConfig = project?.trip?.active_config_revision_id;
  const enabledChecks = checks.filter((item) =>
    item.config_revision_id === currentConfig
  );
  const ready = project?.trip?.readiness === "ready" && !!currentConfig;
  const submit = async (body: { kind: string; [key: string]: unknown }) => {
    if (!projectId || pending) return undefined;
    const signal = lifecycle.current.signal;
    const keyed = { ...body, project_id: projectId };
    const key = JSON.stringify(keyed);
    const resource = resourceFor(keyed as PendingRecipeCommand["body"]);
    const id = identities.current.get(key) || operationId();
    const entry: PendingRecipeCommand = {
      version: 1,
      resource,
      body: { ...keyed, operation_id: id } as PendingRecipeCommand["body"],
    };
    try {
      const entries = readPending();
      if (entries.some((item) => item.resource === resource)) {
        setError("This resource has a pending request. Use Retry exact pending request to recover its result before another action.");
        return undefined;
      }
      if (entries.length >= 100) {
        throw new Error("Too many requests are waiting for recovery. Retry or resolve them first.");
      }
      writePending([...entries, entry]);
    } catch (cause) {
      setError(`Could not save this request for recovery, so it was not sent: ${cause instanceof Error ? cause.message : String(cause)}`);
      return undefined;
    }
    identities.current.set(key, id);
    setPending(true);
    try {
      const response = await command(entry.body);
      const cleared = settlePending(entry);
      if (signal.aborted) return undefined;
      const stopped = stoppedOccurrenceKey(entry.body);
      if (stopped) setRequestedStops((items) => items.includes(stopped) ? items : [...items, stopped]);
      identities.current.delete(key);
      setError(cleared ? "" : unsettledMessage);
      setNotice("Saved. The latest state is loading.");
      onChanged();
      return response.result;
    } catch (cause) {
      const ambiguous = cause instanceof ApiError && cause.ambiguous;
      const cleared = !ambiguous && settlePending(entry);
      if (signal.aborted) return undefined;
      const message = cause instanceof Error ? cause.message : String(cause);
      if (ambiguous) {
        onChanged();
        setError(`${message} The outcome is uncertain. Refresh and check the current schedule before recovering the exact saved request; your edited draft was kept.`);
      } else {
        identities.current.delete(key);
        setError(`${message} Your edited draft was kept.${cleared ? "" : ` ${unsettledMessage}`}`);
      }
      return undefined;
    } finally {
      if (!signal.aborted) setPending(false);
    }
  };
  const retryPending = async (entry: PendingRecipeCommand) => {
    if (pending || entry.body.project_id !== projectId || entry.body.kind === "authorize_recipe_schedule_execution") return;
    if (["authorize_recipe_schedule_execution", "stop_recipe_schedule_occurrence", "request_recipe_schedule_occurrence_stop"].includes(entry.body.kind) && !checkedReceipts.includes(receiptIdentity(entry))) return;
    const signal = lifecycle.current.signal;
    let stillPending: boolean;
    try {
      stillPending = readPending().some((item) => samePending(item, entry));
    } catch {
      setError("The saved request could not be read, so nothing was sent.");
      return;
    }
    if (!stillPending) {
      setError("");
      setNotice("This pending request was already resolved. The latest state is loading.");
      onChanged();
      return;
    }
    setCheckedReceipts((items) => items.filter((id) => id !== receiptIdentity(entry)));
    setPending(true);
    try {
      const response = await command(entry.body);
      const cleared = settlePending(entry);
      if (signal.aborted) return;
      const stopped = stoppedOccurrenceKey(entry.body);
      if (stopped) setRequestedStops((items) => items.includes(stopped) ? items : [...items, stopped]);
      const result = response.result;
      if (typeof result?.entity_id === "string" && typeof result.version === "number") {
        const { entity_id, version } = result;
        const apply = <T extends { id?: string; version?: number }>(
          draft: T, id: unknown, sameCreate: boolean,
        ): T =>
          draft.id === (id ?? undefined) && (draft.version ?? 0) <= version &&
              (id !== null || sameCreate)
            ? { ...draft, id: entity_id, version }
            : draft;
        if (entry.body.kind === "upsert_profile_set") setProfile((draft) => apply(
          draft, entry.body.profile_set_id,
          draft.name === entry.body.name && ROLES.every((role) => {
            const saved = (entry.body.roles as Record<Role, RoleConfig>)[role];
            const current = draft.roles[role];
            return current.provider === saved.provider && current.model === saved.model &&
              current.effort === saved.effort;
          }),
        ));
        if (entry.body.kind === "upsert_task_recipe") setRecipe((draft) =>
          draft.family === "single_agent" ? draft : apply(
            draft, entry.body.recipe_id,
            draft.name === entry.body.name && draft.title === entry.body.title &&
              draft.description === entry.body.description && draft.priority === entry.body.priority &&
              draft.profileRevisionId === entry.body.profile_revision_id &&
              JSON.stringify(draft.criteria.split("\n").map((text) => text.trim()).filter(Boolean)) ===
                JSON.stringify(entry.body.acceptance_criteria) &&
              JSON.stringify(draft.checkIds) === JSON.stringify(entry.body.required_check_ids),
          ));
        if (entry.body.kind === "upsert_single_agent_recipe") setRecipe((draft) => {
          if (draft.family !== "single_agent") return draft;
          const saved = entry.body.recipe as Record<string, unknown>;
          const selection = saved.selection as Record<string, unknown>;
          const current = draft.selection;
          return apply(draft, entry.body.recipe_id,
            draft.name === saved.name &&
            draft.title === saved.title && draft.description === saved.description &&
            draft.priority === saved.priority &&
            JSON.stringify(draft.criteria.split("\n").map((text) => text.trim()).filter(Boolean)) === JSON.stringify(saved.acceptance_criteria) &&
            (current?.preset ?? "single_agent") === (selection.preset ?? "single_agent") &&
            current?.execution_config_revision_id === selection.execution_config_revision_id &&
            current?.profile_revision_id === selection.profile_revision_id &&
            current?.reviewer_profile_revision_id === selection.reviewer_profile_revision_id &&
            JSON.stringify(current?.check_ids) === JSON.stringify(selection.check_ids));
        });
        if (entry.body.kind === "upsert_recipe_schedule") setSchedule((draft) => apply(
          draft, entry.body.schedule_id,
          draft.name === entry.body.name && draft.recipeRevisionId === entry.body.recipe_revision_id &&
            draft.cadence === entry.body.cadence && draft.anchorUtc === entry.body.anchor_utc,
        ));
        if (entry.body.kind === "create_draft_from_recipe") onOpenTask(result.entity_id);
      }
      setError(cleared ? "" : unsettledMessage);
      setCheckedReceipts((items) => items.filter((id) => id !== receiptIdentity(entry)));
      setNotice(
        "Pending request recovered. The latest state is loading. Select the recovered record before editing it if this form has changed.",
      );
      onChanged();
    } catch (cause) {
      if (signal.aborted) return;
      setError(`${cause instanceof Error ? cause.message : String(cause)}. The original request still has an unknown result. Refresh and inspect the current state; the exact request remains saved for reconciliation.`);
      onChanged();
    } finally {
      if (!signal.aborted) setPending(false);
    }
  };
  const chooseProfile = (item: ProfileSet) => {
    setProfile({
      id: item.id,
      version: item.version,
      name: item.name,
      roles: structuredClone(item.roles),
    });
    setError("");
  };
  const chooseRecipe = (item: TaskRecipe) => {
    setRecipe({
      family: item.family ?? "trip",
      selection: item.family === "single_agent" ? { preset: item.preset, execution_config_revision_id: item.execution_config_revision_id ?? "", profile_revision_id: item.primary_profile_revision_id ?? "", reviewer_profile_revision_id: item.reviewer_profile_revision_id ?? undefined, check_ids: item.required_check_ids } : undefined,
      id: item.id,
      version: item.version,
      name: item.name,
      title: item.title,
      description: item.description,
      criteria: item.acceptance_criteria.join("\n"),
      priority: item.priority,
      profileRevisionId: profiles.some((profile) =>
          profile.revision_id === item.profile_revision_id && !profile.archived
        )
        ? item.profile_revision_id ?? ""
        : "",
      checkIds: [],
    });
    setNotice(
      "Editing uses the current check matrix. Select required checks explicitly; historical check IDs were not mapped by name.",
    );
  };
  const chooseSchedule = (item: RecipeSchedule) => {
    setSchedule({
      id: item.id,
      version: item.version,
      name: item.name,
      recipeRevisionId: item.recipe_revision_id,
      cadence: item.cadence,
      anchorUtc: item.anchor_utc,
    });
    setError("");
  };
  const saveProfile = async () => {
    const result = await submit({
      kind: "upsert_profile_set",
      profile_set_id: profile.id ?? null,
      expected_version: profile.version ?? null,
      name: profile.name,
      roles: profile.roles,
    });
    if (
      typeof result?.entity_id === "string" &&
      typeof result.version === "number"
    ) {
      const { entity_id: id, version } = result;
      setProfile((draft) => ({ ...draft, id, version }));
    }
  };
  const saveRecipe = async () => {
    const result = await submit(recipe.family === "single_agent" ? {
      kind: "upsert_single_agent_recipe", recipe_id: recipe.id ?? null, expected_version: recipe.version ?? null,
      recipe: { name: recipe.name, title: recipe.title, description: recipe.description, acceptance_criteria: recipe.criteria.split("\n").map((text) => text.trim()).filter(Boolean), priority: recipe.priority, selection: { family: "single_agent", workspace_mode: "isolated_worktree", ...(recipe.selection ?? emptySingleAgentSelection(execution)) } },
    } : {
      kind: "upsert_task_recipe",
      recipe_id: recipe.id ?? null,
      expected_version: recipe.version ?? null,
      name: recipe.name,
      title: recipe.title,
      description: recipe.description,
      acceptance_criteria: recipe.criteria.split("\n").map((text) =>
        text.trim()
      ).filter(Boolean),
      priority: recipe.priority,
      profile_revision_id: recipe.profileRevisionId,
      required_check_ids: recipe.checkIds,
    });
    if (
      typeof result?.entity_id === "string" &&
      typeof result.version === "number"
    ) {
      const { entity_id: id, version } = result;
      setRecipe((draft) =>
        draft.family === recipe.family && draft.id === recipe.id && draft.version === recipe.version
          ? { ...draft, id, version }
          : draft
      );
    }
  };
  const saveSchedule = async () => {
    const result = await submit({
      kind: "upsert_recipe_schedule",
      schedule_id: schedule.id ?? null,
      expected_version: schedule.version ?? null,
      name: schedule.name,
      recipe_revision_id: schedule.recipeRevisionId,
      cadence: schedule.cadence,
      anchor_utc: schedule.anchorUtc,
    });
    if (
      typeof result?.entity_id === "string" &&
      typeof result.version === "number"
    ) {
      const { entity_id: id, version } = result;
      setSchedule((draft) => ({ ...draft, id, version }));
    }
  };
  if (!project) {
    return (
      <section className="recipes-page">
        <header className="page-heading">
          <h1>Task templates</h1>
        </header>
        <p>
          Choose a project in the sidebar to save task templates and schedule drafts.
        </p>
      </section>
    );
  }
  return (
    <section className="recipes-page">
      <header className="page-heading">
        <div>
          <span className="eyebrow">{project.display_name}</span>
          <h1>Task templates</h1>
          <p>
            Save instructions you use often. Each template or schedule creates a draft you can edit before you queue it.
          </p>
        </div>
      </header>
      {project.queue_paused && (
        <p className="warning">
          Project pickup is paused. Drafts can still be created; they will not
          enter the queue.
        </p>
      )}
      {!ready && recipe.family !== "single_agent" && (
        <p className="warning">
          Activate this project’s TRIP configuration before saving or creating
          templates.
        </p>
      )}
      {error && <ErrorNotice error={error} />}
      {notice && <p role="status">{notice}</p>}
      {journal.fault && <ErrorNotice error={journal.fault} />}
      {journal.entries.filter((entry) => entry.body.project_id === projectId).map((entry) => (
        <div className="warning" key={entry.resource}>
          {entry.body.kind} has an unknown result for {entry.resource}. The current state can be inspected,
          but its snapshot does not prove failure. Your edited form stays separate.
          {["authorize_recipe_schedule_execution", "stop_recipe_schedule_occurrence", "request_recipe_schedule_occurrence_stop"].includes(entry.body.kind) && <>
            <p>Refresh and check this schedule’s grant and occurrence history before recovering the saved operation. Recovery asks for the original receipt with the same operation identity.</p>
            <button disabled={pending} onClick={() => onChanged()}>Refresh schedule outcome</button>
            <label><input type="checkbox" checked={checkedReceipts.includes(receiptIdentity(entry))} onChange={(event) => setCheckedReceipts((items) => event.target.checked ? [...items, receiptIdentity(entry)] : items.filter((id) => id !== receiptIdentity(entry)))} />I checked this schedule’s outcome.</label>
            <details><summary>Technical details</summary><pre>{JSON.stringify(entry.body, null, 2)}</pre></details>
          </>}
          {entry.body.kind === "authorize_recipe_schedule_execution" ? (
            <p>Automatic execution is retired. This saved request is historical and cannot be retried. Refresh to inspect its recorded outcome.</p>
          ) : <button disabled={pending || (["stop_recipe_schedule_occurrence", "request_recipe_schedule_occurrence_stop"].includes(entry.body.kind) && !checkedReceipts.includes(receiptIdentity(entry)))} onClick={() => void retryPending(entry)}>
            Retry exact pending request
          </button>}
        </div>
      ))}

      <section className="panel">
        <h2>Saved agent settings</h2>
        <p className="hint">
          These are saved role configurations. Each task still needs its own
          activation before Queue task; saving does not qualify a model.
        </p>
        <div className="recipe-list">
          {profiles.map((item) => (
            <article key={item.id}>
              <strong>{item.name}</strong> · revision {item.revision} ·{" "}
              {item.archived ? "Archived" : "Available"}
              <p className="hint">
                Pinned configuration {item.config_revision_id} · hash{" "}
                {item.configuration_hash.slice(0, 12)}
              </p>
              <div className="button-row">
                <button
                  disabled={item.archived || pending}
                  onClick={() => chooseProfile(item)}
                >
                  Edit
                </button>
                <button
                  disabled={item.archived || pending}
                  onClick={() =>
                    void submit({
                      kind: "archive_profile_set",
                      profile_set_id: item.id,
                      expected_version: item.version,
                    })}
                >
                  Archive
                </button>
              </div>
            </article>
          ))}
        </div>
        <h3>{profile.id ? "Edit profile set" : "New profile set"}</h3>
        <label>
          Name{" "}
          <input
            value={profile.name}
            onChange={(event) =>
              setProfile({ ...profile, name: event.target.value })}
          />
        </label>
        <div className="recipe-role-grid">
          {ROLES.map((role) => (
            <div key={role} className="recipe-role-row">
              <strong>{roleLabel(role)}</strong>
              <label>
                Provider{" "}
                <select
                  value={profile.roles[role].provider}
                  onChange={(event) =>
                    setProfile({
                      ...profile,
                      roles: {
                        ...profile.roles,
                        [role]: {
                          ...profile.roles[role],
                          provider: event.target
                            .value as RoleConfig["provider"],
                        },
                      },
                    })}
                >
                  <option value="codex">Codex</option>
                  <option value="claude">Claude</option>
                  <option value="agy">Antigravity (AGY)</option>
                </select>
              </label>
              <label>
                Model{" "}
                <input
                  value={profile.roles[role].model}
                  onChange={(event) =>
                    setProfile({
                      ...profile,
                      roles: {
                        ...profile.roles,
                        [role]: {
                          ...profile.roles[role],
                          model: event.target.value,
                        },
                      },
                    })}
                />
              </label>
              <label>
                Effort{" "}
                <input
                  value={profile.roles[role].effort}
                  onChange={(event) =>
                    setProfile({
                      ...profile,
                      roles: {
                        ...profile.roles,
                        [role]: {
                          ...profile.roles[role],
                          effort: event.target.value,
                        },
                      },
                    })}
                />
              </label>
            </div>
          ))}
        </div>
        <div className="button-row">
          <button
            disabled={!ready || pending}
            onClick={() => void saveProfile()}
          >
            Save profile set
          </button>
          <button
            disabled={pending}
            onClick={() => setProfile({ name: "", roles: blankRoles() })}
          >
            New
          </button>
        </div>
      </section>

      <section className="panel">
        <h2>Task templates</h2>
        <div className="recipe-list">
          {recipes.map((item) => (
            <article key={item.id}>
              <strong>{item.name}</strong> · revision {item.revision} ·{" "}
              {item.archived ? "Archived" : "Available"}
              <p className="hint">
                {item.family === "single_agent" ? (item.preset ?? "single_agent").replaceAll("_", " ") : "TRIP"} · Pinned configuration {item.execution_config_revision_id ?? item.config_revision_id} · workflow{" "}
                {item.workflow_version} · hash {item.workflow_hash.slice(0, 12)}
              </p>
              {item.revisions && <details><summary>Saved revisions and pins</summary><ul>{item.revisions.map((revision) => <li key={revision.id}>Revision {revision.revision} · {revision.family === "single_agent" ? revision.preset.replaceAll("_", " ") : "TRIP"} · {revision.workflow_version}<small>Configuration {revision.execution_config_revision_id ?? "TRIP pinned configuration"} · Primary {revision.primary_profile_revision_id ?? "TRIP profile set"}{revision.reviewer_profile_revision_id ? ` · Reviewer ${revision.reviewer_profile_revision_id}` : ""}</small></li>)}</ul></details>}
              {item.family !== "single_agent" && item.config_revision_id !== currentConfig && (
                <p className="warning">
                  Pinned configuration is superseded. Save a current profile set
                  and template before creating a draft.
                </p>
              )}
              <div className="button-row">
                <button
                  disabled={item.archived || pending || (item.family === "single_agent" && !!item.preset && item.preset !== "single_agent")}
                  onClick={() => chooseRecipe(item)}
                >
                  Edit
                </button>
                <button
                  disabled={item.archived || pending || (item.family === "single_agent" && !!item.preset && item.preset !== "single_agent") || (item.family !== "single_agent" && (!ready || item.config_revision_id !== currentConfig))}
                  onClick={async () => {
                    const result = await submit({
                      kind: "create_draft_from_recipe",
                      recipe_id: item.id,
                      recipe_revision_id: item.revision_id,
                      expected_recipe_version: item.version,
                    });
                    if (typeof result?.entity_id === "string") {
                      onOpenTask(result.entity_id);
                    }
                  }}
                >
                  Create draft
                </button>
                <button
                  disabled={item.archived || pending}
                  onClick={() =>
                    void submit({
                      kind: "archive_task_recipe",
                      recipe_id: item.id,
                      expected_version: item.version,
                    })}
                >
                  Archive
                </button>
              </div>
            </article>
          ))}
        </div>
        <h3>{recipe.id ? "Edit template" : "New template"}</h3>
        <label>Workflow<select value={recipe.family ?? "trip"} onChange={(event) => setRecipe({ ...recipe, family: event.target.value as "trip" | "single_agent", selection: emptySingleAgentSelection(execution) })}><option value="trip">TRIP</option><option value="single_agent">Single agent presets</option></select></label>
        {recipe.family === "single_agent" && <SingleAgentSelectionFields execution={execution} value={recipe.selection ?? emptySingleAgentSelection(execution)} onChange={(selection) => setRecipe({ ...recipe, selection })} disabled={pending} />}
        <label>
          Name{" "}
          <input
            value={recipe.name}
            onChange={(event) =>
              setRecipe({ ...recipe, name: event.target.value })}
          />
        </label>
        <label>
          Task title{" "}
          <input
            value={recipe.title}
            onChange={(event) =>
              setRecipe({ ...recipe, title: event.target.value })}
          />
        </label>
        <label>
          Description{" "}
          <textarea
            value={recipe.description}
            onChange={(event) =>
              setRecipe({ ...recipe, description: event.target.value })}
          />
        </label>
        <label>
          Acceptance criteria, one per line{" "}
          <textarea
            value={recipe.criteria}
            onChange={(event) =>
              setRecipe({ ...recipe, criteria: event.target.value })}
          />
        </label>
        <label>
          Priority{" "}
          <input
            type="number"
            value={recipe.priority}
            onChange={(event) =>
              setRecipe({ ...recipe, priority: Number(event.target.value) })}
          />
        </label>
        {recipe.family !== "single_agent" && <><label>
          Profile revision{" "}
          <select
            value={recipe.profileRevisionId}
            onChange={(event) =>
              setRecipe({ ...recipe, profileRevisionId: event.target.value })}
          >
            <option value="">Select a current profile revision</option>
            {profiles.filter((item) =>
              !item.archived && item.config_revision_id === currentConfig
            ).map((item) => (
              <option key={item.revision_id} value={item.revision_id}>
                {item.name} · revision {item.revision}
              </option>
            ))}
          </select>
        </label>
        <fieldset>
          <legend>Required verification checks</legend>
          {enabledChecks.map((item) => (
            <label key={item.id}>
              <input
                type="checkbox"
                checked={recipe.checkIds.includes(item.id)}
                onChange={(event) =>
                  setRecipe({
                    ...recipe,
                    checkIds: event.target.checked
                      ? [...recipe.checkIds, item.id]
                      : recipe.checkIds.filter((id) => id !== item.id),
                  })}
              />
              {item.check_key} · {item.category}
            </label>
          ))}
        </fieldset>
        <p className="hint">
          The active configuration and workflow are pinned on save. Check
          selection here constrains the Manager’s later selection; it creates no
          selected-check rows.
        </p></>}
        {recipe.family === "single_agent" && <p className="hint">Saving pins the exact definition, configuration, profile revisions and checks. Create draft leaves the task for you to queue. Schedules create drafts; queue each task yourself.</p>}
        <div className="button-row">
          <button
            disabled={pending || (recipe.family === "single_agent" ? !recipe.selection?.profile_revision_id || (recipe.selection.preset === "build_and_review" && !recipe.selection.reviewer_profile_revision_id) : !ready || !recipe.profileRevisionId)}
            onClick={() => void saveRecipe()}
          >
            Save template
          </button>
          <button disabled={pending} onClick={() => setRecipe(blankRecipe())}>
            New
          </button>
        </div>
      </section>

      <section className="panel">
        <h2>Draft schedules</h2>
        <p className="hint">
          Daily means every 24 hours; weekly means every 7 days from the UTC
          anchor. Local display times can shift with daylight saving time.
          This service must be running. Missed time is summarized without catch-up runs.
          Schedules create drafts only. Review each draft before making it Ready.
        </p>
        <div className="recipe-list">
          {schedules.map((item) => (
            <article key={item.id}>
              <strong>{item.name}</strong> ·{" "}
              {item.archived ? "Archived" : item.paused ? "Paused" : "Enabled"}
              {" "}
              · {item.cadence}
              <p>
                Scheduled template: {item.recipe_name}
                {item.recipe_archived ? " (archived; cannot enable)" : ""}
                {item.recipe_family !== "single_agent" && item.recipe_config_revision_id !== currentConfig
                  ? " (configuration superseded; save a current template and edit this schedule)"
                  : ""}
              </p>
              <p>
                Template version {item.recipe_revision_id} · Anchor{" "}
                {localTime(item.anchor_utc, "Not armed")} · Next{" "}
                {localTime(item.next_fire_utc, "Not armed")}
              </p>
              {item.last_fire && (
                <p>
                  Last {item.last_fire.outcome.replaceAll("_", " ")} at{" "}
                  {localTime(item.last_fire.scheduled_for_utc)}
                  {item.last_fire.task_id &&
                    ` · task ${item.last_fire.task_id}`}
                  {item.last_fire.reason && ` · ${item.last_fire.reason}`}
                  {item.last_fire.missed_count > 0 &&
                    ` · ${item.last_fire.missed_count} missed (${localTime(item.last_fire.missed_first_utc)} to ${localTime(item.last_fire.missed_last_utc)})`}
                </p>
              )}
              {(item.mode === "run_authorized_research" || item.mode === "run_authorized_recipe") && <p className="warning">Automatic execution is retired. This schedule and its grants are retained as history.</p>}
              <p>{item.mode === "run_authorized_research" ? "Run authorized research" : item.mode === "run_authorized_recipe" ? item.recipe_preset === "build_and_review" ? "Run authorized Build and review" : "Run authorized Single agent" : "Create draft"}</p>
              {item.authorization && <section aria-label="Historical schedule grant">
                <p>Historical grant: {item.authorization.remaining_occurrences} occurrences remaining · {item.authorization.reserved_occurrences} reserved of {item.authorization.max_occurrences}.</p>
                <p>At most {item.authorization.max_invocations_per_occurrence} invocations per occurrence · runtime {item.authorization.max_runtime_seconds} seconds · start window {item.authorization.start_window_seconds} seconds. Time spent waiting for permissions or your input counts toward runtime.</p>
                {(item.authorization.revoked_at || item.authorization.restore_invalidated_at) && <p className="warning">This grant is revoked or invalidated. Automatic execution has been retired.</p>}
                <details><summary>Grant scope and pins</summary><pre>{JSON.stringify(item.authorization, null, 2)}</pre></details>
              </section>}
              {!!item.occurrences?.length && <section aria-label="Schedule occurrence history">
                <h4>Occurrence history</h4>
                <ol>{item.occurrences.map((occurrence) => <li key={occurrence.id}>
                  <p>{localTime(occurrence.scheduled_for_utc, "Not armed")} · {occurrence.outcome.replaceAll("_", " ")} · {occurrence.invocations_spent} invocations spent · {occurrence.allowance_reserved ? "Occurrence allowance reserved" : "No occurrence allowance reserved"}</p>
                  <p>Runtime deadline: {localTime(occurrence.runtime_deadline_utc, "Not armed")}</p>
                  {occurrence.reason && <ErrorNotice error={occurrence.reason} />}
                  {occurrence.task_id && <button onClick={() => onOpenTask(occurrence.task_id!)}>Open occurrence task</button>}
                  {occurrence.attempt_id && <p>Recorded attempt: {occurrence.attempt_id}</p>}
                  {["waiting", "reserved", "running", "stop_requested", "recovery_required"].includes(occurrence.outcome) && <>
                    <p>{occurrence.stop_requested_at || requestedStops.includes(`${projectId}:${occurrence.id}`) || occurrence.outcome === "stop_requested" ? "Stop requested; waiting for verified preparation and process quiescence." : "Pausing future runs does not stop this current run."}</p>
                    {occurrence.outcome === "recovery_required" && <p>Recovery required. The process outcome is unknown; inspect the task and recovery controls.</p>}
                    <button disabled={pending || !!journal.fault || (!(occurrence.stop_intent_available && occurrence.stop_intent) && !(occurrence.stop_intent_available === undefined && occurrence.stop_binding?.process)) || !!occurrence.stop_requested_at || requestedStops.includes(`${projectId}:${occurrence.id}`) || occurrence.outcome === "stop_requested" || journal.entries.some((entry) => entry.resource === `${projectId}:schedule:${item.id}`)} onClick={() => {
                      if (occurrence.stop_intent_available && occurrence.stop_intent) {
                        const body: Omit<Extract<ScheduleExecutionCommand, { kind: "request_recipe_schedule_occurrence_stop" }>, "operation_id"> = { kind: "request_recipe_schedule_occurrence_stop", intent: occurrence.stop_intent };
                        void submit(body);
                        return;
                      }
                      if (occurrence.stop_intent_available !== undefined || !occurrence.stop_binding?.process) return;
                      const body: Omit<Extract<ScheduleExecutionCommand, { kind: "stop_recipe_schedule_occurrence" }>, "operation_id"> = { kind: "stop_recipe_schedule_occurrence", project_id: item.project_id, schedule_id: item.id, expected_version: item.version, binding: occurrence.stop_binding };
                      void submit(body);
                    }}>Stop current run</button>
                    {!occurrence.stop_intent_available && !occurrence.stop_binding?.process && <p>{occurrence.stop_intent_reason || "No exact current process target is available. Refresh, then inspect the task’s recovery controls."}</p>}
                    {item.authorization && item.authorization.id === occurrence.authorization_id && <p>{Math.max(0, item.authorization.max_invocations_per_occurrence - occurrence.invocations_spent)} native invocations were unused in the original allowance. Retired execution cannot spend them; Stop does not change the recorded history.</p>}
                  </>}
                </li>)}</ol>
              </section>}
              <div className="button-row">
                <button
                  disabled={item.archived || pending || (item.mode === "run_authorized_research" || item.mode === "run_authorized_recipe")}
                  onClick={() => chooseSchedule(item)}
                >
                  Edit
                </button>
                <button
                  disabled={item.archived || pending ||
                    (item.paused && (item.mode === "run_authorized_research" || item.mode === "run_authorized_recipe")) ||
                    (item.paused &&
                      (item.recipe_archived || (item.recipe_family !== "single_agent" &&
                        (!ready || item.recipe_config_revision_id !== currentConfig))))}
                  onClick={() =>
                    void submit({
                      kind: item.paused
                        ? "resume_recipe_schedule"
                        : "pause_recipe_schedule",
                      schedule_id: item.id,
                      expected_version: item.version,
                    })}
                >
                  {item.paused ? (item.mode === "run_authorized_research" || item.mode === "run_authorized_recipe") ? "Retired" : item.last_fire ? "Resume" : "Enable" : (item.mode === "run_authorized_research" || item.mode === "run_authorized_recipe") ? "Pause future runs" : "Pause"}
                </button>
                <button
                  disabled={item.archived || pending}
                  onClick={() =>
                    void submit({
                      kind: "archive_recipe_schedule",
                      schedule_id: item.id,
                      expected_version: item.version,
                    })}
                >
                  Archive
                </button>
              </div>
            </article>
          ))}
        </div>
        <h3>{schedule.id ? "Edit schedule" : "New schedule"}</h3>
        <label>
          Name{" "}
          <input
            value={schedule.name}
            onChange={(event) =>
              setSchedule({ ...schedule, name: event.target.value })}
          />
        </label>
        <label>
          Template version{" "}
          <select
            value={schedule.recipeRevisionId}
            onChange={(event) =>
              setSchedule({
                ...schedule,
                recipeRevisionId: event.target.value,
              })}
          >
            <option value="">Select a template version</option>
            {recipes.filter((item) =>
              !item.archived && (!item.preset || item.preset === "single_agent") && (item.family === "single_agent" || item.config_revision_id === currentConfig)
            ).map((item) => (
              <option key={item.revision_id} value={item.revision_id}>
                {item.name} · revision {item.revision}
              </option>
            ))}
          </select>
        </label>
        <label>
          Cadence{" "}
          <select
            value={schedule.cadence}
            onChange={(event) =>
              setSchedule({
                ...schedule,
                cadence: event.target.value as ScheduleDraft["cadence"],
              })}
          >
            <option value="daily">Daily</option>
            <option value="weekly">Weekly</option>
          </select>
        </label>
        <label>
          UTC anchor (YYYY-MM-DDTHH:MM:SSZ){" "}
          <input
            placeholder="2026-10-01T09:00:00Z"
            value={schedule.anchorUtc}
            onChange={(event) =>
              setSchedule({ ...schedule, anchorUtc: event.target.value })}
          />
        </label>
        {schedule.anchorUtc && (
          <p className="hint">
            Browser local: {localTime(schedule.anchorUtc)}
          </p>
        )}
        <div className="button-row">
          <button
            disabled={!schedule.recipeRevisionId || pending ||
              (!ready && !recipes.some((item) => item.revision_id === schedule.recipeRevisionId && item.family === "single_agent"))}
            onClick={() => void saveSchedule()}
          >
            Save schedule
          </button>
          <button
            disabled={pending}
            onClick={() => setSchedule(blankSchedule())}
          >
            New
          </button>
        </div>
        <p className="hint">
          New schedules start paused. Enable or Resume anchors the first fire
          strictly after that command.
        </p>

      </section>
    </section>
  );
}
