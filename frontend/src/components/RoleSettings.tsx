import { isWorkflowProvider, providerLabel } from "../types";
import { ErrorNotice, TechnicalDetails } from "./ErrorNotice";
import { useEffect, useRef, useState } from "react";
import {
  ApiError,
  assertMutationEpoch,
  captureMutationEpoch,
  command,
  getRolePreparations,
  getState,
  isInstanceSwitchRefusal,
  operation,
  reuseOperationIdentity,
  type StableOperationIdentity,
} from "../api";
import { StorageLockUnavailableError, withStorageLock } from "../storageCoordination";
import { ModelSelector } from "./ModelSelector";
import {
  type CapabilityEvidence,
  type CompatibilityExplanation,
  type ContinuationAction,
  type ProductionRoleRestriction,
  type ProfileAdmission,
  type Project,
  type ProjectExecution,
  type Provider,
  type Role,
  type RoleConfig,
  qualificationContractLabel,
  roleLabel,
  type RolePreparation,
  type RuntimeAdmissionState,
  ROLES,
  type Session,
  type SwitchIntent,
  type Task,
  type TripLaneState,
  type WorkflowFamily,
  type SingleAgentPreset,
} from "../types";
import {
  generationSettled,
  UncertainRequestNotice,
  type WorkflowCommandRunner,
  useWorkflowCommands,
} from "./WorkflowControls";

const compatibilityActions: Record<CompatibilityExplanation["action"], string> = {
  install_supported_provider_version: "Install the supported agent version shown below, or update LLMRelay, then verify the profile again.",
  update_llmrelay_release: "Update LLMRelay to a release that supports this agent version, then verify the profile again.",
  requalify_exact_profile: "Use Project setup or the task's Roles tab to run verification for these agent settings before starting work.",
  inspect_local_provider_configuration: "Review the agent setting named in Technical details and correct it before verifying again.",
  contact_operator: "Ask the person who manages this LLMRelay installation to review Technical details and update or repair it.",
};

export function CompatibilityDetails({
  compatibility,
  verification,
  proof,
}: {
  compatibility?: CompatibilityExplanation | null;
  verification?: "current_profile" | "saved_record";
  proof?: Record<string, unknown>;
}) {
  if (!compatibility) return null;
  const candidate = compatibility.status === "matched";
  const verified = candidate && verification !== undefined;
  return (
    <div className="compatibility-details">
      <p>
        <strong>{verified ? "Agent verification passed" : candidate ? "Agent version recognized" : "Agent verification needs attention"}</strong>
        {" · "}{verified
          ? verification === "current_profile"
            ? "These exact agent settings passed verification."
            : "This saved record passed verification. Current task settings are checked separately."
          : compatibility.status === "unknown_version"
          ? `This agent version (${compatibility.observed_version || "unknown"}) is not supported by this LLMRelay release.`
          : compatibility.status === "contract_changed"
          ? "The agent connection settings have changed since the last verification."
          : compatibility.status === "evidence_stale"
          ? compatibility.missing_evidence.includes(
              "exact_selected_profile_observation",
            )
            ? compatibility.message
            : "Verification for these agent settings is missing or out of date."
          : candidate
          ? "Version recognition alone does not mean this profile is ready to run. Check its verification status."
          : "LLMRelay's agent support information could not be validated."}
      </p>
      {verified && proof?.qualification_contract === "functional-v2" && (
        <p>
          Functional qualification passed. Configured protections are recorded
          separately; this evidence does not attest OS confinement.
        </p>
      )}
      {!verified && <p className="hint">Next step: {compatibilityActions[compatibility.action]}</p>}
      <details>
        <summary>Technical details</summary>
        <p>{compatibility.message}</p>
        <small>
          Pack {compatibility.pack_id || "unavailable"} revision {compatibility.pack_revision || "unavailable"}
          {compatibility.observed_version ? ` · observed ${compatibility.observed_version}` : ""}
          {" · "}contract {compatibility.contract_id || "unavailable"} revision {compatibility.contract_revision || "unavailable"}
          {" · "}predicate {compatibility.predicate_id || "unavailable"}
          {" · "}hash {compatibility.short_hash || "unavailable"}
        </small>
        {compatibility.missing_evidence.length > 0 && (
          <small>Missing evidence: {compatibility.missing_evidence.join(" · ")}</small>
        )}
      </details>
    </div>
  );
}

export interface SingleAgentSelection {
  preset?: SingleAgentPreset;
  reviewer_profile_revision_id?: string;
  execution_config_revision_id: string;
  profile_revision_id: string;
  check_ids: string[];
}

export const emptySingleAgentSelection = (
  execution?: ProjectExecution,
): SingleAgentSelection => ({
  ...(execution?.default_preset && execution.default_preset !== "single_agent" ? { preset: execution.default_preset } : {}),
  execution_config_revision_id: execution?.configurations[0]?.id ?? "",
  profile_revision_id: "",
  check_ids: [],
});



// Configuration checks arrive as untyped records; only an ID makes one
// selectable.
const configurationChecks = (
  execution: ProjectExecution | undefined,
  configId: string,
) =>
  (execution?.configurations.find((item) => item.id === configId)?.checks ?? [])
    .flatMap((check) => {
      const id = check.id;
      const text = check.original_text;
      const key = check.check_key;
      if (typeof id !== "string") return [];
      return [{
        id,
        label: typeof text === "string" && text.trim()
          ? text
          : typeof key === "string"
          ? key
          : "Check",
      }];
    });

export const latestAdmission = (
  execution: ProjectExecution | undefined,
  profileRevisionId: string,
  configId: string,
): ProfileAdmission | undefined =>
  execution?.admissions.filter((admission) =>
    admission.profile_revision_id === profileRevisionId &&
    admission.execution_config_revision_id === configId
  ).sort((left, right) => right.updated_at.localeCompare(left.updated_at))[0];

const admissionSummary = (admission: ProfileAdmission | undefined) =>
  !admission
    ? "Not admitted yet. Prepare its admission before a task can use this profile with this configuration."
    : admission.state === "activated"
    ? "Admitted for this project with this configuration."
    : admission.state === "pending"
    ? `Admission pending${
      admission.state_reason ? `: ${admission.state_reason}` : "."
    }`
    : `Admission no longer valid${
      admission.state_reason ? `: ${admission.state_reason}` : "."
    } Prepare it again.`;

export function SingleAgentSelectionFields(
  { execution, value, onChange, disabled = false }: {
    execution?: ProjectExecution;
    value: SingleAgentSelection;
    onChange: (value: SingleAgentSelection) => void;
    disabled?: boolean;
  },
) {
  const allProfiles = (execution?.profiles ?? []).flatMap((profile) =>
    profile.current_revision ? [{ profile, revision: profile.current_revision }] : []
  );
  const preset = value.preset ?? "single_agent";
  const profiles = allProfiles.filter(({ revision }) => (revision.purpose ?? "workspace_writer") === "workspace_writer");
  if (!execution?.configurations.length) {
    return (
      <p className="hint">
        This project has no Single agent setup yet. Add an execution
        configuration and an agent profile in Project settings first.
      </p>
    );
  }
  const checks = configurationChecks(execution, value.execution_config_revision_id);
  const missingConfiguration = !!value.execution_config_revision_id &&
    !execution.configurations.some((item) => item.id === value.execution_config_revision_id);
  const missingProfile = !!value.profile_revision_id &&
    !profiles.some((item) => item.revision.id === value.profile_revision_id);
  const missingChecks = value.check_ids.filter((id) => !checks.some((check) => check.id === id));
  const chosen = !!value.execution_config_revision_id &&
    !!value.profile_revision_id;
  return (
    <fieldset className="single-agent-selection" disabled={disabled}>
      <legend>Single agent setup</legend>
      <label>Task type
        <select value={preset} onChange={(event) => {
          const preset = event.target.value as SingleAgentPreset;
          onChange({ execution_config_revision_id: value.execution_config_revision_id, profile_revision_id: "", check_ids: [], ...(preset !== "single_agent" ? { preset } : {}) });
        }}>
          <option value="single_agent">Build with one agent</option>
          {preset !== "single_agent" && <option value={preset} disabled>Retired · {preset.replaceAll("_", " ")}</option>}
        </select>
      </label>
      <p className="hint">{preset === "single_agent" ? "One writer completes the task in its retained conversation." : "This saved preset has been retired. Choose a writer for a new task; historical runs cannot resume."}</p>
      <label>
        Execution configuration
        <select
          value={value.execution_config_revision_id}
          onChange={(event) =>
            onChange({
              ...value,
              execution_config_revision_id: event.target.value,
              check_ids: [],
            })}
        >
          <option value="">Choose a configuration</option>
          {missingConfiguration && <option value={value.execution_config_revision_id} disabled>Saved configuration is no longer available</option>}
          {execution.configurations.map((configuration) => (
            <option key={configuration.id} value={configuration.id}>
              Revision {configuration.revision} · approved{" "}
              {new Date(configuration.approved_at).toLocaleString()}
            </option>
          ))}
        </select>
      </label>
      {profiles.length === 0 && <p className="warning">Add a workspace writer profile in Project settings. Its exact provider version must be qualified and admitted before it can run.</p>}
      <label>
        Agent profile
        <select
          value={value.profile_revision_id}
          onChange={(event) =>
            onChange({ ...value, profile_revision_id: event.target.value })}
        >
          <option value="">Choose a profile</option>
          {missingProfile && <option value={value.profile_revision_id} disabled>Saved profile revision is no longer available</option>}
          {profiles.map(({ profile, revision }) => (
            <option key={revision.id} value={revision.id}>
              {profile.display_name} · {providerLabel(revision.provider)} ·{" "}
              {revision.model} · {revision.effort}
            </option>
          ))}
        </select>
      </label>
      {missingChecks.length > 0 && (
        <p className="warning" role="status">
          Some saved checks are no longer available. Review the current checks before saving.
          <button type="button" onClick={() => onChange({ ...value, check_ids: value.check_ids.filter((id) => !missingChecks.includes(id)) })}>
            Remove unavailable checks
          </button>
        </p>
      )}
      {preset !== "repository_research" && checks.length > 0 && (
        <fieldset>
          <legend>Checks the result must pass</legend>
          {checks.map((check) => (
            <label className="toggle" key={check.id}>
              <input
                type="checkbox"
                checked={value.check_ids.includes(check.id)}
                onChange={(event) =>
                  onChange({
                    ...value,
                    check_ids: event.target.checked
                      ? [...value.check_ids, check.id]
                      : value.check_ids.filter((id) => id !== check.id),
                  })}
              />
              {check.label}
            </label>
          ))}
        </fieldset>
      )}
      {chosen && (
        <p className="hint">
          {admissionSummary(
            latestAdmission(
              execution,
              value.profile_revision_id,
              value.execution_config_revision_id,
            ),
          )}
        </p>
      )}
    </fieldset>
  );
}

/**
 * Prepare, probe and activate one profile revision's admission with one
 * configuration. Probing queues a paid model run, so it needs a second,
 * explicit confirmation; nothing here runs on its own.
 */
export function AdmissionControls(
  { projectId, execution, profileRevisionId, configId, tasks, commands }: {
    projectId: string;
    execution?: ProjectExecution;
    profileRevisionId: string;
    configId: string;
    tasks: Task[];
    commands: WorkflowCommandRunner;
  },
) {
  const [confirmProbe, setConfirmProbe] = useState(false);
  const admission = latestAdmission(execution, profileRevisionId, configId);
  const probeTask = admission?.probe_task_id
    ? tasks.find((task) => task.id === admission.probe_task_id)
    : undefined;
  const probeRun = probeTask?.workflow?.run ?? null;
  const probeOpen = !!probeTask && !probeTask.archived &&
    !["done", "cancelled"].includes(probeTask.lifecycle);
  const evidenceRecorded = probeRun?.stage === "probe_evidence_recorded";
  const key = `${profileRevisionId}:${configId}`;
  const prepare = () =>
    void commands.submit(`prepare:${key}`, (operation_id) => ({
      kind: "prepare_profile_admission",
      operation_id,
      project_id: projectId,
      profile_revision_id: profileRevisionId,
      execution_config_revision_id: configId,
    }));
  const probe = async (admissionId: string) => {
    await commands.submit(`probe:${admissionId}`, (operation_id) => ({
      kind: "probe_profile_admission",
      operation_id,
      project_id: projectId,
      admission_id: admissionId,
    }));
    setConfirmProbe(false);
  };
  const activate = (admissionId: string) =>
    void commands.submit(`activate:${admissionId}`, (operation_id) => ({
      kind: "activate_profile_admission",
      operation_id,
      project_id: projectId,
      admission_id: admissionId,
    }));
  const keys = [`prepare:${key}`, ...(admission
    ? [`probe:${admission.id}`, `activate:${admission.id}`]
    : [])];
  const uncertain = keys.some((item) => commands.uncertain.has(item));
  const changedSince = keys.some((item) => commands.reviewed.has(item));
  return (
    <div className="admission-controls">
      <p>{admissionSummary(admission)}</p>
      {(!admission || admission.state === "invalidated") && (
        <>
          <button disabled={commands.busy} onClick={prepare}>
            Prepare admission
          </button>
          <small>
            Preparing records exactly what would be admitted. It starts
            nothing and makes no model call.
          </small>
        </>
      )}
      {admission?.state === "pending" && !probeOpen && !evidenceRecorded && (
        !admission.probe_available
          ? (
            <>
              <button disabled>Probe this profile…</button>
              <small>
                A probe cannot start now:{" "}
                {admission.probe_unavailable_reason ??
                  "LLMRelay did not report why."}
              </small>
            </>
          )
          : confirmProbe
          ? (
            <div className="warning">
              <p>
                A probe queues one disposable task that runs this agent once in
                its own worktree, which is a paid model call. Its result is
                evidence for this admission only.
              </p>
              <div className="button-row">
                <button
                  disabled={commands.busy}
                  onClick={() => void probe(admission.id)}
                >
                  Queue the probe run
                </button>
                <button onClick={() => setConfirmProbe(false)}>
                  Don't probe
                </button>
              </div>
            </div>
          )
          : (
            <button
              disabled={commands.busy}
              onClick={() => setConfirmProbe(true)}
            >
              Probe this profile…
            </button>
          )
      )}
      {probeOpen && probeTask && (
        <p className="hint">
          Probe task “{probeTask.title}”:{" "}
          {probeRun?.stage_reason ?? "waiting to start."}
        </p>
      )}
      {admission?.state === "pending" && evidenceRecorded && (
        <button
          className="primary"
          disabled={commands.busy}
          onClick={() => activate(admission.id)}
        >
          Activate admission
        </button>
      )}
      {admission?.state === "activated" && admission.activated_at && (
        <small>
          Activated {new Date(admission.activated_at).toLocaleString()}.
        </small>
      )}
      {uncertain && <UncertainRequestNotice changed={changedSince} />}
    </div>
  );
}

/**
 * The workflow choice of a task that has not started. A Ready task returns
 * to the drafts when its choice changes, so Queue task rechecks it.
 */
function WorkflowChoice(
  { task, execution, commands }: {
    task: Task;
    execution?: ProjectExecution;
    commands: WorkflowCommandRunner;
  },
) {
  const current = task.workflow;
  const [family, setFamily] = useState<WorkflowFamily>(
    current?.family ?? "trip",
  );
  const [selection, setSelection] = useState<SingleAgentSelection>(() =>
    current?.family === "single_agent"
      ? {
        preset: current.preset,
        reviewer_profile_revision_id: current.reviewer_profile_revision_id ?? undefined,
        execution_config_revision_id: current.execution_config_revision_id ??
          "",
        profile_revision_id: current.profile_revision_id ?? "",
        check_ids: current.check_ids,
      }
      : emptySingleAgentSelection(execution)
  );
  const unchanged = family === (current?.family ?? "trip") &&
    (family === "trip" ||
      ((selection.preset ?? "single_agent") === (current?.preset ?? "single_agent") &&
        (selection.reviewer_profile_revision_id ?? "") === (current?.reviewer_profile_revision_id ?? "") && selection.execution_config_revision_id ===
          current?.execution_config_revision_id &&
        selection.profile_revision_id === current?.profile_revision_id &&
        [...selection.check_ids].sort().join() ===
          [...(current?.check_ids ?? [])].sort().join()));
  const incomplete = family === "single_agent" &&
    (!selection.execution_config_revision_id || !selection.profile_revision_id || (selection.preset === "build_and_review" && !selection.reviewer_profile_revision_id));
  const key = `selection:${task.id}`;
  const save = () =>
    void commands.submit(key, (operation_id) => ({
      kind: "set_task_workflow",
      operation_id,
      task_id: task.id,
      expected_version: task.version,
      selection: {
        workspace_mode: family === "single_agent" && selection.preset && selection.preset !== "single_agent" ? "isolated_worktree" : current?.workspace_mode ?? "isolated_worktree",
        ...(family === "trip" ? { family } : { family, ...selection }),
      },
    }));
  return (
    <section className="panel workflow-choice">
      <h3>Workflow</h3>
      <div className="button-row" role="radiogroup" aria-label="Workflow">
        {(["trip", "single_agent"] as const).map((option) => (
          <label className="toggle" key={option}>
            <input
              type="radio"
              name={`workflow-${task.id}`}
              checked={family === option}
              disabled={commands.busy}
              onChange={() => setFamily(option)}
            />
            {option === "trip"
              ? "TRIP · separate planning, editing and review"
              : "Single agent · choose a preset"}
          </label>
        ))}
      </div>
      {family === "single_agent" && (
        <SingleAgentSelectionFields
          execution={execution}
          value={selection}
          onChange={setSelection}
          disabled={commands.busy}
        />
      )}
      {current?.admission_state === "invalidated" && current.admission_reason && (
        <p className="hint">
          The earlier admission of this task no longer applies:{" "}
          {current.admission_reason}
        </p>
      )}
      {task.lifecycle === "ready" && !unchanged && (
        <p className="hint">
          Saving moves this Ready task back to the drafts. Choose Queue task
          again afterwards.
        </p>
      )}
      <button
        disabled={commands.busy || unchanged || incomplete}
        onClick={save}
      >
        Save workflow choice
      </button>
      {commands.uncertain.has(key) && (
        <UncertainRequestNotice changed={commands.reviewed.has(key)} />
      )}
    </section>
  );
}

/** A Single agent task's own actor, profile and admission; no TRIP roles. */
function SingleAgentSettings(
  { task, sessions, execution, tasks, commands }: {
    task: Task;
    sessions: Session[];
    execution?: ProjectExecution;
    tasks: Task[];
    commands: WorkflowCommandRunner;
  },
) {
  const workflow = task.workflow;
  const terminal = task.archived ||
    ["done", "cancelled"].includes(task.lifecycle);
  const profileRevisionId = workflow?.run?.profile_revision_id ??
    workflow?.profile_revision_id ?? "";
  const configId = workflow?.run?.execution_config_revision_id ??
    workflow?.execution_config_revision_id ?? "";
  const profile = execution?.profiles.find((item) =>
    item.current_revision?.id === profileRevisionId
  );
  const configuration = execution?.configurations.find((item) =>
    item.id === configId
  );
  const writer = sessions.find((session) =>
    session.task_id === task.id && session.role === "single_agent" &&
    session.attempt_id === task.active_attempt?.id
  );
  const reviewer = sessions.find((session) =>
    session.task_id === task.id && session.role === "single_agent_reviewer" &&
    session.attempt_id === task.active_attempt?.id
  );
  return (
    <section className="panel role-settings single-agent-settings">
      <header>
        <h3>Single agent</h3>
        <span>{task.workflow?.preset === "repository_research" ? "Read-only repository research" : task.workflow?.preset === "build_and_review" ? "Writer with independent fresh review" : "One agent writes the whole task"}</span>
      </header>
      <dl className="progress-facts">
        <dt>Agent profile</dt>
        <dd>
          {profile?.current_revision
            ? `${profile.display_name} · ${
              providerLabel(profile.current_revision.provider)
            } · ${profile.current_revision.model} · ${profile.current_revision.effort}`
            : profileRevisionId
            ? "An earlier revision of a profile; its current settings may differ."
            : "Not chosen yet"}
        </dd>
        <dt>Execution configuration</dt>
        <dd>
          {configuration
            ? `Revision ${configuration.revision}`
            : configId
            ? "An earlier revision"
            : "Not chosen yet"}
        </dd>
        <dt>Required checks</dt>
        <dd>
          {(workflow?.run?.selected_check_ids ?? workflow?.check_ids ?? [])
            .length || "None"}
        </dd>
        <dt>Agent session</dt>
        <dd>
          {writer
            ? writer.status === "running" ? "Running now" : "Not running"
            : "Not started yet"}
        </dd>
        {task.workflow?.preset === "build_and_review" && <>
          <dt>Independent reviewer</dt>
          <dd>{reviewer ? reviewer.status === "running" ? "Reviewing the frozen candidate" : "Stopped" : "Waiting for the result and selected checks"}</dd>
        </>}
      </dl>
      {workflow && !workflow.run && (
        <p className="hint">
          {workflow.admission_state === "admitted"
            ? "This task's selection is admitted and queued."
            : workflow.admission_state === "invalidated"
            ? `This task's admission no longer applies${
              workflow.admission_reason ? `: ${workflow.admission_reason}` : "."
            }`
            : "This task is a draft. Queue task checks its selection and admission."}
        </p>
      )}
      {!terminal && profileRevisionId && configId && (
        <AdmissionControls
          projectId={task.project_id}
          execution={execution}
          profileRevisionId={profileRevisionId}
          configId={configId}
          tasks={tasks}
          commands={commands}
        />
      )}
      <TechnicalDetails>
        <p>
          profile revision {profileRevisionId || "none"} · configuration{" "}
          {configId || "none"} · selection revision{" "}
          {workflow?.selection_revision ?? "none"} · admission{" "}
          {workflow?.admission_state ?? "none"}
          {writer ? ` · session ${writer.id} · ${writer.status}` : ""}
        </p>
      </TechnicalDetails>
    </section>
  );
}

const roleRequestsUnreadable =
  "Saved requests for this task could not be read safely, so nothing was sent. They are kept unchanged. Restore browser storage, then refresh before trying again.";
const roleRequestUnsaved =
  "This request could not be saved for recovery, so nothing was sent. Restore browser storage and try again.";
const roleRequestsUncoordinated =
  "This browser could not coordinate browser storage with your other open LLMRelay windows, so nothing was sent. Keep this page open and try again.";

const savedRoleRequest = (
  value: unknown,
): StableOperationIdentity | undefined => {
  if (typeof value !== "object" || value === null) return undefined;
  const body: unknown = Reflect.get(value, "body");
  const id: unknown = Reflect.get(value, "id");
  if (typeof body !== "string" || typeof id !== "string" || !id.trim()) {
    return undefined;
  }
  try {
    const request: unknown = JSON.parse(body);
    if (
      typeof request !== "object" || request === null || Array.isArray(request)
    ) {
      return undefined;
    }
    const kind: unknown = Reflect.get(request, "kind");
    return typeof kind === "string" && kind.trim() ? { body, id } : undefined;
  } catch {
    return undefined;
  }
};

// Entries are [key, { body, id }], where body is the original request without
// its operation ID. Absent storage is empty; anything malformed throws, so no
// request is sent and the stored value is left for recovery.
const readRoleRequests = (storageKey: string) => {
  const requests = new Map<string, StableOperationIdentity>();
  const raw = localStorage.getItem(storageKey);
  if (raw === null) return requests;
  const entries: unknown = JSON.parse(raw);
  if (!Array.isArray(entries)) throw new Error("Saved role requests are invalid.");
  for (const entry of entries) {
    const key: unknown = Array.isArray(entry) ? entry[0] : undefined;
    const identity = Array.isArray(entry) && entry.length === 2
      ? savedRoleRequest(entry[1])
      : undefined;
    if (typeof key !== "string" || !key || !identity || requests.has(key)) {
      throw new Error("A saved role request is invalid.");
    }
    requests.set(key, identity);
  }
  return requests;
};

const publishRoleRequest = (
  storageKey: string,
  key: string,
  request: Record<string, unknown>,
) => {
  let requests: Map<string, StableOperationIdentity>;
  try {
    requests = readRoleRequests(storageKey);
  } catch {
    throw new Error(roleRequestsUnreadable);
  }
  const previous = requests.get(key);
  const stable = reuseOperationIdentity(previous, request);
  const identity = { body: JSON.stringify(stable.request), id: stable.id };
  requests.set(key, identity);
  try {
    localStorage.setItem(storageKey, JSON.stringify([...requests]));
  } catch {
    throw new Error(roleRequestUnsaved);
  }
  return { identity, request: stable.request, replayingUnresolved: previous?.id === identity.id };
};

// Another window may have replaced this key's entry since it was published,
// so only the exact entry this request sent is removed.
const forgetRoleRequest = (
  storageKey: string,
  key: string,
  identity: StableOperationIdentity,
) => {
  const requests = readRoleRequests(storageKey);
  const current = requests.get(key);
  if (current?.id !== identity.id || current.body !== identity.body) return;
  requests.delete(key);
  localStorage.setItem(storageKey, JSON.stringify([...requests]));
};

export function RoleSettings(
  {
    task,
    sessions,
    switches = [],
    lanes = [],
    project,
    productionRestrictions = [],
    capabilities = [],
    runtimeAdmissions = [],
    actions = [],
    execution,
    tasks = [],
    onChanged,
    onOpenManagerControls,
  }: {
    task: Task;
    project?: Project;
    sessions: Session[];
    switches?: SwitchIntent[];
    lanes?: TripLaneState[];
    productionRestrictions?: ProductionRoleRestriction[];
    capabilities?: CapabilityEvidence[];
    runtimeAdmissions?: RuntimeAdmissionState[];
    actions?: ContinuationAction[];
    /** This task's project Single agent setup; absent from older services. */
    execution?: ProjectExecution;
    /** Every task, so an admission's probe task can be found. */
    tasks?: Task[];
    onChanged: () => void;
    onOpenManagerControls?: () => void;
  },
) {
  const terminal = task.archived ||
    ["done", "cancelled"].includes(task.lifecycle);
  const singleAgent = task.workflow?.family === "single_agent";
  const workflowCommands = useWorkflowCommands(
    `llmrelay.workflow.commands.${task.id}`,
    onChanged,
  );
  const workflowEditable = !terminal && !task.active_attempt &&
    ["backlog", "ready"].includes(task.lifecycle) && execution !== undefined;
  const [editing, setEditing] = useState<Role>();
  const [config, setConfig] = useState<RoleConfig>();
  const [error, setError] = useState("");
  const operationStorageKey = `llmrelay.role.operations.${task.id}`;
  // Other panels and windows of this task share its saved requests, so each
  // change re-reads them under the storage lock. Unmounting cancels nothing:
  // a click made before then still saves and sends its request.
  const runSavedRequest = async (
    key: string,
    request: Record<string, unknown>,
    send: (body: Record<string, unknown>, mutationEpoch: number) => Promise<unknown>,
  ) => {
    const mutationEpoch = captureMutationEpoch();
    const published = await withStorageLock(
      operationStorageKey,
      () => {
        assertMutationEpoch(mutationEpoch);
        return publishRoleRequest(operationStorageKey, key, request);
      },
    ).catch((cause: unknown) => {
      throw cause instanceof StorageLockUnavailableError
        ? new Error(roleRequestsUncoordinated)
        : cause;
    });
    if (!published) throw new Error(roleRequestsUncoordinated);
    const { identity } = published;
    const settle = () =>
      withStorageLock(
        operationStorageKey,
        () => forgetRoleRequest(operationStorageKey, key, identity),
      ).catch(() => {
        // A kept entry only makes an identical retry reuse its operation ID.
      });
    try {
      const result = await send({
        ...published.request,
        operation_id: identity.id,
      }, mutationEpoch);
      await settle();
      return result;
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.ambiguous) &&
        !(published.replayingUnresolved && isInstanceSwitchRefusal(cause))) await settle();
      throw cause;
    }
  };
  const runBrowserOperation = (
    key: string,
    request: Record<string, unknown> & { kind: string },
  ) => runSavedRequest(key, request, (body, mutationEpoch) => operation(body as never, mutationEpoch));
  const runCommand = (key: string, request: Record<string, unknown>) =>
    runSavedRequest(key, request, (body, mutationEpoch) => command(body as never, false, mutationEpoch));
  const projectRoles =
    project?.settings.roles && typeof project.settings.roles === "object"
      ? project.settings.roles as Partial<Record<Role, RoleConfig>>
      : {};
  const canUseDefaults = !terminal && !task.active_attempt &&
    ["backlog", "ready"].includes(task.lifecycle);
  const defaultsComplete = ROLES.every((role) => {
    const value = projectRoles[role];
    return value && isWorkflowProvider(value.provider) &&
      typeof value.model === "string" && value.model.trim() &&
      typeof value.effort === "string" && value.effort.trim();
  });
  const defaultsPending = useRef(false);
  const [defaultsState, setDefaultsState] = useState<{
    version: number;
    state: "saving" | "saved" | "unknown";
  }>();
  const [defaultsNotice, setDefaultsNotice] = useState("");
  const defaultsBlocked = defaultsState?.state === "saving" ||
    defaultsState?.version === task.version;
  const settings = (role: Role) =>
    [...task.role_settings].filter((value) => value.role === role).sort((
      left,
      right,
    ) => right.revision - left.revision);
  const knownExactModels = (provider: Provider | "") =>
    provider
      ? [
        ...task.role_settings.map((setting) =>
          setting.config.provider === provider ? setting.config.model : ""
        ),
        ...Object.values(projectRoles).map((setting) =>
          setting?.provider === provider ? setting.model : ""
        ),
      ]
      : [];
  const [preparationTask, setPreparationTask] = useState<string>();
  const preparationExpanded = !terminal && !singleAgent && preparationTask === task.id;
  const preparationRevisionKey = preparationExpanded ? ROLES.map((role) => settings(role)[0]).map(
    (requested) =>
      requested
        ? `${requested.role}:${requested.revision}:${requested.config.provider}:${requested.config.model}:${requested.config.effort}`
        : "none",
  ).join("|") : "";
  const [preparations, setPreparations] = useState<RolePreparation[]>([]);
  const preparationEvidenceKey = preparationExpanded ? JSON.stringify({
    configuration: project?.settings.trip_config_revision_id,
    capabilities: capabilities.map((item) => [
      item.provider,
      item.role,
      item.mode,
      item.config_hash,
      item.hook_hash,
      item.status,
      item.checked_at,
      item.compatibility,
      item.proof?.qualification_contract,
    ]),
    admissions: runtimeAdmissions.filter((item) =>
      !item.task_id || item.task_id === task.id
    )
      .map((
        item,
      ) => [
        item.id,
        item.state,
        item.updated_at,
        item.probes.map((probe) => [
          probe.role,
          { qualification_contract: probe.qualification_contract },
          probe.state,
          probe.session_id,
          probe.session_status,
          probe.readiness,
          probe.failure_reason,
          probe.published_at,
        ]),
      ]),
  }) : "";
  const [preparationError, setPreparationError] = useState("");
  const [preparationLoading, setPreparationLoading] = useState(false);
  const [preparationRefresh, setPreparationRefresh] = useState(0);
  useEffect(() => {
    setPreparations([]);
    setPreparationError("");
    if (!preparationExpanded) {
      setPreparationLoading(false);
      return;
    }
    const controller = new AbortController();
    setPreparationLoading(true);
    void getRolePreparations(task.id, controller.signal).then((values) => {
      if (!controller.signal.aborted) {
        setPreparations(values);
        setPreparationLoading(false);
      }
    }).catch((cause) => {
      if (!controller.signal.aborted) {
        setPreparationError(cause instanceof Error ? cause.message : String(cause));
        setPreparationLoading(false);
      }
    });
    return () => controller.abort();
  }, [task.id, task.version, preparationRevisionKey, preparationEvidenceKey, preparationRefresh, preparationExpanded]);
  const refresh = () => {
    setPreparationRefresh((value) => value + 1);
    onChanged();
  };
  // Decides an unknown save from one authoritative read: the requested role
  // choices either match the project defaults (saved) or the task is still
  // at the version the save was sent for (not applied, safe to send again).
  const checkDefaultsOutcome = async () => {
    const pending = defaultsState;
    if (pending?.state !== "unknown") return;
    try {
      const latest = (await getState()).tasks.find((item) =>
        item.id === task.id
      );
      const latestRequested = (role: Role) =>
        latest?.role_settings.filter((setting) => setting.role === role)
          .sort((left, right) => right.revision - left.revision)[0]?.config;
      const saved = !!latest && ROLES.every((role) => {
        const requested = latestRequested(role);
        const wanted = projectRoles[role];
        return !!requested && !!wanted &&
          requested.provider === wanted.provider &&
          requested.model === wanted.model &&
          requested.effort === wanted.effort;
      });
      setDefaultsState(
        saved && latest ? { version: latest.version, state: "saved" } : undefined,
      );
      setError("");
      setDefaultsNotice(
        saved
          ? ""
          : !latest
          ? "This task is no longer shown, so the save outcome cannot be checked here. Refresh the dashboard."
          : latest.version === pending.version
          ? "The project role choices were not applied. You can choose Use project defaults again."
          : "This task changed since the save was sent, but its role choices do not match the project defaults. Review the role settings before trying again.",
      );
      refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const save = async (role: Role) => {
    if (!config) return;
    try {
      await runCommand(`settings:${role}`, {
        kind: "set_role_settings",
        task_id: task.id,
        role,
        expected_version: task.version,
        config,
      });
      setEditing(undefined);
      setError("");
      refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const useProjectDefaults = async () => {
    if (
      !canUseDefaults || !defaultsComplete || defaultsPending.current ||
      defaultsBlocked
    ) return;
    defaultsPending.current = true;
    setDefaultsState({ version: task.version, state: "saving" });
    setDefaultsNotice("");
    setError("");
    try {
      await runCommand(`project-defaults:${task.version}`, {
        kind: "update_task",
        task_id: task.id,
        expected_version: task.version,
        title: task.title,
        description: task.description,
        acceptance_criteria: task.acceptance_criteria,
        priority: task.priority,
        manual_order: task.manual_order,
        role_overrides: Object.fromEntries(
          ROLES.map((role) => [role, projectRoles[role]]),
        ),
      });
      setEditing(undefined);
      setDefaultsState({ version: task.version, state: "saved" });
      refresh();
    } catch (cause) {
      const ambiguous = cause instanceof ApiError && cause.ambiguous;
      setDefaultsState(
        ambiguous ? { version: task.version, state: "unknown" } : undefined,
      );
      setError(cause instanceof Error ? cause.message : String(cause));
      refresh();
    } finally {
      defaultsPending.current = false;
    }
  };
  const activate = async (role: Role, revision: number) => {
    try {
      await runCommand(`activate:${role}:${revision}`, {
        kind: "activate_task_profile",
        task_id: task.id,
        role,
        settings_revision: revision,
        expected_version: task.version,
      });
      setError("");
      refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const resume = async (session: Session, action: ContinuationAction) => {
    try {
      if (action.operation === "runtime_probe_resume") {
        const admissionId =
          typeof action.binding.runtime_admission_id === "string"
            ? action.binding.runtime_admission_id
            : undefined;
        const role = typeof action.binding.role === "string"
          ? action.binding.role as Role
          : undefined;
        if (!admissionId || !role) {
          throw new Error(
            "The projected runtime-resume binding is incomplete.",
          );
        }
        await runBrowserOperation(`runtime-resume:${admissionId}:${role}`, {
          kind: "runtime_probe_resume",
          admission_id: admissionId,
          role,
        });
      } else {
        await runBrowserOperation(`role-resume:${session.id}`, {
          kind: "role_resume",
          session_id: session.id,
          prompt: "",
        });
      }
      refresh();
    } catch (cause) {
      setError(
        cause instanceof ApiError && cause.ambiguous
          ? `${cause.message} Refresh and reconcile before retrying.`
          : cause instanceof Error
          ? cause.message
          : String(cause),
      );
      refresh();
    }
  };
  const prepareRuntime = async (role: Role, revision: number) => {
    if (!project) return;
    const preparation = preparationExpanded ? preparations.find((item) =>
      item.task_id === task.id && item.role === role &&
      item.requested_revision === revision
    ) : undefined;
    const projectScoped = preparation?.task_profile_source ===
      "project_default";
    try {
      await runCommand(`runtime-prepare:${role}:${revision}`, {
        kind: "trip",
        action: "prepare_runtime_admission",
        project_id: project.id,
        ...(projectScoped ? {} : { task_id: task.id }),
        role,
        ...(projectScoped ? {} : { settings_revision: revision }),
        expected_version: projectScoped ? project.version : task.version,
      });
      setError("");
      refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const authorizeRuntime = async (id: string, scopeHash: string) => {
    try {
      await runCommand(`runtime-authorize:${id}`, {
        kind: "trip",
        action: "authorize_runtime_admission",
        admission_id: id,
        scope_hash: scopeHash,
      });
      setError("");
      refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const runRuntime = async (
    id: string,
    role: Role,
    action: "launch" | "resume" | "publish",
  ) => {
    try {
      if (action === "publish") {
        await runCommand(`runtime-publish:${id}:${role}`, {
          kind: "trip",
          action: "publish_runtime_proof",
          admission_id: id,
          role,
        });
      } else {
        await runBrowserOperation(
          `runtime:${id}:${role}:${action}`,
          action === "resume"
            ? {
              kind: "runtime_probe_resume",
              admission_id: id,
              role,
            }
            : {
              kind: "runtime_probe_launch",
              admission_id: id,
              role,
            },
        );
      }
      setError("");
      refresh();
    } catch (cause) {
      setError(
        cause instanceof ApiError && cause.ambiguous
          ? `${cause.message} Refresh and reconcile before retrying.`
          : cause instanceof Error
          ? cause.message
          : String(cause),
      );
      refresh();
    }
  };

  const workflowChoice = workflowEditable && (
    <WorkflowChoice
      key={`${task.id}:${task.version}`}
      task={task}
      execution={execution}
      commands={workflowCommands}
    />
  );
  if (singleAgent) {
    return (
      <>
        {workflowChoice}
        <SingleAgentSettings
          task={task}
          sessions={sessions}
          execution={execution}
          tasks={tasks}
          commands={workflowCommands}
        />
        {workflowCommands.error && <ErrorNotice error={workflowCommands.error} />}
      </>
    );
  }

  return (
    <>
    {workflowChoice}
    {workflowCommands.error && <ErrorNotice error={workflowCommands.error} />}
    <section className="panel role-settings">
      <header>
        <h3>Agent roles</h3>
        <span>The manager plus five delegated roles</span>
      </header>
      <p className="hint">
        All six roles can use Codex, Claude, or a mix. Each exact model and
        effort must pass functional qualification before activation. Roles use
        separate sessions, and Final Verifier always starts fresh.
        Functional qualification does not attest OS confinement. Sandbox and
        read-only restrictions remain configured; human approval controls still
        apply.
        Main checkout access is verified separately in Overview for the selected
        checkout.
      </p>
      {canUseDefaults && (
        <div className="project-role-defaults">
          <p className="hint">
            Use project defaults copies the six project role choices into this
            task, replacing its current choices. Verification is checked
            separately; this does not start agents or make the task Ready.
          </p>
          {!defaultsComplete && (
            <p className="hint">Complete the six role choices in Project setup first.</p>
          )}
          <button
            disabled={!defaultsComplete || defaultsBlocked}
            onClick={() => void useProjectDefaults()}
          >
            {defaultsState?.state === "saving" ? "Applying project defaults…" : "Use project defaults"}
          </button>
          {defaultsState && (
            <p role="status">
              {defaultsState.state === "unknown"
                ? "The save outcome is unknown. Check it before trying again."
                : defaultsState.state === "saved"
                ? "Project role choices saved. Refresh role settings to see their current verification status."
                : "Saving the project role choices…"}
              {" "}<button
                disabled={defaultsState.state === "saving"}
                onClick={defaultsState.state === "unknown" ? () => void checkDefaultsOutcome() : refresh}
              >
                {defaultsState.state === "unknown"
                  ? "Check whether it was saved"
                  : "Refresh role settings"}
              </button>
            </p>
          )}
          {defaultsNotice && <p role="status">{defaultsNotice}</p>}
        </div>
      )}
      {!terminal && (
        <button
          type="button"
          aria-expanded={preparationExpanded}
          onClick={() => {
            setPreparationLoading(!preparationExpanded);
            setPreparationTask(preparationExpanded ? undefined : task.id);
          }}
        >
          {preparationExpanded ? "Hide role preparation details" : "Show role preparation details"}
        </button>
      )}
      <div className="role-list">
        {ROLES.map((role) => {
          const revisions = settings(role);
          const requested = revisions[0];
          const effective = revisions.find((value) =>
            value.effective_generation_id
          );
          const session = sessions.find((value) =>
            value.role_generation_id === effective?.effective_generation_id
          );
          const exactResume = session && !session.provider_failure_holds?.length &&
            (!session.failure_stop_pause || session.failure_stop_pause.state === "finished") && actions.find((action) =>
            action.kind === "exact_resume" && action.enabled &&
            action.binding.session_id === session.id
          );
          const running = session?.status === "running" ? session : undefined;
          const switchable = generationSettled(session) ? session : undefined;
          // Between the session's exit and its generation's settled stop,
          // a probe or replacement would race the old generation.
          const stopping = session?.status === "exited" &&
            !generationSettled(session);
          const value = editing === role
            ? config
            : requested?.config || task.role_overrides?.[role] ||
              projectRoles[role];
          const preparation = preparationExpanded && value && requested
            ? preparations.find((item) =>
              item.task_id === task.id && item.role === role &&
              item.requested_revision === requested.revision &&
              item.config.provider === value.provider &&
              item.config.model === value.model &&
              item.config.effort === value.effort
            )
            : undefined;
          const currentProof = preparation?.status === "supported" &&
              preparation.qualification_contract === "functional-v2" &&
              preparation.capability_key
            ? capabilities.find((capability) =>
              capability.provider === value?.provider &&
              capability.role === role &&
              capability.mode === "interactive_pty" &&
              capability.status === "supported" &&
              capability.proof?.qualification_contract ===
                preparation.qualification_contract &&
              capability.config_hash === preparation.capability_key
            )
            : undefined;
          const compatibility = preparation?.compatibility;
          const contractUnavailable = compatibility &&
            compatibility.status !== "matched" &&
            compatibility.status !== "evidence_stale";
          const activated = projectRoles[role];
          const matchesActivated = !!value && !!activated &&
            value.provider === activated.provider &&
            value.model === activated.model &&
            value.effort === activated.effort;
          const taskActivated = preparation?.task_profile_activated === true &&
            preparation.task_profile_source === "task_override";
          const replacementEligible = (matchesActivated || taskActivated) &&
            !!currentProof;
          const pendingReplacement = requested && effective &&
            requested.revision !== effective.revision;
          const fixedRestriction = value
            ? productionRestrictions.find(
              (restriction) =>
                restriction.provider === value.provider &&
                restriction.role === role,
            )
            : undefined;
          const preparationStatusPending = !preparationExpanded || preparationLoading;
          const preparationAvailable = !preparationStatusPending && !!preparation;
          const showPreparationHint = !terminal && !singleAgent &&
            editing !== role && preparationStatusPending &&
            ((value?.provider === "codex" && role === "implementer") ||
              pendingReplacement || (requested && !matchesActivated));
          const productionRestriction = value?.provider === "codex" &&
              role === "implementer" && !currentProof &&
              (editing === role || !preparationStatusPending)
            ? preparation
              ? {
                provider: value.provider,
                role,
                status: preparation.status === "unsupported"
                  ? "unsupported" as const
                  : "unverified" as const,
                reason: preparation.status === "supported"
                  ? "The current preparation key has not yet appeared in Supported capability evidence"
                  : preparation.reason,
              }
              : editing === role
              ? {
                provider: value.provider,
                role,
                status: "unverified" as const,
                reason:
                  "Edited values have no authoritative current preparation identity; save the request and validate its exact prepared key",
              }
              : fixedRestriction || {
                provider: value.provider,
                role,
                status: "unverified" as const,
                reason: preparationError ||
                  "Authoritative current preparation is required before Supported evidence can be selected",
              }
            : undefined;
          const runtimeAdmission = preparation?.runtime_admission;
          const runtimeExactResume = runtimeAdmission?.session_id
            ? actions.find((action) =>
              action.kind === "exact_resume" && action.enabled &&
              action.operation === "runtime_probe_resume" &&
              action.binding.session_id === runtimeAdmission.session_id
            )
            : undefined;
          const runtimeSession = runtimeAdmission?.session_id
            ? sessions.find((entry) =>
              entry.id === runtimeAdmission.session_id
            )
            : undefined;
          const snapshots = task.snapshots.filter((snapshot) => {
            if (
              snapshot.attempt_id !== task.active_attempt?.id ||
              !snapshot.complete
            ) return false;
            if (role === "manager") {
              return snapshot.kind === "plan" &&
                snapshot.source_role_generation_id ===
                  switchable?.role_generation_id;
            }
            if (role === "implementer") {
              return snapshot.kind === "checkpoint" &&
                snapshot.source_role_generation_id ===
                  switchable?.role_generation_id;
            }
            if (role === "explorer") return false;
            const kind = role === "plan_reviewer" ? "plan" : "candidate";
            return snapshot.kind === kind && task.reviews.some((review) =>
              review.kind ===
                kind.replace(
                  "candidate",
                  role === "final_verifier" ? "final" : "code",
                ) &&
              review.candidate_hash === snapshot.manifest_hash &&
              review.role_generation_id === switchable?.role_generation_id
            );
          });
          const intent = switches.find((item) =>
            item.attempt_id === task.active_attempt?.id && item.role === role &&
            item.old_generation_id === effective?.effective_generation_id
          );
          return (
            <article
              key={role}
              data-attention-target={`role_settings:${task.id}:${role}`}
              tabIndex={-1}
            >
              <div>
                <strong>{roleLabel(role)}</strong>
                {!!session?.provider_failure_holds?.length && <p>
                  Existing checkout changes, accepted reports and checkpoints are retained.
                  {role === "explorer"
                    ? " Explorer has no supported checkpoint replacement for this failure. Use Pause, Cancel or the task's recovery controls."
                    : role === "manager"
                    ? " Save and verify the requested model/provider here, then use the manager change controls; a role checkpoint switch is not the manager's recovery path."
                    : " Save and verify the requested model/provider here. Replacement still requires the matching verified checkpoint and the existing switch eligibility below; a hold does not prove the agent is idle."}
                </p>}
                {role === "manager" && !terminal && onOpenManagerControls &&
                  <button onClick={onOpenManagerControls}>Open manager change controls</button>}
                <small>
                  {running
                    ? "Running now"
                    : session
                    ? session.status === "exited" ? "Not running" : session.status.replaceAll("_", " ")
                    : effective
                    ? "Active, not running"
                    : "Not started yet"}
                </small>
                {role === "implementer" &&
                  lanes.filter((lane) =>
                    lane.attempt_id === task.active_attempt?.id
                  ).map((lane) => (
                    <small key={lane.id}>
                      Lane {lane.lane_key}: {lane.state} · effective{" "}
                      {lane.effective_generation_id?.slice(0, 8) || "pending"}
                      {lane.pending_settings_revision
                        ? ` · settings rev ${lane.pending_settings_revision} waiting`
                        : ""}
                    </small>
                  ))}
              </div>
              {!terminal && editing === role && value
                ? (
                  <div className="compact-fields role-edit-fields">
                    <label>
                      Provider
                      <select
                        value={value.provider}
                        onChange={(event) =>
                          setConfig({
                            ...value,
                            provider: event.target.value as Provider,
                          })}
                      >
                        <option value="codex">Codex</option>
                        <option value="claude">Claude</option>
                        <option value="agy">Antigravity (AGY)</option>
                      </select>
                    </label>
                    <ModelSelector
                      provider={value.provider}
                      value={value.model}
                      onChange={(model) => setConfig({ ...value, model })}
                      label={`${roleLabel(role)} exact model`}
                      knownExactModels={knownExactModels(value.provider)}
                    />
                    <label>
                      Effort
                      <select
                        value={value.effort}
                        onChange={(event) =>
                          setConfig({ ...value, effort: event.target.value })}
                      >
                        {!["low", "medium", "high", "xhigh", "max", "ultra"]
                          .includes(value.effort) && (
                          <option value={value.effort}>{value.effort}</option>
                        )}
                        <option>low</option>
                        <option>medium</option>
                        <option>high</option>
                        <option>xhigh</option>
                        <option>max</option>
                        <option>ultra</option>
                      </select>
                    </label>
                    <div className="button-row role-edit-actions">
                      <button className="primary" onClick={() => save(role)}>
                        Save request
                      </button>
                      <button onClick={() => setEditing(undefined)}>
                        Cancel
                      </button>
                    </div>
                  </div>
                )
                : (
                  <>
                    <span className="role-profile">
                      {value
                        ? `${providerLabel(value.provider)} · ${value.model} · ${value.effort}`
                        : "Not configured"}
                      {pendingReplacement && (
                        <small> · requested change, not active yet</small>
                      )}
                      <TechnicalDetails>
                        <p>
                          requested revision {requested?.revision ?? "draft"} ·
                          effective revision {effective?.revision ?? "none"}
                          {session ? ` · session ${session.id} · ${session.status}` : ""}
                        </p>
                      </TechnicalDetails>
                    </span>
                    {!terminal && value && (
                      <button
                        onClick={() => {
                          setEditing(role);
                          setConfig(value);
                        }}
                      >
                        Edit
                      </button>
                    )}
                    {!terminal && !value && (
                      <small>
                        Finish project setup or save settings for this task
                        before editing this role.
                      </small>
                    )}
                    {!task.archived &&
                      !["done", "cancelled"].includes(task.lifecycle) &&
                      role !== "final_verifier" && exactResume &&
                      !contractUnavailable &&
                      exactResume.operation !== "runtime_probe_resume" && (
                      <button onClick={() => resume(session, exactResume)}>
                        Resume the stopped session
                      </button>
                    )}
                  </>
                )}
              {intent && (
                <small className="badge waiting">
                  Role change: {String(intent.state).replaceAll("_", " ")}
                </small>
              )}
              {showPreparationHint && (
                <div className="hint">
                  <small>
                    {preparationExpanded
                      ? "Loading exact role preparation status…"
                      : "Role preparation details hidden. Expand to inspect exact verification status."}
                  </small>
                </div>
              )}
              {productionRestriction && (
                <div className="hint">
                  <span className={`badge ${productionRestriction.status}`}>
                    {productionRestriction.status === "unverified"
                      ? "Needs verification"
                      : "Not supported"}
                  </span>{" "}
                  {productionRestriction.status === "unverified"
                    ? "Verification required: "
                    : "Cannot start: "}
                  {productionRestriction.status === "unverified"
                    ? "Run verification for this agent profile in Project setup or the task's Roles tab before starting work."
                    : "This agent cannot run with the current settings. Review Technical details and choose a supported configuration."}
                  <TechnicalDetails>{productionRestriction.reason}</TechnicalDetails>
                </div>
              )}
              <CompatibilityDetails
                compatibility={compatibility}
                verification={currentProof ? "current_profile" : undefined}
                proof={currentProof?.proof}
              />
              {preparation && (
                <small>
                  Prepared contract: {preparation.capability_key ||
                      preparation.qualification_contract !== undefined
                    ? qualificationContractLabel(
                      preparation.qualification_contract,
                    )
                    : "Unavailable; the current launch could not be prepared"}
                </small>
              )}
              {runtimeAdmission && (
                <small>
                  Recorded verification: {qualificationContractLabel(
                    runtimeAdmission.qualification_contract,
                  )}
                </small>
              )}
              {preparationAvailable && !currentProof && value && capabilities.some((item) =>
                item.provider === value.provider && item.role === role &&
                item.proof !== undefined &&
                item.proof.qualification_contract === undefined
              ) && (
                <small>
                  Earlier legacy diagnostic evidence remains in history. It
                  does not qualify these selected settings for a new run.
                </small>
              )}
              {requested && preparation?.task_profile_source && (
                <small>
                  Settings from{" "}
                  {preparation.task_profile_source === "project_default"
                    ? "the project"
                    : "this task"}
                </small>
              )}
              {!terminal && requested && preparation?.status === "unverified" &&
                preparation.compatibility?.status === "matched" &&
                !currentProof && (
                <div className="inline-form runtime-proof-control">
                  <small>
                    Verify a permitted challenge read and authenticated report.
                    Retained roles recall it in the same conversation;
                    Implementer also leaves an owned writer artifact. Final
                    Verifier uses a fresh session. A permission prompt is not
                    required for qualification; any real prompt still uses the
                    normal human approval controls.
                  </small>
                  {stopping && (
                    <small>
                      The {roleLabel(role).toLowerCase()} has exited, but
                      LLMRelay has not yet confirmed that it fully stopped.
                      Verification becomes available once it has.
                    </small>
                  )}
                  {!runtimeAdmission && (
                    <button
                      disabled={!project || stopping}
                      onClick={() =>
                        void prepareRuntime(role, requested.revision)}
                    >
                      Prepare verification
                    </button>
                  )}
                  {runtimeAdmission?.state === "pending_approval" && (
                    <>
                      <small>
                        This verification makes{" "}
                        {runtimeAdmission.fresh_call_count} new agent call
                        {runtimeAdmission.fresh_call_count === 1 ? "" : "s"}.
                        Nothing has started yet.
                      </small>
                      <button
                        disabled={stopping}
                        onClick={() =>
                          void authorizeRuntime(
                            runtimeAdmission.id,
                            runtimeAdmission.scope_hash,
                          )}
                      >
                        Approve verification call
                      </button>
                    </>
                  )}
                  {runtimeAdmission?.probe_state === "authorized" && (
                    <button
                      disabled={stopping}
                      onClick={() =>
                        void runRuntime(runtimeAdmission.id, role, "launch")}
                    >
                      Start verification
                    </button>
                  )}
                  {runtimeAdmission &&
                    ["failed", "stale"].includes(
                      runtimeAdmission.probe_state || runtimeAdmission.state,
                    ) && (
                    <button
                      disabled={!project || stopping}
                      onClick={() =>
                        void prepareRuntime(role, requested.revision)}
                    >
                      Prepare a new verification
                    </button>
                  )}
                  {runtimeAdmission?.probe_state === "running" && (
                    <small>
                      Verification is{" "}
                      {(runtimeAdmission.session_status || "starting").replaceAll("_", " ")}.
                      Watch its output in the Workspace and answer any
                      approvals it asks for there.
                    </small>
                  )}
                  {runtimeExactResume && runtimeSession && (
                    <button
                      onClick={() =>
                        void resume(runtimeSession, runtimeExactResume)}
                    >
                      Resume the verification
                    </button>
                  )}
                  {runtimeAdmission?.probe_state === "evidence_recorded" && (
                    <button
                      onClick={() =>
                        void runRuntime(runtimeAdmission.id, role, "publish")}
                    >
                      Save verification result
                    </button>
                  )}
                  {runtimeAdmission?.failure_reason && (
                    <ErrorNotice error={runtimeAdmission.failure_reason} />
                  )}
                  <small>
                    Choosing a profile starts no paid work and approves nothing
                    else: not installation, implementation, acceptance, retries
                    or blanket permissions.
                  </small>
                </div>
              )}
              {!terminal && pendingReplacement && !replacementEligible &&
                (editing === role || preparationAvailable) && (
                <small className="badge waiting">
                  The requested change is not active yet:{" "}
                  {matchesActivated || taskActivated
                    ? "its verification is missing or out of date."
                    : "verify this profile, then activate it for this task."}
                  {" "}
                  The current settings stay in use until then.
                  {role === "manager"
                    ? " After that, use Change manager at safe boundary or Interrupt and change manager in the task's Controls."
                    : ""}
                </small>
              )}
              {!terminal && requested && !matchesActivated && !taskActivated &&
                (editing === role || preparationAvailable) &&
                (
                  currentProof
                    ? (
                      <button
                        onClick={() => activate(role, requested.revision)}
                      >
                        Activate task profile
                      </button>
                    )
                    : (
                      <small>
                        Not active yet. Verify this exact profile before it can
                        be used for this task; project setup checks alone are
                        not enough.
                      </small>
                    )
                )}
              {!terminal && requested && taskActivated && !matchesActivated && (
                <small className="badge supported">
                  Active for this task only
                </small>
              )}
              {!terminal && switchable && requested && effective &&
                pendingReplacement && replacementEligible &&
                role !== "explorer" && role !== "manager" && (
                <CheckpointSwitch
                  task={task}
                  role={role}
                  snapshots={snapshots}
                  generation={switchable.role_generation_id}
                  sourceSettingsRevision={switchable.config_revision}
                  revision={requested.revision}
                  onChanged={onChanged}
                />
              )}
              {!terminal && stopping && requested && effective &&
                pendingReplacement && replacementEligible &&
                role !== "explorer" && role !== "manager" && (
                <small className="badge waiting">
                  The checkpoint switch becomes available once LLMRelay
                  confirms the current {roleLabel(role).toLowerCase()} has
                  fully stopped.
                </small>
              )}
              {!terminal && role === "explorer" && requested && effective &&
                pendingReplacement && (
                <small className="badge waiting">
                  The Explorer change applies at the next safe point between
                  workflow steps.
                </small>
              )}
              {role === "final_verifier" && session?.status === "exited" && (
                <small>
                  Final verification always runs as a new session, so a stopped
                  one cannot be resumed.
                </small>
              )}
            </article>
          );
        })}
      </div>
      {error && <ErrorNotice error={error} />}
      <p className="hint">
        A change to a running role stays requested until the role reaches a
        safe checkpoint. Resume continues the same agent conversation with the
        same settings. Approvals the agent already granted itself are honored;
        Approvals shows the requests it sends to LLMRelay.
      </p>
    </section>
    </>
  );
}

export function CheckpointSwitch(
  {
    task,
    role,
    snapshots,
    generation,
    sourceSettingsRevision,
    revision,
    onChanged,
  }: {
    task: Task;
    role: Role;
    snapshots: Task["snapshots"];
    generation: string;
    sourceSettingsRevision: number;
    revision: number;
    onChanged: () => void;
  },
) {
  const snapshotKind = role === "manager" || role === "plan_reviewer"
    ? "plan"
    : role === "implementer"
    ? "checkpoint"
    : "candidate";
  const eligibleSnapshots = snapshots.filter((item) => {
    if (
      !item.complete || item.attempt_id !== task.active_attempt?.id ||
      item.kind !== snapshotKind
    ) {
      return false;
    }
    if (role === "manager" || role === "implementer") {
      return item.source_role_generation_id === generation &&
        item.source_settings_revision === sourceSettingsRevision;
    }
    return task.reviews.some((review) =>
      review.role_generation_id === generation &&
      review.candidate_hash === item.manifest_hash &&
      ["delivered", "ambiguous", "finished"].includes(review.delivery_state)
    );
  });
  const [snapshot, setSnapshot] = useState(eligibleSnapshots.at(-1)?.id || "");
  const [handoff, setHandoff] = useState("");
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const switchOperationStorageKey =
    `llmrelay.role.switch.${task.id}.${role}.${generation}`;
  const switchOperationIdentity = useRef<{ body: string; id: string }>(
    (() => {
      try {
        const value = localStorage.getItem(switchOperationStorageKey);
        return value ? JSON.parse(value) : { body: "", id: "" };
      } catch {
        return { body: "", id: "" };
      }
    })(),
  );
  const freeze = async () => {
    try {
      setStatus("Checking role quiescence and snapshot safety…");
      const frozen = await operation<
        { snapshot_id: string; manifest_hash: string }
      >({
        kind: "snapshot_freeze",
        attempt_id: task.active_attempt?.id,
        snapshot_kind: snapshotKind,
      });
      const verified = await operation<{ verified: boolean }>({
        kind: "snapshot_verify",
        snapshot_id: frozen.snapshot_id,
      });
      if (!verified.verified) {
        throw new Error("The frozen checkpoint did not verify");
      }
      setSnapshot(frozen.snapshot_id);
      setStatus(
        `Safe checkpoint ${frozen.manifest_hash.slice(0, 12)} is ready`,
      );
      onChanged();
    } catch (cause) {
      setStatus("Checkpoint blocked");
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const submit = async () => {
    try {
      setError("");
      const request = {
        kind: "switch_role_request",
        attempt_id: task.active_attempt?.id,
        role,
        old_generation_id: generation,
        settings_revision: revision,
        snapshot_id: snapshot,
        handoff: { summary: handoff },
        expected_task_version: task.version,
      };
      const prior = switchOperationIdentity.current.id
        ? switchOperationIdentity.current
        : undefined;
      const stable = reuseOperationIdentity(prior, request);
      switchOperationIdentity.current = {
        body: JSON.stringify(stable.request),
        id: stable.id,
      };
      localStorage.setItem(
        switchOperationStorageKey,
        JSON.stringify(switchOperationIdentity.current),
      );
      await operation({ ...stable.request, operation_id: stable.id } as never);
      switchOperationIdentity.current = { body: "", id: "" };
      localStorage.removeItem(switchOperationStorageKey);
      setStatus("Switch requested; old authority is being fenced");
      onChanged();
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.ambiguous)) {
        switchOperationIdentity.current = { body: "", id: "" };
        localStorage.removeItem(switchOperationStorageKey);
      }
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  };
  return (
    <div className="inline-form">
      <button onClick={freeze}>Freeze safe {snapshotKind} checkpoint</button>
      <select
        aria-label={`${roleLabel(role)} checkpoint`}
        value={snapshot}
        onChange={(event) => setSnapshot(event.target.value)}
      >
        <option value="">Choose verified checkpoint</option>
        {eligibleSnapshots.map((item) => (
          <option key={item.id} value={item.id}>
            {item.kind} · {item.manifest_hash.slice(0, 12)}
          </option>
        ))}
      </select>
      <textarea
        aria-label="Checkpoint handoff"
        value={handoff}
        onChange={(event) => setHandoff(event.target.value)}
        placeholder="Immutable checkpoint and pending work"
      />
      <button disabled={!handoff.trim() || !snapshot} onClick={submit}>
        Request checkpoint switch
      </button>
      {status && <small>{status}</small>}
      {error && <ErrorNotice error={error} />}
    </div>
  );
}
