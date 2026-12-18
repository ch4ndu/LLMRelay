import { isWorkflowProvider, providerLabel } from "../types";
import { terminalGuidance } from "../cmuxRouting";
import { ErrorNotice, TechnicalDetails } from "./ErrorNotice";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  ApiError,
  assertMutationEpoch,
  captureMutationEpoch,
  isInstanceSwitchRefusal,
  command,
  discardUnknownCmuxSurface,
  operationId,
  projectSetupCommand,
  projectSetupLaunch,
  recoveryJournalChanged,
  reuseOperationIdentity,
  setCmuxKeyboardControl,
} from "../api";
import type { StableOperationIdentity } from "../api";
import { field, hasStrings, nonnegativeInteger } from "../apiValidation";
import { withStorageLock } from "../storageCoordination";
import {
  cmuxNewestSurface,
  cmuxOutcomeWithDurableSurface,
  cmuxRouteLabel,
  cmuxSurfacePresentation,
  cmuxViewOutcomeFromSurface,
  recordedOutputText,
} from "../cmuxRouting";
import { ModelSelector } from "./ModelSelector";
import { CompatibilityDetails } from "./RoleSettings";
import { qualificationContractLabel, ROLES } from "../types";
import type {
  CmuxKeyboardControlAction,
  CmuxSessionSurface,
  CmuxViewOutcome,
  CompatibilityExplanation,
  ContinuationAction,
  Project,
  Provider,
  Role,
  RoleConfig,
  RuntimeAdmissionState,
  TripAdapter,
  TripProjectState,
  TripSetupProfile,
  TripSetupProposal,
  TripSetupRecovery,
  TripSetupState,
  TripSetupSuggestion,
} from "../types";

const delegatedRoles: Array<Exclude<Role, "manager">> = [
  "explorer",
  "plan_reviewer",
  "implementer",
  "code_reviewer",
  "final_verifier",
];
const efforts = ["low", "medium", "high", "xhigh", "max", "ultra"];
function runtimeQualificationLabel(admission: RuntimeAdmissionState): string {
  if (admission.probes.length > 0) {
    if (admission.probes.every((probe) =>
      probe.qualification_contract === "functional-v2"
    )) {
      return "Functional qualification group";
    }
    if (admission.probes.every((probe) =>
      probe.qualification_contract === undefined
    )) {
      return "Legacy denial diagnostic group";
    }
  }
  return "Mixed or unknown qualification group";
}
const builtInAdapters: Record<string, TripAdapter> = {
  llmrelay_codex: {
    kind: "native-agent",
    provider: "codex",
    capabilities: {
      read_only: true,
      workspace_write: true,
      resume: true,
      fresh_session: true,
    },
  },
  llmrelay_claude: {
    kind: "native-agent",
    provider: "claude",
    capabilities: {
      read_only: true,
      workspace_write: true,
      resume: true,
      fresh_session: true,
    },
  },
  llmrelay_agy: {
    kind: "native-agent",
    provider: "agy",
    capabilities: {
      read_only: true,
      workspace_write: true,
      resume: true,
      fresh_session: true,
    },
  },
};
type ProfileDraft = Omit<TripSetupProfile, "provider"> & {
  provider: Provider | "";
};
type SetupDraft = {
  projectName: string;
  guidance: string;
  documentation: string;
  focused: string;
  broad: string;
  cleanup: string;
  verificationContracts: TripSetupProposal["verification_contracts"];
  coverage: "" | "minimal" | "moderate" | "extensive";
  cmux: "auto" | "on" | "off";
  agentsContent: string;
  approveLocalExclude: boolean;
  profiles: Record<Exclude<Role, "manager">, ProfileDraft>;
  profileIds: Record<Exclude<Role, "manager">, string>;
  migrationResolutions: Record<string, string>;
};
type ManagerDraft = { provider: Provider | ""; model: string; effort: string };
type SetupStage =
  | "discover"
  | "project-settings"
  | "agents"
  | "review"
  | "activate";
const setupStages: Array<{ id: SetupStage; label: string }> = [
  { id: "discover", label: "Discover" },
  { id: "project-settings", label: "Project settings" },
  { id: "agents", label: "Agents" },
  { id: "review", label: "Review changes" },
  { id: "activate", label: "Activate" },
];
const freshQualificationUnavailable = (
  compatibility?: CompatibilityExplanation | null,
) =>
  compatibility?.status === "unknown_version" ||
  compatibility?.status === "ambiguous_manifest" ||
  compatibility?.status === "manifest_invalid";
const exactResumeUnavailable = (
  compatibility?: CompatibilityExplanation | null,
) =>
  freshQualificationUnavailable(compatibility) ||
  compatibility?.status === "contract_changed" ||
  compatibility?.status === "evidence_stale";
const qualificationResumeUnavailable = (
  compatibility?: CompatibilityExplanation | null,
) => {
  // A qualification probe must resume before it can produce its first receipt.
  // The resume endpoint still validates the frozen session and launch identity.
  if (
    compatibility?.status === "evidence_stale" &&
    compatibility.observed_version === null &&
    compatibility.missing_evidence.length === 1 &&
    compatibility.missing_evidence[0] === "exact_selected_profile_observation"
  ) {
    return false;
  }
  return exactResumeUnavailable(compatibility);
};
const stageForProject = (
  setup: TripSetupState | undefined,
  trip: TripProjectState,
): SetupStage => {
  if (trip.setup_storage === "application" && setup?.proposal &&
    setup.proposal.workflow_storage !== "application" &&
    ["draft", "probing", "preflight_complete", "finalized", "install_authorized"].includes(setup.state)) {
    return "project-settings";
  }
  switch (setup?.state) {
    case "draft":
      return setup.proposal_hash ? "agents" : "project-settings";
    case "probing":
      return "agents";
    case "preflight_complete":
    case "finalized":
      return "review";
    case "install_authorized":
    case "applying":
    case "recovery_required":
    case "activated":
      return "activate";
    case "discovery":
    case "workspace_recovery_required":
    case "aborted":
    case "superseded":
      return "discover";
    default:
      return trip.readiness === "ready" ? "activate" : "discover";
  }
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const setupRequestsInFlight = new Map<string, string>();
type SetupIdentity = StableOperationIdentity & { replayClaimed?: true };

function readSetupIdentities(storageKey: string) {
  try {
    const entries: unknown = JSON.parse(localStorage.getItem(storageKey) ?? "[]");
    if (Array.isArray(entries)) {
      const identities = new Map<string, SetupIdentity>();
      for (const entry of entries) {
        if (!Array.isArray(entry) || entry.length !== 2 ||
          typeof entry[0] !== "string" || identities.has(entry[0]) || !isRecord(entry[1]) ||
          typeof entry[1].id !== "string" || !entry[1].id.trim() ||
          typeof entry[1].body !== "string" || !isRecord(JSON.parse(entry[1].body)) ||
          (entry[1].replayClaimed !== undefined && entry[1].replayClaimed !== true)) {
          throw new Error("Invalid saved setup entry");
        }
        const { id, body, replayClaimed } = entry[1];
        identities.set(entry[0], replayClaimed === true ? { id, body, replayClaimed } : { id, body });
      }
      return identities;
    }
  } catch {
    // An unreadable journal may still contain an unresolved action.
  }
  throw new Error("Saved setup requests could not be read safely.");
}

const hasOnlyKeys = (value: Record<string, unknown>, allowed: string[]) =>
  Object.keys(value).every((key) => allowed.includes(key));
const nonemptyString = (value: unknown): value is string =>
  typeof value === "string" && value.trim().length > 0;
const isSetupRole = (value: unknown): value is Role => ROLES.some((role) => value === role);
const isRoleConfig = (value: unknown) =>
  isWorkflowProvider(field(value, "provider")) &&
  ["model", "effort"].every((key) => nonemptyString(field(value, key)));

function isSetupProposal(value: unknown): boolean {
  if (!isRecord(value)) return false;
  if (value.workflow_storage !== undefined &&
    (value.workflow_storage !== "application" || value.canonical_migration != null ||
      field(value.local_exclude, "approved") !== false)) return false;
  const { guidance, roles, profiles, adapters, verification, host_manager } = value;
  const definitions = field(adapters, "adapters");
  const agentsPath = field(value.agents_file, "relative_path");
  return nonemptyString(value.project_name) &&
    isRoleConfig(host_manager) &&
    Array.isArray(guidance) && guidance.every((item) => typeof item === "string") &&
    typeof field(value.documentation, "no_change_text") === "string" &&
    isRecord(verification) &&
    ["focused", "broad", "cleanup"].every((key) => {
      const commands = verification[key];
      return Array.isArray(commands) && commands.every((item) => typeof item === "string");
    }) &&
    ["minimal", "moderate", "extensive"].some((item) => item === field(value.testing, "coverage")) &&
    ["auto", "on", "off"].some((item) => item === field(value.observability, "cmux")) &&
    (agentsPath === undefined || agentsPath === "AGENTS.md") &&
    typeof field(value.agents_file, "approved_content") === "string" &&
    field(value.local_exclude, "pattern") === "/.local/trip-explorer/" &&
    typeof field(value.local_exclude, "approved") === "boolean" &&
    isRecord(roles) && isRecord(profiles) && isRecord(definitions) &&
    Object.keys(roles).length === delegatedRoles.length &&
    Object.values(profiles).every((profile) =>
      hasStrings(profile, ["provider", "model", "effort", "adapter", "authority", "session"])
    ) &&
    delegatedRoles.every((role) => {
      const profileId = field(roles[role], "profile");
      const profile = typeof profileId === "string" ? profiles[profileId] : undefined;
      const adapter = field(profile, "adapter");
      return isRoleConfig(profile) && typeof adapter === "string" && isRecord(definitions[adapter]);
    });
}

type SetupAction = { key: string; label: string } & (
  | { endpoint: "command"; request: Record<string, unknown> }
  | { endpoint: "operation"; request: Record<string, unknown> & { kind: string } }
);

// Match the journal slot and exact target together, including for drafts and
// proposals that are no longer the visible selection.
function describeSetupAction(request: unknown, projectId: string): SetupAction | undefined {
  if (!isRecord(request)) return;
  const command = (key: string, label: string, fields: string[], valid: boolean): SetupAction | undefined =>
    valid && hasOnlyKeys(request, ["action", ...fields])
      ? { key, label, endpoint: "command", request }
      : undefined;
  const setup = nonemptyString(request.setup_operation_id);
  const project = request.project_id === projectId;
  const version = nonnegativeInteger(request.expected_project_version);
  const proposal = nonemptyString(request.proposal_hash);
  const admission = nonemptyString(request.admission_id) ? request.admission_id : undefined;
  const role = isSetupRole(request.role) ? request.role : undefined;
  switch (request.action) {
    case "inspect_project":
      return command("inspect", "project inspection", ["project_id"], project);
    case "begin_setup":
      return command("begin", "setup start", ["project_id", "expected_project_version", "host_manager"],
        project && version && isRoleConfig(request.host_manager));
    case "stop_setup_manager":
      return command("stop-setup-manager", "setup manager stop", ["setup_operation_id", "expected_project_version"],
        setup && version);
    case "change_setup_manager":
      return command("change-setup-manager", "setup manager change", ["setup_operation_id", "expected_project_version", "host_manager"],
        setup && version && isRoleConfig(request.host_manager));
    case "save_setup_draft":
    case "revise_setup_draft":
      return command("save-draft", "setup proposal", ["setup_operation_id", "expected_project_version", "proposal"],
        setup && version && isSetupProposal(request.proposal));
    case "authorize_setup_probes":
      return command("authorize-probes", "setup probe authorization", ["setup_operation_id", "proposal_hash"], setup && proposal);
    case "finalize_installation":
      return command("finalize-install", "installation finalization", ["setup_operation_id", "proposal_hash"], setup && proposal);
    case "authorize_installation":
      return command("authorize-install", "installation authorization",
        ["setup_operation_id", "proposal_hash", "approved_preimages_hash", "final_source_set_hash"],
        setup && proposal && nonemptyString(request.approved_preimages_hash) && nonemptyString(request.final_source_set_hash));
    case "apply_installation":
      return command("apply-install", "installation apply", ["setup_operation_id", "proposal_hash"], setup && proposal);
    case "recover_installation":
      return command("recover-install", "installation recovery", ["setup_operation_id"], setup);
    case "adopt_installation":
      return command("adopt", "installation adoption", ["project_id", "expected_project_version", "configuration"],
        project && version && isSetupProposal(request.configuration));
    case "prepare_runtime_admission":
      return command(role ? `prepare-runtime:${role}` : "prepare-runtime", "runtime verification preparation",
        ["project_id", "expected_version", "role"],
        project && nonnegativeInteger(request.expected_version) && (request.role === undefined || role !== undefined));
    case "authorize_runtime_admission":
      if (!admission) return;
      return command(`authorize-runtime:${admission}`, "runtime verification authorization",
        ["admission_id", "scope_hash"], nonemptyString(request.scope_hash));
    case "publish_runtime_proof":
      if (!admission || !role) return;
      return command(`publish-runtime:${admission}:${role}`, "runtime proof publication",
        ["admission_id", "role"], true);
  }

  const kind = request.kind;
  if (typeof kind !== "string") return;
  const operation = (key: string, label: string, fields: string[], valid: boolean): SetupAction | undefined =>
    valid && hasOnlyKeys(request, ["kind", ...fields])
      ? { key, label, endpoint: "operation", request: { ...request, kind } }
      : undefined;
  switch (kind) {
    case "trip_setup_dispatch": {
      const attempt = request.attempt_id;
      if (!nonemptyString(attempt) || !role) return;
      const rejection = request.fresh_resume_rejection;
      if (rejection === undefined) {
        return operation(`setup-dispatch:${attempt}:${role}`, "setup launch", ["attempt_id", "role"], true);
      }
      const eventId = field(rejection, "rejection_event_id");
      if (!nonemptyString(eventId)) return;
      return operation(`setup-fresh-resume:${eventId}`, "setup launch",
        ["attempt_id", "role", "fresh_resume_rejection"],
        field(rejection, "attempt_id") === attempt && field(rejection, "role") === role &&
        ["session_id", "role_generation_id", "transcript_epoch"]
          .every((key) => nonemptyString(field(rejection, key))) &&
        nonnegativeInteger(field(rejection, "resume_count")));
    }
    case "role_resume":
      if (!nonemptyString(request.session_id)) return;
      return operation(`role-resume:${request.session_id}`, "setup resume", ["session_id", "prompt"],
        request.prompt === "");
    case "runtime_probe_launch":
    case "runtime_probe_resume": {
      if (!admission || !role) return;
      const action = kind === "runtime_probe_resume" ? "resume" : "launch";
      return operation(`runtime:${admission}:${role}:${action}`, `runtime probe ${action}`, ["admission_id", "role"], true);
    }
  }
}

function recoverableSetupRequests(storageKey: string, projectId: string) {
  const requests = [];
  let unreadable = false;
  try {
    for (const [key, identity] of readSetupIdentities(storageKey)) {
      const action = describeSetupAction(JSON.parse(identity.body), projectId);
      if (action?.key === key && JSON.stringify(action.request) === identity.body) {
        requests.push({ action, identity });
      } else {
        unreadable = true;
      }
    }
  } catch {
    unreadable = true;
  }
  return { requests, unreadable };
}

const lines = (value: unknown) =>
  Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];
const lineText = (value: unknown) => lines(value).join("\n");
const splitLines = (value: string) =>
  value.split("\n").map((item) => item.trim()).filter(Boolean);
const splitCommands = (value: string) =>
  value.split("\n").filter((item) => !!item.trim());
const setupSuggestion = (value: unknown, managed: boolean): TripSetupSuggestion | undefined => {
  if (
    !isRecord(value) || Object.keys(value).length === 0 ||
    !hasOnlyKeys(value, [
      "project_name",
      "guidance",
      "documentation",
      "verification",
      "agents_content",
    ])
  ) return undefined;
  const result: TripSetupSuggestion = {};
  let actionable = false;
  if ("project_name" in value) {
    if (
      typeof value.project_name !== "string" ||
      !value.project_name.trim()
    ) return undefined;
    result.project_name = value.project_name;
    actionable = true;
  }
  if ("guidance" in value) {
    if (
      !Array.isArray(value.guidance) ||
      !value.guidance.every((item) => typeof item === "string" && !!item)
    ) return undefined;
    result.guidance = value.guidance.filter((path) => !managed || path !== "AGENTS.md");
    actionable = true;
  }
  if ("documentation" in value) {
    if (
      !isRecord(value.documentation) ||
      !hasOnlyKeys(value.documentation, ["no_change_text"]) ||
      Object.keys(value.documentation).length !== 1 ||
      typeof value.documentation.no_change_text !== "string" ||
      !value.documentation.no_change_text.trim()
    ) return undefined;
    result.documentation = {
      no_change_text: value.documentation.no_change_text,
    };
    actionable = true;
  }
  if ("verification" in value) {
    if (
      !isRecord(value.verification) ||
      !hasOnlyKeys(value.verification, ["focused", "broad", "cleanup"])
    ) return undefined;
    const verification: TripSetupSuggestion["verification"] = {};
    for (const category of ["focused", "broad", "cleanup"] as const) {
      if (!(category in value.verification)) continue;
      const commands = value.verification[category];
      if (
        !Array.isArray(commands) ||
        !commands.every((command) =>
          typeof command === "string" && !!command.trim() &&
          !command.includes("\n") && !command.includes("\r")
        )
      ) return undefined;
      verification[category] = commands as string[];
      actionable = true;
    }
    result.verification = verification;
  }
  if (!managed && "agents_content" in value) {
    if (
      typeof value.agents_content !== "string" ||
      !value.agents_content.trim()
    ) return undefined;
    result.agents_content = value.agents_content;
    actionable = true;
  }
  return actionable ? result : undefined;
};
const roleName = (role: Role) =>
  role.split("_").map((word) => word[0].toUpperCase() + word.slice(1)).join(
    " ",
  );
const migrationItemDetails = (item: string) => {
  if (item.startsWith("partial:")) {
    return {
      kind: "Incomplete installation",
      path: item.slice("partial:".length),
    };
  }
  if (item.startsWith("alternate_root:")) {
    return {
      kind: "Additional skills folder",
      path: item.slice("alternate_root:".length),
    };
  }
  return { kind: "Existing file conflict", path: item };
};
const fixedContract = (role: Exclude<Role, "manager">) => ({
  authority: role === "implementer"
    ? "workspace-write" as const
    : "read-only" as const,
  session: role === "final_verifier" ? "fresh" as const : "retained" as const,
});
const emptyProfiles = () =>
  Object.fromEntries(delegatedRoles.map((role) => [
    role,
    {
      adapter: "",
      provider: "",
      model: "",
      effort: "",
      service_tier: "",
      ...fixedContract(role),
    },
  ])) as SetupDraft["profiles"];

type PersistedSetupDraft = {
  version: 1;
  scope: string;
  draft: SetupDraft;
  manager: ManagerDraft;
  editingRevision: boolean;
  activeStage: SetupStage;
};
const restoredSetupStage = (
  persisted: PersistedSetupDraft | undefined,
  setup: TripSetupState | undefined,
  trip: TripProjectState,
) => {
  const serverStage = stageForProject(setup, trip);
  if (!persisted) return serverStage;
  const serverStageRequired = !!setup?.recoveries?.length || [
    "workspace_recovery_required",
    "install_authorized",
    "applying",
    "recovery_required",
  ].includes(setup?.state || "");
  if (serverStageRequired) return serverStage;
  return persisted.activeStage;
};

const setupDraftProjectPrefix = (projectId: string) =>
  `llmrelay.trip.draft.v1.${encodeURIComponent(projectId)}.`;
const setupDraftStorageKey = (
  project: Project,
  setup?: TripSetupState,
) => {
  const mode = project.trip?.setup_storage === "application"
    ? `application:${project.trip.bundled_version}:` : "";
  const revision = setup
    ? `${setup.setup_operation_id}:${setup.proposal_hash || "uncommitted"}`
    : `project:${project.version}`;
  return `${setupDraftProjectPrefix(project.id)}${
    encodeURIComponent(mode + revision)
  }`;
};
const removePersistedSetupDraft = (scope: string) => {
  try {
    localStorage.removeItem(scope);
  } catch {
    // Browser storage availability never gates the server-backed workflow.
  }
};
const stringRecord = (value: unknown) =>
  isRecord(value) &&
  Object.values(value).every((item) => typeof item === "string");
const validProfileDraft = (
  value: unknown,
  role: Exclude<Role, "manager">,
): value is ProfileDraft => {
  if (
    !isRecord(value) ||
    !hasOnlyKeys(value, [
      "adapter",
      "provider",
      "model",
      "effort",
      "service_tier",
      "authority",
      "session",
    ])
  ) return false;
  const contract = fixedContract(role);
  return typeof value.adapter === "string" &&
    ["", "codex", "claude", "agy"].includes(String(value.provider)) &&
    typeof value.model === "string" && typeof value.effort === "string" &&
    (value.service_tier === undefined || value.service_tier === null ||
      typeof value.service_tier === "string") &&
    value.authority === contract.authority &&
    value.session === contract.session;
};
const validSetupDraft = (value: unknown): value is SetupDraft => {
  if (
    !isRecord(value) ||
    !hasOnlyKeys(value, [
      "projectName",
      "guidance",
      "documentation",
      "focused",
      "broad",
      "cleanup",
      "verificationContracts",
      "coverage",
      "cmux",
      "agentsContent",
      "approveLocalExclude",
      "profiles",
      "profileIds",
      "migrationResolutions",
    ])
  ) return false;
  if (
    typeof value.projectName !== "string" ||
    typeof value.guidance !== "string" ||
    typeof value.documentation !== "string" ||
    typeof value.focused !== "string" || typeof value.broad !== "string" ||
    typeof value.cleanup !== "string" ||
    !isRecord(value.verificationContracts) ||
    !Object.values(value.verificationContracts).every(isRecord) ||
    !["", "minimal", "moderate", "extensive"].includes(
      String(value.coverage),
    ) || !["auto", "on", "off"].includes(String(value.cmux)) ||
    typeof value.agentsContent !== "string" ||
    typeof value.approveLocalExclude !== "boolean" ||
    !isRecord(value.profiles) || !isRecord(value.profileIds) ||
    !hasOnlyKeys(value.profiles, delegatedRoles) ||
    !hasOnlyKeys(value.profileIds, delegatedRoles) ||
    !stringRecord(value.migrationResolutions)
  ) return false;
  const profiles = value.profiles;
  const profileIds = value.profileIds;
  return delegatedRoles.every((role) =>
    validProfileDraft(profiles[role], role) &&
    typeof profileIds[role] === "string"
  );
};
const loadPersistedSetupDraft = (scope: string) => {
  try {
    const value = JSON.parse(localStorage.getItem(scope) || "null");
    if (
      !isRecord(value) ||
      !hasOnlyKeys(value, [
        "version",
        "scope",
        "draft",
        "manager",
        "editingRevision",
        "activeStage",
      ]) || value.version !== 1 || value.scope !== scope ||
      !validSetupDraft(value.draft) || !isRecord(value.manager) ||
      !hasOnlyKeys(value.manager, ["provider", "model", "effort"]) ||
      !["", "codex", "claude", "agy"].includes(String(value.manager.provider)) ||
      typeof value.manager.model !== "string" ||
      typeof value.manager.effort !== "string" ||
      typeof value.editingRevision !== "boolean" ||
      !setupStages.some((stage) => stage.id === value.activeStage)
    ) {
      removePersistedSetupDraft(scope);
      return undefined;
    }
    return value as PersistedSetupDraft;
  } catch {
    removePersistedSetupDraft(scope);
    return undefined;
  }
};
const retireOtherSetupDrafts = (projectId: string, currentScope: string) => {
  try {
    const prefix = setupDraftProjectPrefix(projectId);
    for (let index = localStorage.length - 1; index >= 0; index--) {
      const key = localStorage.key(index);
      if (key?.startsWith(prefix) && key !== currentScope) {
        localStorage.removeItem(key);
      }
    }
  } catch {
    // The in-memory draft remains usable when browser storage is unavailable.
  }
};

function hydratedDraft(project: Project, setup?: TripSetupState): SetupDraft {
  const saved = setup?.proposal;
  const managed = project.trip?.setup_storage === "application";
  const detected = managed ? undefined : project.trip?.detected?.configuration;
  const source = (saved || detected || {}) as Record<string, unknown>;
  const verification = (source.verification || {}) as Record<string, unknown>;
  const testing = (source.testing || {}) as Record<string, unknown>;
  const observability = (source.observability || {}) as Record<string, unknown>;
  const roles = (source.roles || {}) as Record<string, { profile?: string }>;
  const profiles = (source.profiles || {}) as Record<string, TripSetupProfile>;
  const resultProfiles = emptyProfiles();
  const profileIds = {} as SetupDraft["profileIds"];
  for (const role of delegatedRoles) {
    const profileId = roles[role]?.profile || role;
    profileIds[role] = profileId;
    const profile = profiles[profileId];
    if (profile) resultProfiles[role] = { ...profile };
  }
  const migration = managed ? undefined : saved?.canonical_migration;
  return {
    projectName: typeof source.project_name === "string"
      ? source.project_name
      : project.display_name,
    guidance: managed
      ? splitLines(lineText(source.guidance)).filter((path) => path !== "AGENTS.md").join("\n")
      : lineText(source.guidance || ["AGENTS.md"]),
    documentation:
      typeof (source.documentation as Record<string, unknown> | undefined)
          ?.no_change_text === "string"
        ? String(
          (source.documentation as Record<string, unknown>).no_change_text,
        )
        : "",
    focused: lineText(verification.focused),
    broad: lineText(verification.broad),
    cleanup: lineText(verification.cleanup),
    verificationContracts: saved?.verification_contracts || {},
    coverage:
      ["minimal", "moderate", "extensive"].includes(String(testing.coverage))
        ? testing.coverage as SetupDraft["coverage"]
        : "",
    cmux: ["auto", "on", "off"].includes(String(observability.cmux))
      ? observability.cmux as SetupDraft["cmux"]
      : "off",
    agentsContent: managed ? "" : saved?.agents_file.approved_content ??
      setup?.agents_file.content ?? "",
    approveLocalExclude: managed ? false : saved?.local_exclude.approved ?? false,
    profiles: resultProfiles,
    profileIds,
    migrationResolutions: migration?.resolutions || {},
  };
}

export function ProjectSetup({
  project,
  setup,
  cmuxSurfaces = {},
  onChanged,
  onViewSession,
  inFlightRequests = setupRequestsInFlight,
}: {
  project: Project;
  setup?: TripSetupState;
  cmuxSurfaces?: Record<string, CmuxSessionSurface>;
  onChanged: () => Promise<void> | void;
  onViewSession: (
    sessionId: string,
  ) => Promise<CmuxViewOutcome>;
  // Models distinct window-local guards in tests that share one journal.
  inFlightRequests?: Map<string, string>;
}) {
  const selectedManager = setup?.selected_profiles.find((item) =>
    item.role === "manager"
  )?.profile as RoleConfig | undefined;
  const managerControl = setup?.manager_control;
  const freshUnavailableRoles = new Set(
    setup?.selected_profiles.filter((selection) =>
      selection.selection_state === "selected" &&
      freshQualificationUnavailable(selection.compatibility)
    ).map((selection) => selection.role) || [],
  );
  const qualificationResumeUnavailableRoles = new Set(
    setup?.selected_profiles.filter((selection) =>
      selection.selection_state === "selected" &&
      qualificationResumeUnavailable(selection.compatibility)
    ).map((selection) => selection.role) || [],
  );
  const trip: TripProjectState = project.trip || {
    readiness: "not_initialized",
    reason: "Project setup has not been inspected",
    detected_installation: "unknown",
  };
  const managed = trip.setup_storage === "application";
  const workflowUnavailable = managed && !trip.bundled_version?.trim();
  const legacyProposal = managed && !!setup?.proposal && setup.proposal.workflow_storage !== "application";
  const recoveringFiles = legacyProposal && ["applying", "recovery_required"].includes(setup.state);
  const setupDraftKey = setupDraftStorageKey(project, setup);
  const persistedSetupDraft = useMemo(
    () => loadPersistedSetupDraft(setupDraftKey),
    [setupDraftKey],
  );
  const [manager, setManager] = useState<ManagerDraft>(() =>
    persistedSetupDraft?.manager || selectedManager || {
      provider: "",
      model: "",
      effort: "",
    }
  );
  const [draft, setDraft] = useState<SetupDraft>(() =>
    persistedSetupDraft?.draft || hydratedDraft(project, setup)
  );
  const currentDraft = useRef(draft);
  currentDraft.current = draft;
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [editingRevision, setEditingRevision] = useState(
    persistedSetupDraft?.editingRevision || false,
  );
  const stageSignal = `${setup?.state || "none"}:${
    setup?.proposal_hash || "none"
  }:${trip.readiness}`;
  const [activeStage, setActiveStage] = useState<SetupStage>(() =>
    restoredSetupStage(persistedSetupDraft, setup, trip)
  );
  const stageSignalRef = useRef(stageSignal);
  const setupDraftKeyRef = useRef(setupDraftKey);
  const skipDraftPersistence = useRef(false);
  const operationStorageKey = `llmrelay.trip.operations.${project.id}`;
  const busy = inFlightRequests.get(operationStorageKey) ?? "";
  const [journalVersion, setJournalVersion] = useState(0);
  const journal = useMemo(
    () => recoverableSetupRequests(operationStorageKey, project.id),
    [operationStorageKey, project.id, journalVersion],
  );
  const setupScope = useRef(new AbortController());
  useEffect(() => {
    const scope = new AbortController();
    setupScope.current = scope;
    const onLocalWrite = (event: Event) => {
      if (event instanceof window.CustomEvent && event.detail === operationStorageKey) {
        setJournalVersion((version) => version + 1);
      }
    };
    const onStorage = (event: StorageEvent) => {
      if (event.key === operationStorageKey || event.key === null) {
        setJournalVersion((version) => version + 1);
      }
    };
    window.addEventListener(recoveryJournalChanged, onLocalWrite);
    window.addEventListener("storage", onStorage);
    setJournalVersion((version) => version + 1);
    return () => {
      scope.abort();
      window.removeEventListener(recoveryJournalChanged, onLocalWrite);
      window.removeEventListener("storage", onStorage);
    };
  }, [operationStorageKey]);
  useEffect(() => {
    retireOtherSetupDrafts(project.id, setupDraftKey);
    if (setupDraftKeyRef.current === setupDraftKey) return;
    removePersistedSetupDraft(setupDraftKeyRef.current);
    setupDraftKeyRef.current = setupDraftKey;
    skipDraftPersistence.current = true;
    setDraft(persistedSetupDraft?.draft || hydratedDraft(project, setup));
    setManager(
      persistedSetupDraft?.manager || selectedManager || {
        provider: "",
        model: "",
        effort: "",
      },
    );
    setEditingRevision(persistedSetupDraft?.editingRevision || false);
    setActiveStage(
      restoredSetupStage(persistedSetupDraft, setup, trip),
    );
    stageSignalRef.current = stageSignal;
  }, [
    project.id,
    setupDraftKey,
    persistedSetupDraft,
    selectedManager?.provider,
    selectedManager?.model,
    selectedManager?.effort,
    setup,
    trip,
    stageSignal,
  ]);
  useEffect(() => {
    if (skipDraftPersistence.current) {
      skipDraftPersistence.current = false;
      return;
    }
    if (setupDraftKeyRef.current !== setupDraftKey) return;
    const value: PersistedSetupDraft = {
      version: 1,
      scope: setupDraftKey,
      draft,
      manager,
      editingRevision,
      activeStage,
    };
    try {
      localStorage.setItem(setupDraftKey, JSON.stringify(value));
    } catch {
      // The in-memory draft remains usable when browser storage is unavailable.
    }
  }, [setupDraftKey, draft, manager, editingRevision, activeStage]);
  useEffect(() => {
    if (stageSignalRef.current === stageSignal) return;
    stageSignalRef.current = stageSignal;
    setActiveStage(stageForProject(setup, trip));
  }, [stageSignal, setup, trip]);

  const detected = trip.detected || {};
  const detectedKind = String(
    detected.kind || trip.detected_installation || "unknown",
  );
  const migrationItems = useMemo(
    () =>
      managed || ["compatible", "absent"].includes(detectedKind) ? [] : [
        ...((detected.conflicts as string[] | undefined) || []),
        ...((detected.partial_paths as string[] | undefined) || []).map((
          path,
        ) => `partial:${path}`),
        ...((detected.alternate_roots as string[] | undefined) || []).map((
          path,
        ) => `alternate_root:${path}`),
      ],
    [managed, detected, detectedKind],
  );
  const existingAdapters =
    (setup?.proposal?.adapters || (!managed && detected.adapters) || { adapters: {} })
      .adapters || {};
  const adapterOptions = { ...builtInAdapters, ...existingAdapters };
  const legacyFileAction = (request: Record<string, unknown>) =>
    managed && (["finalize_installation", "authorize_installation", "apply_installation"].includes(
      String(request.action),
    ) || (request.action === "recover_installation" &&
      (!recoveringFiles || request.setup_operation_id !== setup?.setup_operation_id)));

  const notifySetupJournal = () => window.dispatchEvent(
    new window.CustomEvent(recoveryJournalChanged, { detail: operationStorageKey }),
  );
  const saveSetupIdentity = (action: SetupAction, mutationEpoch: number, reviewed?: StableOperationIdentity) =>
    withStorageLock(operationStorageKey, () => {
      assertMutationEpoch(mutationEpoch, reviewed?.id);
      const identities = readSetupIdentities(operationStorageKey);
      const previous = identities.get(action.key);
      if (reviewed && (previous?.id !== reviewed.id || previous.body !== reviewed.body)) {
        throw new Error("The saved setup request changed. Refresh Project setup and check the saved request again.");
      }
      const { id, request } = reuseOperationIdentity(previous, action.request);
      if (previous && previous.id !== id) {
        throw new Error(action.key === "save-draft"
          ? "A different setup proposal is still pending. Refresh Project setup, check its outcome, and recover the saved proposal before saving your edits."
          : "A different setup request is still pending. Refresh Project setup and check its outcome before trying again.");
      }
      const savedAction = describeSetupAction(request, project.id);
      const identity = { body: JSON.stringify(request), id };
      if (!savedAction || savedAction.key !== action.key || (previous && previous.body !== identity.body)) {
        throw new Error("The original setup request could not be checked safely.");
      }
      if (!previous?.replayClaimed) {
        // A replay claim survives a lost response or window close. Only a
        // conclusive outcome can settle the entry after this point.
        identities.set(action.key, previous ? { ...identity, replayClaimed: true } : identity);
        localStorage.setItem(operationStorageKey, JSON.stringify([...identities]));
      }
      return { identity, action: savedAction, replay: !!previous };
    });

  const clearSetupIdentity = (
    key: string,
    identity: StableOperationIdentity,
    conclusive = true,
  ) =>
    withStorageLock(operationStorageKey, () => {
      const identities = readSetupIdentities(operationStorageKey);
      const saved = identities.get(key);
      if (saved?.id !== identity.id || saved.body !== identity.body) return "changed";
      if (!conclusive && saved.replayClaimed) return "retained";
      identities.delete(key);
      localStorage.setItem(operationStorageKey, JSON.stringify([...identities]));
      return "cleared";
    });

  const runSetupAction = async (request: unknown, reviewed?: StableOperationIdentity) => {
    if (inFlightRequests.has(operationStorageKey)) return;
    const action = describeSetupAction(request, project.id);
    if (!action || (reviewed && JSON.stringify(action.request) !== reviewed.body)) {
      setError("The setup request could not be checked safely. Refresh Project setup and check the saved request.");
      return;
    }
    if (legacyFileAction(action.request)) {
      setError("This older request could change project files. Refresh setup and review the saved proposal.");
      return;
    }
    const signal = setupScope.current.signal;
    inFlightRequests.set(operationStorageKey, action.key);
    notifySetupJournal();
    setError("");
    if (action.endpoint === "command") setNotice("");
    try {
      const mutationEpoch = captureMutationEpoch(reviewed?.id);
      let saved;
      try {
        saved = await saveSetupIdentity(action, mutationEpoch, reviewed);
      } catch (cause) {
        if (isInstanceSwitchRefusal(cause)) throw cause;
        if (signal.aborted) return;
        setError(
          `The setup request was not sent. ${
            cause instanceof Error ? cause.message : String(cause)
          }`,
        );
        await onChanged();
        return;
      }
      if (!saved) return;
      notifySetupJournal();
      const { identity, action: original, replay } = saved;
      let response;
      try {
        if (original.endpoint === "operation") {
          await projectSetupLaunch({ ...original.request, operation_id: identity.id }, mutationEpoch);
        } else {
          response = await projectSetupCommand({ kind: "trip", operation_id: identity.id, ...original.request }, mutationEpoch);
        }
      } catch (cause) {
        const terminalRefusal = cause instanceof ApiError && cause.terminalRefusal &&
          cause.operationId === identity.id && !cause.ambiguous;
        let ambiguous = (replay && !terminalRefusal) || (cause instanceof ApiError && cause.ambiguous);
        let storageFailure = "";
        if (!ambiguous) {
          try {
            const settlement = await clearSetupIdentity(action.key, identity, terminalRefusal);
            if (settlement === "changed") return;
            ambiguous = settlement === "retained";
          } catch (storageCause) {
            storageFailure =
              ` Browser storage also failed while clearing the rejected request: ${
                storageCause instanceof Error ? storageCause.message : String(storageCause)
              }`;
          }
        }
        if (signal.aborted) return;
        const message = cause instanceof Error ? cause.message : String(cause);
        setError(
          `${message}${
            ambiguous ? " The setup outcome is uncertain. Refresh and check Project setup before recovering the exact saved request." : ""
          }${storageFailure}`,
        );
        await onChanged();
        return;
      }
      let cleanupError = "";
      try {
        if (await clearSetupIdentity(action.key, identity) === "changed") return;
      } catch (cause) {
        cleanupError = `The setup action completed, but browser storage cleanup failed: ${
          cause instanceof Error ? cause.message : String(cause)
        }`;
      }
      if (signal.aborted) return;
      if (cleanupError) setError(cleanupError);
      if (response) setNotice(String(response.result.state || "Saved"));
      await onChanged();
      if (!signal.aborted) return response?.result;
    } catch (cause) {
      if (!signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      inFlightRequests.delete(operationStorageKey);
      notifySetupJournal();
    }
  };
  const clearPersistedSetupDraft = (suppressNextWrite = false) => {
    removePersistedSetupDraft(setupDraftKey);
    if (suppressNextWrite) skipDraftPersistence.current = true;
  };
  const inspect = () =>
    runSetupAction({ action: "inspect_project", project_id: project.id });
  const begin = () =>
    runSetupAction({
      action: "begin_setup",
      project_id: project.id,
      expected_project_version: project.version,
      host_manager: manager,
    });
  const stopSetupManager = () =>
    setup && runSetupAction({
      action: "stop_setup_manager",
      setup_operation_id: setup.setup_operation_id,
      expected_project_version: project.version,
    });
  const changeSetupManager = () =>
    setup && runSetupAction({
      action: "change_setup_manager",
      setup_operation_id: setup.setup_operation_id,
      expected_project_version: project.version,
      host_manager: manager,
    });
  const proposal = (): TripSetupProposal | undefined => {
    if (!manager.provider || !draft.coverage) return undefined;
    const profiles: Record<string, TripSetupProfile> = {};
    const roles = {} as TripSetupProposal["roles"];
    const proposalAdapters: Record<string, TripAdapter> = {
      ...existingAdapters,
    };
    for (const role of delegatedRoles) {
      const profile = draft.profiles[role];
      if (profile.service_tier?.trim()) {
        return undefined;
      }
      if (!profile.provider) return undefined;
      const profileId = draft.profileIds[role] || role;
      profiles[profileId] = {
        ...profile,
        provider: profile.provider,
        service_tier: profile.service_tier || null,
      };
      roles[role] = { profile: profileId };
      if (
        !proposalAdapters[profile.adapter] && builtInAdapters[profile.adapter]
      ) {
        proposalAdapters[profile.adapter] = builtInAdapters[profile.adapter];
      }
    }
    const canonicalMigration = migrationItems.length
      ? {
        observed_kind: detectedKind,
        observation_hash: String(detected.observation_hash || ""),
        unresolved_conflicts: migrationItems.filter((item) =>
          !draft.migrationResolutions[item]
        ),
        resolutions: draft.migrationResolutions,
      }
      : undefined;
    const guidance = splitLines(draft.guidance).filter((path) => path !== "AGENTS.md");
    if (!managed || setup?.agents_file.exists) guidance.unshift("AGENTS.md");
    return {
      ...(managed ? { workflow_storage: "application" } : {}),
      project_name: draft.projectName.trim(),
      host_manager: manager as RoleConfig,
      guidance: Array.from(new Set(guidance)),
      documentation: { no_change_text: draft.documentation },
      verification: {
        focused: splitCommands(draft.focused),
        broad: splitCommands(draft.broad),
        cleanup: splitCommands(draft.cleanup),
      },
      verification_contracts: draft.verificationContracts,
      testing: { coverage: draft.coverage },
      observability: { cmux: draft.cmux },
      roles,
      profiles,
      adapters: { adapters: proposalAdapters },
      agents_file: {
        relative_path: "AGENTS.md",
        approved_content: managed ? setup?.agents_file.content ?? "" : draft.agentsContent,
      },
      local_exclude: {
        pattern: "/.local/trip-explorer/",
        approved: !managed && draft.approveLocalExclude,
      },
      ...(canonicalMigration
        ? { canonical_migration: canonicalMigration }
        : {}),
    };
  };
  const proposalValue = proposal();
  const proposalProblem = (() => {
    if (managerControl?.hold) {
      return "Replace the held discovery manager and explicitly launch the fresh revision before saving a proposal.";
    }
    if (!manager.provider || !manager.model.trim() || !manager.effort) {
      return "Complete the exact host manager profile.";
    }
    if (!setup?.probe_receipts.some((receipt) => receipt.role === "manager")) {
      return "Complete the retained host-manager discovery and record its role-bound receipt first.";
    }
    if (!draft.projectName.trim()) return "Enter the project name.";
    if (!draft.coverage) {
      return "Choose minimal, moderate, or extensive test coverage.";
    }
    if (!draft.documentation.trim()) {
      return "Enter the documentation no-change text.";
    }
    if (workflowUnavailable) return "Refresh setup to check the bundled TRIP version.";
    if (managed && (setup.agents_file.error || typeof setup.agents_file.exists !== "boolean" ||
      typeof setup.agents_file.content !== "string" ||
      (!setup.agents_file.exists && setup.agents_file.content !== ""))) {
      return "Refresh project setup to check AGENTS.md before saving.";
    }
    if (managed && splitLines(draft.guidance).some((path) =>
      /^(?:\.agents\/(?:skills|trip-explorer|trip)|\.(?:claude|codex|gemini)\/skills)(?:\/|$)/i.test(path)
    )) return "Choose project guidance outside the standalone workflow folders.";
    if (!managed && !draft.agentsContent.trim()) {
      return "Review and approve the exact AGENTS.md content.";
    }
    for (const role of delegatedRoles) {
      const profile = draft.profiles[role];
      if (profile.service_tier?.trim()) {
        return `${
          roleName(role)
        } has an unsupported service tier. Clear it before preflight.`;
      }
      if (
        !profile.adapter || !profile.provider || !profile.model.trim() ||
        !profile.effort
      ) return `Complete the exact ${roleName(role)} profile.`;
      const adapter = adapterOptions[profile.adapter];
      if (
        !adapter ||
        !["native-agent", "builtin-cli"].includes(String(adapter.kind))
      ) {
        return `${
          roleName(role)
        } uses a preserved adapter that this release cannot launch.`;
      }
      if (adapter.provider !== profile.provider) {
        return `${
          roleName(role)
        } provider does not match its selected adapter.`;
      }
      const requiredAuthority = role === "implementer"
        ? "workspace_write"
        : "read_only";
      const requiredSession = role === "final_verifier"
        ? "fresh_session"
        : "resume";
      if (
        adapter.capabilities?.[requiredAuthority] !== true ||
        adapter.capabilities?.[requiredSession] !== true
      ) {
        return `${
          roleName(role)
        } uses an adapter that cannot enforce its required ${
          fixedContract(role).authority
        } and ${fixedContract(role).session} contract.`;
      }
    }
    if (migrationItems.length && !detected.observation_hash) {
      return "Run discovery again to bind the existing-installation observation before choosing migration resolutions.";
    }
    if (migrationItems.some((item) => !draft.migrationResolutions[item])) {
      return "Choose an explicit preservation resolution for every existing-installation conflict.";
    }
    return "";
  })();
  const saveDraft = async () => {
    if (!setup || !proposalValue) return;
    const result = await runSetupAction({
      action: editingRevision ? "revise_setup_draft" : "save_setup_draft",
      setup_operation_id: setup.setup_operation_id,
      expected_project_version: project.version,
      proposal: proposalValue,
    });
    if (result && currentDraft.current === draft && setupDraftKeyRef.current === setupDraftKey) {
      clearPersistedSetupDraft();
    }
  };
  const authorizeProbes = () =>
    setup?.proposal_hash && runSetupAction({
      action: "authorize_setup_probes",
      setup_operation_id: setup.setup_operation_id,
      proposal_hash: setup.proposal_hash,
    });
  const authorizeInstall = () =>
    setup?.proposal_hash && setup.approved_preimages_hash &&
    setup.final_source_set_hash &&
    runSetupAction({
      action: "authorize_installation",
      setup_operation_id: setup.setup_operation_id,
      proposal_hash: setup.proposal_hash,
      approved_preimages_hash: setup.approved_preimages_hash,
      final_source_set_hash: setup.final_source_set_hash,
    });
  const finalizeInstall = () =>
    setup?.proposal_hash && runSetupAction({
      action: "finalize_installation",
      setup_operation_id: setup.setup_operation_id,
      proposal_hash: setup.proposal_hash,
    });
  const applyInstall = () =>
    setup?.proposal_hash && runSetupAction({
      action: "apply_installation",
      setup_operation_id: setup.setup_operation_id,
      proposal_hash: setup.proposal_hash,
    });
  const recoverInstall = () =>
    setup && runSetupAction({
      action: "recover_installation",
      setup_operation_id: setup.setup_operation_id,
    });
  const adopt = () =>
    setup?.proposal && runSetupAction({
      action: "adopt_installation",
      project_id: project.id,
      expected_project_version: project.version,
      configuration: setup.proposal,
    });
  const prepareRuntime = async (role?: Role) => {
    const result = await runSetupAction({
      action: "prepare_runtime_admission",
      project_id: project.id,
      expected_version: project.version,
      ...(role ? { role } : {}),
    });
    if (typeof result?.entity_id === "string" && result.entity_id.trim()) {
      setRuntimeAdmissionId(result.entity_id);
    }
  };
  const authorizeRuntime = (admissionId: string, scopeHash: string) =>
    runSetupAction({
      action: "authorize_runtime_admission",
      admission_id: admissionId,
      scope_hash: scopeHash,
    });
  const publishRuntime = (admissionId: string, role: Role) =>
    runSetupAction({
      action: "publish_runtime_proof",
      admission_id: admissionId,
      role,
    });
  const runtimeDispatch = (admissionId: string, role: Role, resume = false) =>
    runSetupAction({ kind: resume ? "runtime_probe_resume" : "runtime_probe_launch", admission_id: admissionId, role });
  const dispatch = (attemptId: string, role: Role, sessionId?: string) =>
    sessionId
      ? runSetupAction({ kind: "role_resume", session_id: sessionId, prompt: "" })
      : runSetupAction({ kind: "trip_setup_dispatch", attempt_id: attemptId, role });
  const dispatchFreshSetup = async (action: ContinuationAction) => {
    const attemptId = action.binding.attempt_id;
    const role = action.binding.role;
    const rejectionEventId = action.binding.rejection_event_id;
    if (
      !nonemptyString(attemptId) || !isSetupRole(role) || !nonemptyString(rejectionEventId)
    ) {
      setError(
        "The fresh setup action is missing its immutable authority binding. Refresh and reconcile before retrying.",
      );
      return;
    }
    await runSetupAction({
      kind: "trip_setup_dispatch",
      attempt_id: attemptId,
      role,
      fresh_resume_rejection: action.binding,
    });
  };

  const managerValid = !!manager.provider && !!manager.model.trim() &&
    !!manager.effort;
  const currentManagerSelection = selectedManager || managerControl?.requested;
  const managerMatchesCurrent = !!currentManagerSelection &&
    manager.provider === currentManagerSelection.provider &&
    manager.model.trim() === currentManagerSelection.model &&
    manager.effort === currentManagerSelection.effort;
  const managerRestartAllowed = !!managerControl?.hold &&
    managerControl.quiescent && managerControl.next_action.action === "change";
  const managerProfileLabel = (profile?: RoleConfig | null) =>
    profile
      ? `provider ${profile.provider} · model ${profile.model} · effort ${profile.effort}`
      : "not launched";
  const knownExactModels = (provider: Provider | "") =>
    provider
      ? [
        manager.provider === provider ? manager.model : "",
        ...delegatedRoles.map((role) => {
          const profile = draft.profiles[role];
          return profile.provider === provider ? profile.model : "";
        }),
        ...(setup?.selected_profiles || []).map((selection) => {
          const profile = selection.profile;
          return profile?.provider === provider ? profile.model : "";
        }),
      ]
      : [];
  const updateProfile = (
    role: Exclude<Role, "manager">,
    next: ProfileDraft,
  ) => {
    setDraft((current) => {
      const profileId = current.profileIds[role];
      const profiles = { ...current.profiles };
      for (const candidate of delegatedRoles) {
        if (current.profileIds[candidate] === profileId) {
          profiles[candidate] = next;
        }
      }
      return { ...current, profiles };
    });
  };
  const receiptsByRole = new Map(
    setup?.probe_receipts.filter((receipt) =>
      receipt.result === "success" && receipt.capability_key &&
      receipt.adapter_hash
    ).map((receipt) => [receipt.role, receipt]) || [],
  );
  const managerReceipts =
    setup?.probe_receipts.filter((receipt) => receipt.role === "manager") || [];
  const discoveryManagerHeld = !!managerControl?.hold;
  const usableManagerReceipts = discoveryManagerHeld ? [] : managerReceipts;
  const hasUsableManagerReceipt = receiptsByRole.has("manager") &&
    !discoveryManagerHeld;
  const discoverySuggestion = usableManagerReceipts
    .map((receipt) => setupSuggestion(receipt.evidence.setup_proposal_summary, managed))
    .find((suggestion) => suggestion !== undefined);
  const suggestedPolicyLabels = discoverySuggestion
    ? [
      discoverySuggestion.project_name !== undefined ? "project name" : "",
      discoverySuggestion.guidance !== undefined ? "guidance paths" : "",
      discoverySuggestion.documentation !== undefined
        ? "documentation no-change text"
        : "",
      discoverySuggestion.verification?.focused !== undefined
        ? "focused commands"
        : "",
      discoverySuggestion.verification?.broad !== undefined
        ? "broad commands"
        : "",
      discoverySuggestion.verification?.cleanup !== undefined
        ? "cleanup commands"
        : "",
      discoverySuggestion.agents_content !== undefined ? "AGENTS.md draft" : "",
    ].filter(Boolean)
    : [];
  const applyDiscoverySuggestion = () => {
    if (!discoverySuggestion) return;
    const hasVerificationSuggestion =
      discoverySuggestion.verification?.focused !== undefined ||
      discoverySuggestion.verification?.broad !== undefined ||
      discoverySuggestion.verification?.cleanup !== undefined;
    setDraft((current) => ({
      ...current,
      projectName: discoverySuggestion.project_name ?? current.projectName,
      guidance: discoverySuggestion.guidance !== undefined
        ? discoverySuggestion.guidance.join("\n")
        : current.guidance,
      documentation: discoverySuggestion.documentation?.no_change_text ??
        current.documentation,
      focused: discoverySuggestion.verification?.focused !== undefined
        ? discoverySuggestion.verification.focused.join("\n")
        : current.focused,
      broad: discoverySuggestion.verification?.broad !== undefined
        ? discoverySuggestion.verification.broad.join("\n")
        : current.broad,
      cleanup: discoverySuggestion.verification?.cleanup !== undefined
        ? discoverySuggestion.verification.cleanup.join("\n")
        : current.cleanup,
      verificationContracts: hasVerificationSuggestion
        ? {}
        : current.verificationContracts,
      agentsContent: discoverySuggestion.agents_content ??
        current.agentsContent,
    }));
    setError("");
    setNotice(
      `Applied ${
        suggestedPolicyLabels.join(", ")
      } to the local draft. Nothing was saved or approved.`,
    );
  };
  const setupStopped = setup?.sessions.every((session) =>
    ["exited", "launch_failed"].includes(session.status)
  ) && !setup.recoveries?.length;
  const revisionEligible = !!setup && [
    "probing",
    "preflight_complete",
    "finalized",
    "install_authorized",
    "activated",
  ].includes(setup.state) && (!managed || setupStopped);
  const showProposalEditor = !!setup &&
    !discoveryManagerHeld &&
    (editingRevision || ["discovery", "draft"].includes(setup.state));
  const [runtimeAdmissionId, setRuntimeAdmissionId] = useState<string | null>(
    null,
  );
  const runtimeAdmissions =
    setup?.runtime_admissions?.filter((item) => !item.task_id) || [];
  const actionableRuntimeAdmission = runtimeAdmissions.find((item) =>
    item.id.trim() !== "" && item.project_id === project.id &&
    item.task_id === null &&
    setup?.project_id === project.id &&
    setup.continuation_actions?.some((action) =>
      action.kind === "prepare_corrected_runtime" && action.enabled &&
      action.operation === "prepare_runtime_admission" &&
      action.binding.project_id === project.id &&
      action.binding.task_id === null &&
      action.binding.admission_id === item.id
    )
  );
  const runtimeAdmission =
    runtimeAdmissions.find((item) => item.id === runtimeAdmissionId) ||
    actionableRuntimeAdmission ||
    runtimeAdmissions[0];
  const setupContinuationActions = (setup?.continuation_actions || []).filter(
    (action) => action.operation === "trip_setup_dispatch",
  );
  const recoverSetupApply = (setup?.continuation_actions || []).find(
    (action) =>
      action.kind === "recover_setup_apply" &&
      action.operation === "recover_installation",
  );
  const serverStage = stageForProject(setup, trip);
  const stageProgressLabel = (stage: SetupStage) => {
    if (editingRevision) {
      if (stage === "project-settings") return "Correction draft";
      if (stage === "activate") return "Active revision";
      return stage === activeStage ? "Viewing" : "Available";
    }
    switch (stage) {
      case "discover":
        return hasUsableManagerReceipt
          ? "Complete"
          : serverStage === stage
          ? "Current"
          : "Available";
      case "project-settings":
        return setup?.proposal_hash
          ? "Saved"
          : usableManagerReceipts.length > 0
          ? "Next"
          : serverStage === stage
          ? "Current"
          : "Upcoming";
      case "agents":
        return allReceipts
          ? "Verified"
          : serverStage === stage
          ? "Current"
          : setup?.proposal_hash
          ? "Next"
          : "Upcoming";
      case "review":
        return [
            "install_authorized",
            "applying",
            "recovery_required",
            "activated",
          ].includes(setup?.state || "")
          ? "Approved"
          : serverStage === stage
          ? "Current"
          : allReceipts
          ? "Next"
          : "Upcoming";
      case "activate":
        return trip.readiness === "ready"
          ? "Active"
          : serverStage === stage
          ? "Current"
          : "Upcoming";
    }
  };
  const proposalProblemStage: SetupStage = proposalProblem.includes(
      "host-manager discovery",
    )
    ? "discover"
    : proposalProblem.includes("Run discovery again")
    ? "discover"
    : proposalProblem.includes("host manager profile")
    ? "project-settings"
    : proposalProblem.includes("profile") ||
        proposalProblem.includes("adapter") ||
        proposalProblem.includes("provider") ||
        proposalProblem.includes("service tier")
    ? "agents"
    : proposalProblem.includes("preservation") ||
        proposalProblem.includes("existing-installation")
    ? "review"
    : "project-settings";
  const setupVerifications = (setup?.selected_profiles || [])
    .filter((selection) => selection.selection_state === "selected")
    .map((selection) => {
      const receipt = setup?.probe_receipts.filter((item) =>
        item.role === selection.role
      )
        .sort((left, right) =>
          right.created_at.localeCompare(left.created_at)
        )[0];
      const profile = selection.profile;
      const authority = selection.role === "implementer"
        ? "workspace-write"
        : "read-only";
      const sessionMode = selection.role === "final_verifier"
        ? "fresh"
        : "retained";
      const matchesSelection = !!receipt && !!profile &&
        !!selection.profile_hash &&
        receipt.profile_hash === selection.profile_hash &&
        receipt.provider === profile.provider &&
        receipt.authority === authority &&
        receipt.session_mode === sessionMode &&
        (selection.role === "manager" ||
          ("authority" in profile && profile.authority === authority &&
            "session" in profile && profile.session === sessionMode));
      const bound = !!receipt?.id && matchesSelection &&
        !!selection.current_adapter_hash &&
        receipt.adapter_hash === selection.current_adapter_hash &&
        !!receipt.capability_key &&
        !!receipt.generation_id && !!receipt.model_evidence.trim() &&
        !!receipt.created_at &&
        receipt.evidence.session_mode_observed === sessionMode;
      const passed = receipt?.result === "success" && bound;
      const message = !receipt
        ? "This profile has not been checked for setup yet."
        : !matchesSelection
        ? "The latest setup receipt does not match the selected profile. Verify the current selection again."
        : receipt.result !== "success"
        ? "The latest setup check for this profile did not succeed. Review its result before verifying again."
        : !bound
        ? "A historical or mismatched setup receipt is recorded; current profile and adapter bindings are unverified."
        : "Setup check passed for the selected profile.";
      return { selection, passed, message };
    });
  const unverifiedSetupProfiles = setupVerifications.filter((item) =>
    !item.passed
  );
  const allReceipts = ROLES.every((role) => managed
    ? setupVerifications.some((item) => item.selection.role === role && item.passed)
    : receiptsByRole.has(role)
  );
  const reviewTeam = managed && !legacyProposal && !editingRevision && !!setup &&
    ["probing", "preflight_complete"].includes(setup.state);
  const activationProblem = !setupStopped
    ? "Wait for setup sessions to finish and resolve any recovery steps."
    : !allReceipts || setupVerifications.length !== ROLES.length
    ? "Check all six selected roles in Agents before activating this team."
    : workflowUnavailable || setup?.project_id !== project.id ||
        (trip.setup_operation_id && setup.setup_operation_id !== trip.setup_operation_id) ||
        !/^[a-f0-9]{64}$/.test(setup.proposal_hash ?? "") ||
        setup.proposal?.workflow_storage !== "application" || !isSetupProposal(setup.proposal)
    ? "Refresh project setup to review the saved proposal."
    : "";
  return (
    <section
      className="trip-setup"
      aria-label={`TRIP Explorer setup for ${project.display_name}`}
      data-attention-target={`project_setup:${project.id}`}
      tabIndex={-1}
    >
      <header>
        <div>
          <span className="eyebrow">Guided project setup</span>
          <h4>Set up {project.display_name}</h4>
          <p>{trip.reason}</p>
        </div>
        <span
          className={`badge ${
            trip.readiness === "ready" ? "supported" : "waiting"
          }`}
        >
          {trip.readiness === "ready"
            ? "Setup activated"
            : trip.readiness.replaceAll("_", " ")}
        </span>
      </header>
      {journal.unreadable && (
        <ErrorNotice error="One or more saved setup requests could not be checked. Refresh Project setup and review its current state." />
      )}
      {journal.requests.map(({ action: { key, request, label }, identity }) => (
        <section key={key} className="warning" aria-label={`Saved ${label}`}>
          <p>LLMRelay saved your {label} request. Refresh to see the latest project settings.{" "}
            {legacyFileAction(request)
              ? "This earlier file update is available for review only."
              : "To recover this request, send it again with its original details."}
          </p>
          <button type="button" disabled={!!busy} onClick={onChanged}>Refresh project setup</button>
          <details>
            <summary>Original request</summary>
            <pre>{JSON.stringify({ operation_id: identity.id, ...request }, null, 2)}</pre>
          </details>
          {!legacyFileAction(request) && <button
            type="button"
            disabled={!!busy}
            onClick={() => void runSetupAction(request, identity)}
          >
            Recover saved {label}
          </button>}
        </section>
      ))}
      {unverifiedSetupProfiles.length > 0 && (
        <p
          className={trip.readiness === "ready" ? "hint" : "warning"}
          role="status"
        >
          {trip.readiness === "ready"
            ? "Recorded setup verification needs review for:"
            : "The current setup draft needs agent verification for:"}{" "}
          {unverifiedSetupProfiles.map(({ selection }) =>
            roleName(selection.role)
          ).join(
            ", ",
          )}. {trip.readiness === "ready"
            ? "These are installation records, not the current permission to run task agents. Check Runtime verification here and the Roles tab of each task for current runtime evidence."
            : "See Agent verification below for what changed before continuing setup."}
        </p>
      )}
      {setupVerifications.length > 0 && (
        <section className="panel" aria-label="Agent verification">
          <h5>
            {trip.readiness === "ready"
              ? "Setup verification history"
              : "Agent verification"}
          </h5>
          <p>
            {setupVerifications.length -
              unverifiedSetupProfiles.length}/{setupVerifications.length}{" "}
            selected profiles have current successful setup checks. These are
            installation records; runtime verification is separate. Check
            Runtime verification here and the Roles tab of each task for
            permission to run ordinary task agents.
          </p>
          {setupVerifications.map(({ selection, passed, message }) => {
            const profile = selection.profile;
            return (
              <div key={selection.role}>
                <strong>
                  {roleName(selection.role)} · {profile?.provider ? providerLabel(profile.provider) : "not selected"}
                </strong>
                <p className={passed ? "success" : "hint"}>{message}</p>
                {selection.compatibility && (trip.readiness !== "ready" &&
                    qualificationResumeUnavailable(selection.compatibility)
                  ? (
                    <CompatibilityDetails
                      compatibility={selection.compatibility}
                    />
                  )
                  : (
                    <TechnicalDetails>
                      <CompatibilityDetails
                        compatibility={selection.compatibility}
                      />
                    </TechnicalDetails>
                  ))}
              </div>
            );
          })}
        </section>
      )}
      <div className="setup-summary">
        {managed
          ? workflowUnavailable
            ? <span className="warning">Refresh setup to check the bundled TRIP version.</span>
            : <span>LLMRelay uses bundled TRIP <strong>{trip.bundled_version}</strong>. Project skills stay separate.</span>
          : <span>Detected: <strong>{detectedKind.replaceAll("_", " ")}</strong></span>}
        <span>
          Workflow: <strong>{trip.workflow_id || "not activated"}</strong>
        </span>
        <span>
          Source:{" "}
          <code>{trip.upstream_source_hash?.slice(0, 12) || "pending"}</code>
        </span>
      </div>
      <nav className="setup-stage-nav" aria-label="Project setup stages">
        {setupStages.map((stage, index) => (
          <button
            type="button"
            key={stage.id}
            className={activeStage === stage.id ? "active" : ""}
            aria-current={activeStage === stage.id ? "step" : undefined}
            onClick={() => setActiveStage(stage.id)}
          >
            <span aria-hidden="true">{index + 1}</span>
            <strong>{stage.label}</strong>
            <small>{stageProgressLabel(stage.id)}</small>
          </button>
        ))}
      </nav>
      {legacyProposal && !recoveringFiles && setup.state !== "activated" && (
        <p className="warning">
          This earlier proposal would change project files. Review Project settings and save a new proposal to continue.
        </p>
      )}
      {!managed && (detected.conflicts as string[] | undefined)?.map((item) => (
        <p className="warning" key={item}>{item}</p>
      ))}
      {!managed && detected.configuration_error && (
        <ErrorNotice error={detected.configuration_error} />
      )}
      {activeStage === "discover" && (
        <div className="setup-stage-heading">
          <div>
            <span className="eyebrow">Stage 1 of 5</span>
            <h5>Discover the existing project setup</h5>
            <p className="hint">
              Inspect the repository, then let the selected manager suggest a
              local draft. Discovery does not authorize installation.
            </p>
          </div>
          <button
            disabled={!!busy}
            onClick={() => void inspect()}
          >
            Inspect existing setup
          </button>
        </div>
      )}
      {activeStage === "discover" && !setup && trip.readiness !== "ready" && (
        <fieldset className="setup-step">
          <legend>Select the host manager for discovery</legend>
          <p className="hint">
            This is the app-host manager, separate from the five delegated TRIP
            roles. Suggested values are not consent; choose every value
            explicitly.
          </p>
          <div className="form-grid three">
            <label>
              Provider<select
                value={manager.provider}
                onChange={(event) =>
                  setManager({
                    ...manager,
                    provider: event.target.value as Provider | "",
                  })}
              >
                <option value="">Choose provider</option>
                <option value="codex">Codex</option>
                <option value="claude">Claude</option>
                <option value="agy">Antigravity (AGY)</option>
              </select>
            </label>
            <ModelSelector
              provider={manager.provider}
              value={manager.model}
              onChange={(model) => setManager({ ...manager, model })}
              label="Exact model"
              knownExactModels={knownExactModels(manager.provider)}
            />
            <label>
              Reasoning effort<select
                value={manager.effort}
                onChange={(event) =>
                  setManager({ ...manager, effort: event.target.value })}
              >
                <option value="">Choose effort</option>
                {manager.effort && !efforts.includes(manager.effort) && (
                  <option value={manager.effort}>{manager.effort}</option>
                )}
                {efforts.map((value) => <option key={value}>{value}</option>)}
              </select>
            </label>
          </div>
          <button
            className="primary"
            disabled={!managerValid || detectedKind === "unknown" || workflowUnavailable || !!busy}
            title={detectedKind === "unknown"
              ? "Discover the existing installation first"
              : undefined}
            onClick={() => void begin()}
          >
            Start project discovery
          </button>
        </fieldset>
      )}
      {setup && (
        <>
          <p className="setup-identity">
            <strong>Setup operation:</strong>{" "}
            <code>{setup.setup_operation_id}</code> · state{" "}
            {setup.state.replaceAll("_", " ")}
          </p>
          <div className="setup-summary">
            {setup.discovery_status && (
              <span>
                Discovery: <strong>{setup.discovery_status.status}</strong>{" "}
                · workspace{" "}
                {setup.discovery_status.workspace_state || "unknown"} · permits
                {" "}
                {setup.discovery_status
                  .consumed_permits}/{setup.discovery_status.issued_permits +
                  setup.discovery_status.consumed_permits}
              </span>
            )}
            {setup.probe_status && (
              <span>
                Probe attempt: <strong>{setup.probe_status.status}</strong>{" "}
                · workspace {setup.probe_status.workspace_state || "unknown"}
                {" "}
                · permits {setup.probe_status
                  .consumed_permits}/{setup.probe_status.issued_permits +
                  setup.probe_status.consumed_permits}
              </span>
            )}
          </div>
          {setup.error && <ErrorNotice error={setup.error} />}
          {setupContinuationActions.map((action) => (
            <section
              className="setup-step"
              key={`${action.kind}:${
                action.binding.rejection_event_id || action.reason
              }`}
            >
              <span className="eyebrow">Setup session recovery</span>
              <h5>
                {action.kind === "fresh_accounted_retry"
                  ? "Start a fresh accounted setup session"
                  : action.kind.replaceAll("_", " ")}
              </h5>
              <p className="hint">{action.reason}</p>
              {action.accounting_note && (
                <p className="hint">{action.accounting_note}</p>
              )}
              {action.kind === "fresh_accounted_retry" && (
                <button
                  className="primary"
                  disabled={!action.enabled || !!busy}
                  onClick={() => void dispatchFreshSetup(action)}
                >
                  Start fresh accounted setup session
                </button>
              )}
            </section>
          ))}
          {activeStage === "discover" && !setup.proposal_hash &&
            managerControl && (
            <section className="setup-step discovery-manager-control">
              <span className="eyebrow">Project setup agent</span>
              <h5>Stop or replace the exact discovery manager</h5>
              <dl>
                <dt>Current profile</dt>
                <dd>{managerProfileLabel(managerControl.current)}</dd>
                <dt>Requested profile</dt>
                <dd>{managerProfileLabel(managerControl.requested)}</dd>
                <dt>Effective launch profile</dt>
                <dd>{managerProfileLabel(managerControl.effective)}</dd>
                <dt>Interrupt state</dt>
                <dd>
                  {managerControl.interrupt_requested
                    ? "interrupt requested; exit is not inferred"
                    : "no interrupt request recorded"}
                </dd>
                <dt>Process state</dt>
                <dd>
                  {managerControl.quiescent
                    ? "positively quiescent"
                    : "not yet positively quiescent"}
                </dd>
              </dl>
              <p className="hint">
                <strong>
                  Next action: {managerControl.next_action.action}
                </strong>
                {" · "}
                {managerControl.next_action.reason}
              </p>
              {managerControl.hold && (
                <p className="warning">
                  Durable manager dispatch hold:{" "}
                  {managerControl.hold.state}. It remains in force across
                  refresh and restart until this replacement is superseded.
                </p>
              )}
              {managerControl.next_action.action === "stop" && (
                <button
                  disabled={!!busy}
                  onClick={() => void stopSetupManager()}
                >
                  Stop discovery manager
                </button>
              )}
              {managerControl.next_action.action === "retry_stop" && (
                <button
                  disabled={!!busy}
                  onClick={() => void stopSetupManager()}
                >
                  Retry Stop discovery manager
                </button>
              )}
              {managerControl.next_action.action === "waiting" && (
                <p className="warning">
                  Discovery dispatch remains held. A requested interrupt is not
                  proof that the manager process group has exited.
                </p>
              )}
              {["change", "launch"].includes(
                managerControl.next_action.action,
              ) && (
                <fieldset className="setup-step">
                  <legend>
                    {managerControl.next_action.action === "launch"
                      ? "Correct discovery manager before launch"
                      : "Replacement manager profile"}
                  </legend>
                  <p className="hint">
                    {managerControl.next_action.action === "launch"
                      ? "No discovery manager has launched. Saving a different exact profile creates a fresh immutable revision only; choose Launch manager discovery separately."
                      : "Changing this profile creates a fresh immutable discovery revision. The old manager permit and credential stay retired; the replacement launches only when you explicitly choose Launch manager discovery afterwards."}
                  </p>
                  <div className="form-grid three">
                    <label>
                      Provider<select
                        value={manager.provider}
                        onChange={(event) =>
                          setManager({
                            ...manager,
                            provider: event.target.value as Provider | "",
                          })}
                      >
                        <option value="">Choose provider</option>
                        <option value="codex">Codex</option>
                        <option value="claude">Claude</option>
                        <option value="agy">Antigravity (AGY)</option>
                      </select>
                    </label>
                    <ModelSelector
                      provider={manager.provider}
                      value={manager.model}
                      onChange={(model) => setManager({ ...manager, model })}
                      label={managerControl.next_action.action === "launch"
                        ? "Exact corrected model"
                        : "Exact replacement model"}
                      knownExactModels={knownExactModels(manager.provider)}
                    />
                    <label>
                      Reasoning effort<select
                        value={manager.effort}
                        onChange={(event) =>
                          setManager({
                            ...manager,
                            effort: event.target.value,
                          })}
                      >
                        <option value="">Choose effort</option>
                        {manager.effort && !efforts.includes(manager.effort) &&
                          (
                            <option value={manager.effort}>
                              {manager.effort}
                            </option>
                          )}
                        {efforts.map((value) => (
                          <option key={value}>{value}</option>
                        ))}
                      </select>
                    </label>
                  </div>
                  <button
                    className="primary"
                    disabled={!managerValid ||
                      (managerMatchesCurrent && !managerRestartAllowed) ||
                      !!busy}
                    title={managerMatchesCurrent && !managerRestartAllowed
                      ? "Choose a different exact provider, model, or reasoning effort"
                      : undefined}
                    onClick={() => void changeSetupManager()}
                  >
                    {managerMatchesCurrent && managerRestartAllowed
                      ? "Restart discovery manager"
                      : managerControl.next_action.action === "launch"
                      ? "Save corrected discovery manager"
                      : "Change discovery manager"}
                  </button>
                  {managerMatchesCurrent && managerRestartAllowed && (
                    <p className="hint">
                      Create a fresh discovery session with the same agent
                      settings. The previous session stays in history. Launch it
                      separately after preparing the restart.
                    </p>
                  )}
                  {managerMatchesCurrent && !managerRestartAllowed && (
                    <p className="hint">
                      Change is disabled because the replacement profile is
                      unchanged. To keep this provider, model, and effort, use
                      the available Retry or Launch manager discovery action.
                    </p>
                  )}
                </fieldset>
              )}
            </section>
          )}
          {revisionEligible && !editingRevision && (
            <button
              disabled={!!busy}
              onClick={() => {
                setEditingRevision(true);
                setActiveStage("project-settings");
              }}
            >
              Propose reviewed configuration correction
            </button>
          )}
          {activeStage === "discover" &&
            setup.state === "workspace_recovery_required" && (
            <button
              disabled={!!busy}
              onClick={() =>
                setup.probe_attempt_id ? void authorizeProbes() : void begin()}
            >
              {setup.probe_attempt_id
                ? "Retry probe workspace reservation"
                : "Retry discovery workspace reservation"}
            </button>
          )}
          {activeStage === "discover" && setup.discovery_attempt_id &&
            !setup.proposal_hash && (
            <div className="discovery-workspace">
              <section className="setup-step discovery-status-panel">
                <span className="eyebrow">Project inspection</span>
                <h5>
                  {setup.discovery_status?.status.replaceAll("_", " ") ||
                    "Ready to launch"}
                </h5>
                <p className="hint">
                  Workspace {setup.discovery_status?.workspace_state ||
                    "not reserved"}
                  {setup.discovery_status && (
                    <>
                      {" · "}
                      {setup.discovery_status.consumed_permits}/
                      {setup.discovery_status.issued_permits +
                        setup.discovery_status.consumed_permits} permit uses
                    </>
                  )}
                </p>
              </section>
              <section className="setup-step discovery-output-panel">
                <div>
                  <span className="eyebrow">Manager session</span>
                  <h5>Discovery output</h5>
                </div>
                <SetupInvocation
                  role="manager"
                  purpose="discovery"
                  attemptId={setup.discovery_attempt_id}
                  sessions={setup.sessions}
                  receipt={hasUsableManagerReceipt}
                  busy={busy}
                  onDispatch={dispatch}
                  onViewSession={onViewSession}
                  cmuxSurfaces={cmuxSurfaces}
                  recoveries={setup.recoveries || []}
                  unavailableRoles={freshUnavailableRoles}
                  exactResumeUnavailableRoles={qualificationResumeUnavailableRoles}
                  onChanged={onChanged}
                  dispatchHeld={!!managerControl?.hold}
                />
                <p className="hint">
                  View output opens this exact manager session in cmux. Native
                  prompts use the attachment lease; service approvals remain in
                  the dashboard.
                </p>
              </section>
            </div>
          )}
          {activeStage === "discover" && usableManagerReceipts.length > 0 && (
            <details className="setup-step">
              <summary>Discovery suggestion (non-authoritative)</summary>
              {discoverySuggestion
                ? (
                  <>
                    <p className="hint">
                      This retained-manager output is policy text only. Applying
                      it replaces:{" "}
                      {suggestedPolicyLabels.join(", ")}. It leaves the manager,
                      delegated roles and profiles, test coverage,
                      {managed ? "and project files" : "observability, local-exclude consent, and migration resolutions"} unchanged.
                    </p>
                    <dl>
                      {discoverySuggestion.project_name !== undefined && (
                        <>
                          <dt>Project name</dt>
                          <dd>{discoverySuggestion.project_name}</dd>
                        </>
                      )}
                      {discoverySuggestion.guidance !== undefined && (
                        <>
                          <dt>Guidance paths</dt>
                          <dd>
                            {discoverySuggestion.guidance.length
                              ? (
                                <ul>
                                  {discoverySuggestion.guidance.map((path) => (
                                    <li key={path}>
                                      <code>{path}</code>
                                    </li>
                                  ))}
                                </ul>
                              )
                              : (
                                <span className="hint">No paths suggested</span>
                              )}
                          </dd>
                        </>
                      )}
                      {discoverySuggestion.documentation !== undefined && (
                        <>
                          <dt>Documentation no-change text</dt>
                          <dd>
                            {discoverySuggestion.documentation.no_change_text}
                          </dd>
                        </>
                      )}
                      {(["focused", "broad", "cleanup"] as const).map(
                        (category) => {
                          const commands = discoverySuggestion.verification
                            ?.[category];
                          if (commands === undefined) return null;
                          return (
                            <div key={category}>
                              <dt>
                                {category[0].toUpperCase() + category.slice(1)}
                                {" "}
                                commands
                              </dt>
                              <dd>
                                {commands.length
                                  ? (
                                    <ul>
                                      {commands.map((command, index) => (
                                        <li key={`${category}:${index}`}>
                                          <code>{command}</code>
                                        </li>
                                      ))}
                                    </ul>
                                  )
                                  : (
                                    <span className="hint">
                                      No commands suggested
                                    </span>
                                  )}
                              </dd>
                            </div>
                          );
                        },
                      )}
                      {discoverySuggestion.agents_content !== undefined && (
                        <>
                          <dt>Proposed complete AGENTS.md draft</dt>
                          <dd>
                            <pre>{discoverySuggestion.agents_content}</pre>
                          </dd>
                        </>
                      )}
                    </dl>
                    <p className="hint">
                      Applying changes only this unsaved browser draft. It runs
                      no command, changes no server state, and saves, approves,
                      probes, or installs nothing.{" "}
                      {managed
                        ? "LLMRelay leaves AGENTS.md unchanged."
                        : "AGENTS.md remains subject to preservation checks, explicit save, preflight, and final installation approval."}
                    </p>
                    {showProposalEditor && (
                      <button
                        type="button"
                        disabled={!!busy}
                        onClick={applyDiscoverySuggestion}
                      >
                        Apply suggestions to draft
                      </button>
                    )}
                  </>
                )
                : (
                  <p className="hint">
                    This historical manager receipt has no usable typed setup
                    suggestion. Existing draft values are unchanged; discovery
                    is not rerun automatically.
                  </p>
                )}
            </details>
          )}
          {activeStage === "discover" && usableManagerReceipts.length > 0 &&
            showProposalEditor && (
            <div className="setup-next-action">
              <div>
                <strong>Discovery result recorded</strong>
                <span>
                  Review the suggested policy and project-specific commands in
                  the local draft. Nothing has been saved or approved.
                </span>
              </div>
              <button
                className="primary"
                onClick={() => setActiveStage("project-settings")}
              >
                Review project settings
              </button>
            </div>
          )}
          {showProposalEditor && ["project-settings", "agents", "review"]
            .includes(activeStage) &&
            (
              <fieldset className="setup-step">
                <legend>
                  {activeStage === "project-settings"
                    ? "Project settings"
                    : activeStage === "agents"
                    ? "Agent profiles"
                    : "Review and save exact changes"}
                </legend>
                {activeStage === "project-settings" && (
                  <>
                    {editingRevision && (
                      <p className="warning">
                        This creates a new immutable draft. The active
                        configuration, prior sessions, receipts, and approvals
                        remain unchanged until the corrected revision is
                        separately checked and activated.
                      </p>
                    )}
                    <h5>Host manager profile</h5>
                    <div className="form-grid three">
                      <label>
                        Provider<select
                          value={manager.provider}
                          disabled={!editingRevision}
                          onChange={(event) =>
                            setManager({
                              ...manager,
                              provider: event.target.value as Provider | "",
                            })}
                        >
                          <option value="">Choose provider</option>
                          <option value="codex">Codex</option>
                          <option value="claude">Claude</option>
                          <option value="agy">Antigravity (AGY)</option>
                        </select>
                      </label>
                      <ModelSelector
                        provider={manager.provider}
                        value={manager.model}
                        disabled={!editingRevision}
                        onChange={(model) => setManager({ ...manager, model })}
                        label="Exact model"
                        knownExactModels={knownExactModels(manager.provider)}
                      />
                      <label>
                        Reasoning effort<select
                          value={manager.effort}
                          disabled={!editingRevision}
                          onChange={(event) =>
                            setManager({
                              ...manager,
                              effort: event.target.value,
                            })}
                        >
                          <option value="">Choose effort</option>
                          {manager.effort &&
                            !efforts.includes(manager.effort) && (
                            <option value={manager.effort}>
                              {manager.effort}
                            </option>
                          )}
                          {efforts.map((value) => (
                            <option key={value}>{value}</option>
                          ))}
                        </select>
                      </label>
                    </div>
                    <div className="form-grid">
                      <label>
                        Project name<input
                          value={draft.projectName}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              projectName: event.target.value,
                            })}
                        />
                      </label>
                      <label>
                        Test coverage<select
                          value={draft.coverage}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              coverage: event.target
                                .value as SetupDraft["coverage"],
                            })}
                        >
                          <option value="">Choose explicitly</option>
                          <option value="minimal">Minimal</option>
                          <option value="moderate">Moderate</option>
                          <option value="extensive">Extensive</option>
                        </select>
                      </label>
                      <label>
                        Observability<select
                          value={draft.cmux}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              cmux: event.target.value as SetupDraft["cmux"],
                            })}
                        >
                          <option value="off">Off for app host</option>
                          <option value="auto">Auto</option>
                          <option value="on">On</option>
                        </select>
                      </label>
                    </div>
                    <label>
                      Guidance paths{" "}
                      <small>
                        {managed
                          ? "Enter one project-relative path per line. LLMRelay includes AGENTS.md if it exists."
                          : "One contained project-relative path per line. AGENTS.md is always included."}
                      </small>
                      <textarea
                        value={draft.guidance}
                        onChange={(event) =>
                          setDraft({ ...draft, guidance: event.target.value })}
                      />
                    </label>
                    <label>
                      Documentation no-change text<textarea
                        value={draft.documentation}
                        onChange={(event) =>
                          setDraft({
                            ...draft,
                            documentation: event.target.value,
                          })}
                      />
                    </label>
                    <div className="form-grid three">
                      <label>
                        Focused exact shell commands<textarea
                          value={draft.focused}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              focused: event.target.value,
                              verificationContracts: {},
                            })}
                        />
                      </label>
                      <label>
                        Broad exact shell commands<textarea
                          value={draft.broad}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              broad: event.target.value,
                              verificationContracts: {},
                            })}
                        />
                      </label>
                      <label>
                        Cleanup exact shell commands<textarea
                          value={draft.cleanup}
                          onChange={(event) =>
                            setDraft({
                              ...draft,
                              cleanup: event.target.value,
                              verificationContracts: {},
                            })}
                        />
                      </label>
                    </div>
                    <p className="hint">
                      Each line is an exact <code>/bin/sh -lc</code>{" "}
                      command. A task manager selects the applicable matrix;
                      structured argv contracts must name an absolute
                      executable, and every command still needs your approval
                      before it runs.
                    </p>
                    {setup.agents_file.error && (
                      <ErrorNotice error={setup.agents_file.error} />
                    )}
                    {managed
                      ? setup.agents_file.exists && (
                        <details>
                          <summary>AGENTS.md · read only</summary>
                          <pre>{setup.agents_file.content}</pre>
                        </details>
                      )
                      : (
                        <>
                          <label>
                            Exact approved AGENTS.md content<textarea
                              className="guidance-content"
                              value={draft.agentsContent}
                              onChange={(event) =>
                                setDraft({ ...draft, agentsContent: event.target.value })}
                            />
                          </label>
                          <label className="toggle">
                            <input
                              type="checkbox"
                              checked={draft.approveLocalExclude}
                              onChange={(event) =>
                                setDraft({ ...draft, approveLocalExclude: event.target.checked })}
                            />Approve adding exactly{" "}
                            <code>/.local/trip-explorer/</code>{" "}
                            to the repository-local Git exclude only if needed
                          </label>
                        </>
                      )}
                  </>
                )}
                {activeStage === "agents" && (
                  <>
                    <h5>Five delegated role profiles</h5>
                    <p className="hint">
                      The service supports selected Codex, Claude and AGY native
                      profiles only after live preflight. Preserved custom
                      adapters stay visible but cannot be selected when their
                      contract is unsupported.
                    </p>
                    <div className="profile-list">
                      {delegatedRoles.map((role) => {
                        const value = draft.profiles[role];
                        return (
                          <fieldset key={role}>
                            <legend>
                              {roleName(role)} · {value.authority} ·{" "}
                              {value.session}
                            </legend>
                            <div className="form-grid three">
                              <label>
                                Adapter<select
                                  value={value.adapter}
                                  onChange={(event) => {
                                    const adapter =
                                      adapterOptions[event.target.value];
                                    updateProfile(role, {
                                      ...value,
                                      adapter: event.target.value,
                                      provider: isWorkflowProvider(adapter?.provider)
                                        ? adapter.provider
                                        : "",
                                    });
                                  }}
                                >
                                  <option value="">Choose adapter</option>
                                  {Object.entries(adapterOptions).map(
                                    ([id, adapter]) => {
                                      const requiredAuthority =
                                        role === "implementer"
                                          ? "workspace_write"
                                          : "read_only";
                                      const requiredSession =
                                        role === "final_verifier"
                                          ? "fresh_session"
                                          : "resume";
                                      const supported =
                                        ["native-agent", "builtin-cli"]
                                          .includes(
                                            String(adapter.kind),
                                          ) &&
                                        isWorkflowProvider(adapter.provider) &&
                                        adapter.capabilities
                                            ?.[requiredAuthority] === true &&
                                        adapter.capabilities
                                            ?.[requiredSession] ===
                                          true;
                                      return (
                                        <option
                                          key={id}
                                          value={id}
                                          disabled={!supported}
                                        >
                                          {id} ·{" "}
                                          {String(adapter.kind || "unknown")}
                                          {supported
                                            ? ""
                                            : " · preserved, unsupported"}
                                        </option>
                                      );
                                    },
                                  )}
                                </select>
                              </label>
                              <label>
                                Provider<input
                                  readOnly
                                  value={value.provider}
                                  placeholder="from adapter"
                                />
                              </label>
                              <ModelSelector
                                provider={value.provider}
                                value={value.model}
                                onChange={(model) =>
                                  updateProfile(role, { ...value, model })}
                                label="Exact model"
                                knownExactModels={knownExactModels(
                                  value.provider,
                                )}
                              />
                              <label>
                                Reasoning effort<select
                                  value={value.effort}
                                  onChange={(event) =>
                                    updateProfile(role, {
                                      ...value,
                                      effort: event.target.value,
                                    })}
                                >
                                  <option value="">Choose effort</option>
                                  {value.effort &&
                                    !efforts.includes(value.effort) && (
                                    <option value={value.effort}>
                                      {value.effort}
                                    </option>
                                  )}
                                  {efforts.map((effort) => (
                                    <option key={effort}>{effort}</option>
                                  ))}
                                </select>
                              </label>
                              <label>
                                Service tier (unsupported)<input
                                  disabled
                                  value={value.service_tier || ""}
                                />
                                {value.service_tier && (
                                  <button
                                    type="button"
                                    onClick={() =>
                                      updateProfile(role, {
                                        ...value,
                                        service_tier: null,
                                      })}
                                  >
                                    Clear unsupported tier
                                  </button>
                                )}
                              </label>
                            </div>
                          </fieldset>
                        );
                      })}
                    </div>
                  </>
                )}
                {activeStage === "review" && (
                  <>
                    {migrationItems.length > 0 && (
                      <fieldset>
                        <legend>Existing customization preservation</legend>
                        <p className="hint">
                          Both choices install the pinned files and preserve the
                          originals they replace as backups. LLMRelay does not
                          merge custom content automatically; review and
                          reconcile any preserved original yourself.
                        </p>
                        {migrationItems.map((item) => (
                          <label key={item}>
                            <span>
                              <strong>{migrationItemDetails(item).kind}</strong>
                              {" · "}
                              <code>{migrationItemDetails(item).path}</code>
                            </span>
                            <select
                              value={draft.migrationResolutions[item] || ""}
                              onChange={(event) =>
                                setDraft({
                                  ...draft,
                                  migrationResolutions: {
                                    ...draft.migrationResolutions,
                                    [item]: event.target.value,
                                  },
                                })}
                            >
                              <option value="">Choose explicitly</option>
                              <option value="use_pinned">
                                Use pinned files here and save replaced files as
                                backups
                              </option>
                              <option value="copy_pinned_to_canonical_preserve_original">
                                Install pinned files in the standard folder and
                                preserve existing files as backups
                              </option>
                            </select>
                          </label>
                        ))}
                      </fieldset>
                    )}
                    <button
                      className="primary"
                      disabled={!proposalValue || !!proposalProblem || !!busy}
                      title={proposalProblem || undefined}
                      onClick={() => void saveDraft()}
                    >
                      {editingRevision
                        ? "Create corrected immutable revision"
                        : "Save setup proposal"}
                    </button>
                    {editingRevision && (
                      <button
                        disabled={!!busy}
                        onClick={() => {
                          clearPersistedSetupDraft(true);
                          setDraft(hydratedDraft(project, setup));
                          setManager(
                            selectedManager || {
                              provider: "",
                              model: "",
                              effort: "",
                            },
                          );
                          setEditingRevision(false);
                          setActiveStage(stageForProject(setup, trip));
                        }}
                      >
                        Cancel correction
                      </button>
                    )}
                    {proposalProblem && (
                      <div className="setup-prerequisite" role="status">
                        <div>
                          <strong>Before this proposal can be saved</strong>
                          <span>{proposalProblem}</span>
                        </div>
                        <button
                          type="button"
                          onClick={() =>
                            setActiveStage(proposalProblemStage)}
                        >
                          Go to {setupStages.find((stage) =>
                            stage.id === proposalProblemStage
                          )?.label}
                        </button>
                      </div>
                    )}
                  </>
                )}
              </fieldset>
            )}
          {activeStage === "agents" && !legacyProposal && setup.state === "draft" &&
            setup.proposal_hash && (
            <fieldset className="setup-step">
              <legend>Allow paid agent tests</legend>
              <p>
                This separate authorization launches the exact selected manager
                and five delegated profiles in the private empty fixture. Calls
                use the selected native CLI accounts and their available
                allowance. It does not authorize installation.
              </p>
              <TechnicalDetails>
                <p>Saved proposal {setup.proposal_hash}</p>
              </TechnicalDetails>
              <button
                className="primary"
                disabled={!!busy}
                onClick={() => void authorizeProbes()}
              >
                Authorize affected profile probes and exact unchanged reuse
              </button>
            </fieldset>
          )}
          {activeStage === "agents" && !legacyProposal && setup.probe_attempt_id &&
            ["probing", "preflight_complete"].includes(setup.state) && (
            <fieldset className="setup-step">
              <legend>Run and inspect live probes</legend>
              {(["manager", ...delegatedRoles] as Role[]).map((role) => (
                <SetupInvocation
                  key={role}
                  role={role}
                  purpose="probe"
                  attemptId={role === "manager" && receiptsByRole.has(role)
                    ? setup.discovery_attempt_id!
                    : setup.probe_attempt_id!}
                  sessions={setup.sessions}
                  receipt={receiptsByRole.has(role)}
                  busy={busy}
                  onDispatch={dispatch}
                  onViewSession={onViewSession}
                  cmuxSurfaces={cmuxSurfaces}
                  recoveries={setup.recoveries || []}
                  unavailableRoles={freshUnavailableRoles}
                  exactResumeUnavailableRoles={qualificationResumeUnavailableRoles}
                  onChanged={onChanged}
                />
              ))}
              <p>
                {receiptsByRole.size}/6 exact capability and adapter-bound
                receipts recorded. Retained roles report only after their exact
                session resumes; the final verifier is always fresh. Historical
                receipts without identity bindings remain visible but
                unverified.
              </p>
              {setup.probe_receipts.filter((receipt) =>
                receipt.reused_from_receipt_id
              )
                .map((receipt) => (
                  <small key={receipt.role}>
                    {roleName(receipt.role)} reuses exact unchanged proof{" "}
                    {receipt.reused_from_receipt_id}; changed profiles still
                    require this revision's explicit probe authorization.
                  </small>
                ))}
            </fieldset>
          )}
          {reviewTeam && (activeStage === "review" || activeStage === "activate") && (
            <fieldset className="setup-step">
              <legend>Activate the team</legend>
              <p>
                Use the saved settings for <strong>{project.display_name}</strong>.
                This leaves project files unchanged. Verify the team for tickets after activation.
              </p>
              {activationProblem && <p role="status">{activationProblem}</p>}
              <button className="primary" disabled={!!busy || !!activationProblem}
                onClick={() => void adopt()}>
                Activate team in LLMRelay
              </button>
              <TechnicalDetails>
                <p>Saved proposal {setup.proposal_hash}</p>
                <pre>{JSON.stringify(setup.proposal, null, 2)}</pre>
              </TechnicalDetails>
            </fieldset>
          )}
          {activeStage === "review" && !managed && allReceipts && setup.proposal_hash &&
            ["probing", "preflight_complete", "finalized"].includes(
              setup.state,
            ) && (
            <fieldset className="setup-step">
              <legend>Review the files setup will write</legend>
              <p>
                Setup writes these workflow files into{" "}
                <strong>{project.display_name}</strong> at{" "}
                <code>{project.repository_path}</code>. Nothing in the project
                changes until you approve and then choose Apply staged
                authorized installation in Activate.
              </p>
              {setup.destination_preview_error && (
                <ErrorNotice error={setup.destination_preview_error} />
              )}
              <div className="destination-list">
                {setup.destination_preview?.map((entry) => (
                  <div key={entry.relative_path}>
                    <code>{entry.relative_path}</code>
                    <small>
                      {entry.preimage_sha256
                        ? "Replaces the existing file"
                        : "New file"}
                    </small>
                  </div>
                ))}
              </div>
              {detectedKind === "compatible" &&
                  !setup.supersedes_setup_operation_id
                ? (
                  <>
                    <p className="hint">
                      The project already has a compatible installation.
                      Adopting records it as this project's workflow setup
                      without writing these files.
                    </p>
                    <button
                      className="primary"
                      disabled={!!busy || !setup.proposal}
                      onClick={() => void adopt()}
                    >
                      Adopt exact compatible installation
                    </button>
                  </>
                )
                : (
                  <>
                    {!setup.installation_source_binding_complete && (
                      <>
                        <p className="hint">
                          First prepare the final preview. It records the exact
                          content setup would write and each file's current
                          content in the project, so you can compare them below.
                          Preparing the preview does not change the project or
                          approve anything. LLMRelay prepares it only after
                          every probe session has exited.
                        </p>
                        <button
                          className="primary"
                          disabled={!!busy}
                          onClick={() => void finalizeInstall()}
                        >
                          Prepare final file preview
                        </button>
                      </>
                    )}
                    {setup.final_files.map((entry) => (
                      <details key={entry.relative_path}>
                        <summary>
                          <code>{entry.relative_path}</code> ·{" "}
                          {entry.preimage_content == null
                            ? "new file"
                            : "replaces the current file"}
                        </summary>
                        <strong>Before</strong>
                        <pre>{entry.preimage_content ?? "(file absent)"}</pre>
                        <strong>After</strong>
                        <pre>{entry.content}</pre>
                      </details>
                    ))}
                    <p className="hint">
                      {!setup.installation_source_binding_complete
                        ? "Approve installation becomes available after the final preview is prepared."
                        : "Approving authorizes installing exactly these files over exactly the current content shown as Before. If any of those files changes first, LLMRelay refuses the approval and you prepare a new preview. After approval, choose Apply staged authorized installation in Activate to write the files."}
                    </p>
                    <button
                      className="primary"
                      disabled={!setup.installation_source_binding_complete ||
                        !!busy || !setup.final_files.length}
                      onClick={() => void authorizeInstall()}
                    >
                      Approve installation
                    </button>
                  </>
                )}
              <TechnicalDetails>
                <p>
                  Proposal {setup.proposal_hash} · destination preimages{" "}
                  {setup.approved_preimages_hash ?? "not recorded"}{" "}
                  · final source set{" "}
                  {setup.final_source_set_hash || "not frozen"} ·{" "}
                  {setup.installation_source_binding_reason}
                </p>
                {[...(setup.destination_preview ?? []), ...setup.final_files]
                  .map((entry, index) => (
                    <p key={`${index}:${entry.relative_path}`}>
                      {entry.relative_path} · source {entry.source_sha256}{" "}
                      · preimage {entry.preimage_sha256 ?? "absent"}
                    </p>
                  ))}
              </TechnicalDetails>
            </fieldset>
          )}
          {activeStage === "activate" && !managed &&
            setup.state === "install_authorized" && (
            <button
              className="primary"
              disabled={!!busy}
              onClick={() => void applyInstall()}
            >
              Apply staged authorized installation
            </button>
          )}
          {activeStage === "activate" && recoverSetupApply && (!managed || recoveringFiles) && (
            <section className="setup-step">
              {recoveringFiles && <p className="warning">
                This earlier installation already started. Recovery may overwrite project files, including local skills.
              </p>}
              <p className="hint">{recoverSetupApply.reason}</p>
              <button
                disabled={!recoverSetupApply.enabled || !!busy}
                onClick={() => void recoverInstall()}
              >
                Recover the authorized apply journal
              </button>
            </section>
          )}
        </>
      )}
      {activeStage === "project-settings" && !showProposalEditor && (
        <section className="setup-step setup-stage-empty">
          <h5>
            {setup
              ? "Project settings are locked to the saved revision"
              : "Project settings follow discovery"}
          </h5>
          <p className="hint">
            {setup
              ? "The current setup operation has moved past draft editing. Start a reviewed configuration correction to change these values without altering the active revision or its approvals."
              : "Inspect the repository and complete manager discovery before reviewing the project policy draft."}
          </p>
          {!setup && (
            <button onClick={() => setActiveStage("discover")}>
              Go to Discover
            </button>
          )}
          {revisionEligible && !editingRevision && (
            <button
              onClick={() => {
                setEditingRevision(true);
                setActiveStage("project-settings");
              }}
            >
              Propose reviewed configuration correction
            </button>
          )}
        </section>
      )}
      {activeStage === "agents" && !setup && (
        <section className="setup-step setup-stage-empty">
          <h5>Agent profiles follow discovery</h5>
          <p className="hint">
            Inspect the repository and start manager discovery before choosing
            the five delegated profiles.
          </p>
          <button onClick={() => setActiveStage("discover")}>
            Go to Discover
          </button>
        </section>
      )}
      {activeStage === "review" && !setup && (
        <section className="setup-step setup-stage-empty">
          <h5>There are no proposed changes to review yet</h5>
          <p className="hint">
            Discovery creates the local draft that can be reviewed here. No
            project files change during discovery.
          </p>
          <button onClick={() => setActiveStage("discover")}>
            Go to Discover
          </button>
        </section>
      )}
      {activeStage === "activate" && !reviewTeam && trip.readiness !== "ready" &&
        !["install_authorized", "applying", "recovery_required"].includes(
          setup?.state || "",
        ) && (
        <section className="setup-step setup-stage-empty">
          <h5>Activation is not authorized yet</h5>
          <p className="hint">
            Complete the current server-backed setup stage first. Visiting this
            page does not approve probes, installation, or runtime access.
          </p>
          <button onClick={() => setActiveStage(serverStage)}>
            Return to{" "}
            {setupStages.find((stage) => stage.id === serverStage)?.label}
          </button>
        </section>
      )}
      {activeStage === "activate" && trip.configuration && (
        <ActiveConfiguration
          project={project}
          runtimeAdmission={runtimeAdmission}
        />
      )}
      {activeStage === "activate" &&
        setup?.recoveries?.filter((recovery) =>
          !runtimeAdmission?.probes.some((probe) =>
            probe.session_id === recovery.session_id
          )
        ).map((recovery) => (
          <SetupRecovery
            key={recovery.record_id}
            recovery={recovery}
            onChanged={onChanged}
          />
        ))}
      {activeStage === "activate" && trip.readiness === "ready" && (
        <fieldset className="setup-step">
          <legend>Runtime capability readiness</legend>
          <p>
            Installation is complete. Each exact selected role, model, and
            effort needs functional qualification before ordinary task work.
            All six roles may use Codex, Claude, or a mix. Setup receipts remain
            installation history and cannot grant runtime authority.
          </p>
          <p className="hint">
            New verification checks a permitted challenge read, an authenticated
            report, and same-session recall for retained roles. Implementer also
            writes an owned artifact; Final Verifier starts fresh. These checks
            do not attest OS confinement. Sandbox, read-only role, and credential
            restrictions remain configured. Approval controls still apply.
            Main checkout actors also need verification for that checkout after
            authorization in the task's Overview.
          </p>
          {setupVerifications.filter(({ selection }) =>
            qualificationResumeUnavailable(selection.compatibility)
          ).map(({ selection }) => (
            <div key={selection.role}>
              <strong>{roleName(selection.role)} runtime verification</strong>
              <CompatibilityDetails compatibility={selection.compatibility} />
            </div>
          ))}
          <p className="hint">
            Legacy denial diagnostics keep their original interpretation in
            saved history. They are not converted into functional qualification.
            Saved verification groups below may describe earlier settings;
            current task readiness is checked against its exact selected profile.
          </p>
          {(!runtimeAdmission || runtimeAdmission.state === "ready") && (
            <button
              className="primary"
              disabled={!!busy || freshUnavailableRoles.size > 0}
              onClick={() => void prepareRuntime()}
            >
              Prepare exact runtime verification
            </button>
          )}
          {runtimeAdmission && (
            <>
              {runtimeAdmissions.length > 1 && (
                <label>
                  Runtime verification group
                  <select
                    value={runtimeAdmission.id}
                    onChange={(event) =>
                      setRuntimeAdmissionId(event.target.value)}
                  >
                    {runtimeAdmissions.map((item) => (
                      <option key={item.id} value={item.id}>
                        {runtimeQualificationLabel(item)} ·{" "}
                        {item.probes.map((probe) =>
                          roleName(probe.role)
                        ).join(", ")} · {item.state.replaceAll("_", " ")} ·{" "}
                        {item.id.slice(0, 8)}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <RuntimeAdmission
                admission={runtimeAdmission}
                sessions={setup?.sessions || []}
                busy={busy}
                onAuthorize={authorizeRuntime}
                onLaunch={(role) => runtimeDispatch(runtimeAdmission.id, role)}
                onResume={(role) =>
                  runtimeDispatch(runtimeAdmission.id, role, true)}
                onPublish={(role) => publishRuntime(runtimeAdmission.id, role)}
                onCorrect={(role) => prepareRuntime(role)}
                onViewSession={onViewSession}
                cmuxSurfaces={cmuxSurfaces}
                recoveries={setup?.recoveries || []}
                unavailableRoles={freshUnavailableRoles}
                exactResumeUnavailableRoles={qualificationResumeUnavailableRoles}
                onChanged={onChanged}
              />
            </>
          )}
        </fieldset>
      )}
      {notice && (
        <p className="success" aria-live="polite">
          {notice.replaceAll("_", " ")}
        </p>
      )}
      {error && <ErrorNotice error={error} />}
    </section>
  );
}

function CmuxRouteNotice(
  { outcome, onRetry, onDiscard, discarding = false }: {
    outcome?: CmuxViewOutcome;
    onRetry?: () => void;
    onDiscard?: () => void;
    discarding?: boolean;
  },
) {
  if (!outcome) return null;
  const output = recordedOutputText(outcome);
  const presentation = cmuxSurfacePresentation(
    outcome.surface,
    outcome.state === "pending",
  );
  const retryAvailable = outcome.surface
    ? presentation.retryAvailable
    : outcome.retry_available;
  return (
    <div className={`cmux-route ${outcome.state}`} role="status">
      <strong>Terminal connection · {cmuxRouteLabel(outcome.state)}</strong>
      <p>{terminalGuidance(outcome)}</p>
      <TechnicalDetails>
        <p>{outcome.message}</p>
        {outcome.surface && (
          <p>
            route revision {outcome.surface.binding_revision} · surface{" "}
            {outcome.surface.surface_state} · attachment{" "}
            {outcome.surface.attachment_state} · desired{" "}
            {outcome.surface.desired_input_state} · actual{" "}
            {outcome.surface.actual_input_state} · control revision{" "}
            {outcome.surface.applied_revision}/{outcome.surface
              .control_revision}
          </p>
        )}
        {presentation.diagnostic && <p>{presentation.diagnostic}</p>}
      </TechnicalDetails>
      {output && <pre className="recorded-output">{output}</pre>}
      {outcome.surface && presentation.discardAvailable && onDiscard && (
        <button disabled={discarding} onClick={onDiscard}>
          {discarding
            ? "Discarding unknown reservation…"
            : "Discard unknown reservation"}
        </button>
      )}
      {retryAvailable && onRetry && (
        <button onClick={onRetry}>
          {outcome.surface ? presentation.viewLabel : "View output again"}
        </button>
      )}
    </div>
  );
}

const keyboardOutcome = (
  result: Awaited<ReturnType<typeof setCmuxKeyboardControl>>,
): CmuxViewOutcome =>
  cmuxViewOutcomeFromSurface({
    state: result.state === "retired" ? "failed" : result.state,
    message: result.message,
    retry_available: result.state !== "retired",
    surface: result.surface,
  });

const requestCmuxKeyboardControl = async (
  sessionId: string,
  surface: CmuxSessionSurface,
  action: CmuxKeyboardControlAction,
) =>
  keyboardOutcome(
    await setCmuxKeyboardControl(
      sessionId,
      surface.id,
      surface.binding_revision,
      surface.control_revision,
      action,
      operationId(),
    ),
  );

function probeDispatchWait(
  role: Role,
  attemptId: string | null | undefined,
  sessions: Array<
    { role: Role; attempt_id?: string | null; status?: string | null }
  >,
): string | undefined {
  if (!attemptId) return undefined;
  const readers: Role[] = [
    "explorer",
    "plan_reviewer",
    "code_reviewer",
    "final_verifier",
  ];
  const conflicts = sessions.filter((session) =>
    session.attempt_id === attemptId &&
    ["launch_reserved", "running", "interrupt_requested", "recovery_required"]
      .includes(session.status || "") &&
    (role === "implementer"
      ? readers.includes(session.role)
      : readers.includes(role) && session.role === "implementer")
  );
  if (!conflicts.length) return undefined;
  const roles = [...new Set(conflicts.map((session) => roleName(session.role)))]
    .join(", ");
  return `Waiting for ${roles} to stop before ${
    roleName(role)
  } can start. View the session's output to inspect it; these controls update when its stop is confirmed.`;
}
function SetupInvocation(
  {
    role,
    purpose,
    attemptId,
    sessions,
    cmuxSurfaces,
    receipt,
    busy,
    onDispatch,
    onViewSession,
    recoveries,
    unavailableRoles,
    exactResumeUnavailableRoles,
    onChanged,
    dispatchHeld = false,
  }: {
    role: Role;
    purpose: "discovery" | "probe";
    attemptId: string;
    sessions: TripSetupState["sessions"];
    cmuxSurfaces: Record<string, CmuxSessionSurface>;
    receipt: boolean;
    busy: string;
    onDispatch: (attemptId: string, role: Role, sessionId?: string) => void;
    onViewSession: (
      sessionId: string,
    ) => Promise<CmuxViewOutcome>;
    recoveries: TripSetupRecovery[];
    unavailableRoles: Set<Role>;
    exactResumeUnavailableRoles: Set<Role>;
    onChanged: () => Promise<void> | void;
    dispatchHeld?: boolean;
  },
) {
  const [sessionView, setSessionView] = useState<
    { sessionId: string; outcome: CmuxViewOutcome }
  >();
  const [discarding, setDiscarding] = useState(false);
  const discardOperation = useRef<
    | { surfaceRouteId: string; sessionId: string; operationId: string }
    | undefined
  >(undefined);
  const durableSurfaceRef = useRef<{
    sessionId?: string;
    surface?: CmuxSessionSurface;
  }>({});
  const session = [...sessions].reverse().find((item) =>
    item.attempt_id === attemptId && item.role === role
  );
  const dispatchWait = probeDispatchWait(role, attemptId, sessions);
  const viewOutcome = sessionView?.sessionId === session?.id
    ? sessionView?.outcome
    : undefined;
  const setViewOutcome = (outcome: CmuxViewOutcome) => {
    if (session) setSessionView({ sessionId: session.id, outcome });
  };
  const durableSurface = session?.cmux_surface ||
    (session ? cmuxSurfaces[session.id] : undefined);
  if (durableSurfaceRef.current.sessionId !== session?.id) {
    durableSurfaceRef.current = {
      sessionId: session?.id,
      surface: durableSurface,
    };
  } else {
    durableSurfaceRef.current.surface = cmuxNewestSurface(
      durableSurfaceRef.current.surface,
      durableSurface,
    );
  }
  const commitViewOutcome = (outcome: CmuxViewOutcome) => {
    if (durableSurfaceRef.current.sessionId !== session?.id) return outcome;
    const committed = cmuxOutcomeWithDurableSurface(
      outcome,
      durableSurfaceRef.current.surface,
    ) || outcome;
    setViewOutcome(committed);
    return committed;
  };
  const presentationOutcome = cmuxOutcomeWithDurableSurface(
    viewOutcome,
    durableSurfaceRef.current.surface,
  );
  const presentationActionability = cmuxSurfacePresentation(
    presentationOutcome?.surface,
    presentationOutcome?.state === "pending",
  );
  const recovery = recoveries.find((item) => item.session_id === session?.id);
  const contractReady = !unavailableRoles.has(role);
  const resumable = contractReady && !exactResumeUnavailableRoles.has(role) &&
    !dispatchHeld && role !== "final_verifier" &&
    session?.status === "exited" &&
    session.has_native_session && session.resume_count === 0 && !receipt;
  const retainedResumeSpent = role !== "final_verifier" &&
    !!session && session.resume_count > 0 && !receipt;
  const freshRetry = contractReady && !dispatchHeld && !receipt && !!session &&
    ["launch_failed", "exited"].includes(session.status) && !resumable;
  const keyboardControlActive = !!session?.input_control;
  const sessionStatus = !session
    ? "not launched"
    : keyboardControlActive && session.status === "running"
    ? "waiting for keyboard control release"
    : role !== "final_verifier" && session.resume_count === 0 &&
        session.readiness === "idle_candidate"
    ? session.status === "exited"
      ? "first pass complete · retained resume ready"
      : session.status === "interrupt_requested"
      ? "first pass complete · stopping for retained resume"
      : "first pass complete · verified idle"
    : `${session.status} · ${session.readiness}`;
  const viewOutput = async () => {
    if (!session) return undefined;
    setViewOutcome({
      state: "pending",
      message: "Reserving the exact persistent cmux presentation…",
      retry_available: false,
    });
    try {
      const outcome = commitViewOutcome(
        cmuxViewOutcomeFromSurface(await onViewSession(session.id)),
      );
      await onChanged();
      return outcome;
    } catch (cause) {
      const outcome: CmuxViewOutcome = {
        state: "failed",
        message: cause instanceof Error ? cause.message : String(cause),
        retry_available: true,
      };
      return commitViewOutcome(outcome);
    }
  };
  const setKeyboardControl = async (
    action: CmuxKeyboardControlAction,
    requestedSurface = presentationOutcome?.surface,
  ) => {
    if (durableSurfaceRef.current.sessionId !== session?.id) return;
    const currentSurface = cmuxNewestSurface(
      durableSurfaceRef.current.surface,
      requestedSurface,
    );
    const actionability = cmuxSurfacePresentation(currentSurface);
    if (
      !session || !currentSurface ||
      (action === "acquire"
        ? !actionability.takeAvailable
        : !actionability.releaseAvailable)
    ) return;
    try {
      commitViewOutcome(
        await requestCmuxKeyboardControl(
          session.id,
          currentSurface,
          action,
        ),
      );
      await onChanged();
    } catch (cause) {
      commitViewOutcome({
        state: "failed",
        message: cause instanceof Error ? cause.message : String(cause),
        retry_available: true,
        surface: currentSurface,
      });
    }
  };
  const takeKeyboardControl = async () => {
    const outcome = await viewOutput();
    if (
      !outcome?.surface ||
      !cmuxSurfacePresentation(outcome.surface).takeAvailable
    ) return;
    await setKeyboardControl("acquire", outcome.surface);
  };
  const discardUnknown = async () => {
    const surface = presentationOutcome?.surface;
    if (
      !session || !surface || !cmuxSurfacePresentation(surface).discardAvailable
    ) return;
    const prior = discardOperation.current;
    const retry =
      prior?.surfaceRouteId === surface.id && prior.sessionId === session.id
        ? prior
        : {
          surfaceRouteId: surface.id,
          sessionId: session.id,
          operationId: operationId(),
        };
    discardOperation.current = retry;
    setDiscarding(true);
    try {
      const result = await discardUnknownCmuxSurface(
        session.id,
        surface.id,
        retry.operationId,
      );
      discardOperation.current = undefined;
      commitViewOutcome(cmuxViewOutcomeFromSurface(result));
      await onChanged();
    } catch (cause) {
      commitViewOutcome({
        ...(presentationOutcome || {
          state: "failed" as const,
          retry_available: true,
        }),
        message: cause instanceof Error ? cause.message : String(cause),
      });
    } finally {
      setDiscarding(false);
    }
  };
  return (
    <div className="setup-invocation">
      <div>
        <strong>{roleName(role)}</strong>
        <small>
          {receipt ? "verified receipt" : sessionStatus}
        </small>
      </div>
      {session && (
        <>
          <button
            disabled={session.status === "running" &&
              !presentationActionability.viewAvailable}
            onClick={() => void viewOutput()}
          >
            {session.status === "running"
              ? presentationActionability.viewLabel
              : "View recorded output"}
          </button>
          {session.status === "running" && (
            <button
              disabled={!presentationActionability.takeAvailable}
              onClick={() => void takeKeyboardControl()}
            >
              Take control
            </button>
          )}
          {session.status === "running" &&
            presentationActionability.releaseAvailable && (
            <button onClick={() => void setKeyboardControl("release")}>
              Release control
            </button>
          )}
        </>
      )}
      <CmuxRouteNotice
        outcome={presentationOutcome}
        onRetry={() => void viewOutput()}
        onDiscard={() => void discardUnknown()}
        discarding={discarding}
      />
      {keyboardControlActive && session?.status === "running" && (
        <small className="warning input-control-hold" role="status">
          Automatic manager progress is paused while a cmux keyboard-control
          attachment owns input. Return to that pane and press Ctrl-] (or close
          it) to release control. LLMRelay will continue automatically after the
          lease ends.
        </small>
      )}
      {recovery && <SetupRecovery recovery={recovery} onChanged={onChanged} />}
      {dispatchWait && <p className="hint" role="status">{dispatchWait}</p>}
      {dispatchHeld && (
        <small className="warning">
          Discovery manager dispatch and resume are held until this replacement
          is completed or superseded.
        </small>
      )}
      {contractReady && !receipt && !session && (
        <button
          disabled={!!busy || dispatchHeld || !!dispatchWait}
          onClick={() => onDispatch(attemptId, role)}
        >
          {purpose === "discovery"
            ? "Launch manager discovery"
            : "Launch bounded probe"}
        </button>
      )}
      {resumable && !recovery && (
        <>
          <small>
            The service completed the first turn without spending this resume.
            Resume starts the retained reporting turn explicitly.
          </small>
          <button
            disabled={!!busy || !!dispatchWait}
            onClick={() => onDispatch(attemptId, role, session.id)}
          >
            Resume the stopped session
          </button>
        </>
      )}
      {freshRetry && !recovery && (
        <button
          disabled={!!busy || !!dispatchWait}
          onClick={() => onDispatch(attemptId, role)}
        >
          {purpose === "discovery"
            ? "Retry manager discovery"
            : "Launch exact-profile retry"}
        </button>
      )}
      {retainedResumeSpent && session?.status === "exited" && !recovery && (
        <small className="warning">
          The retained reporting turn has ended without a verified receipt. Its
          one resume is spent; it cannot be resumed again. Use the explicit
          setup recovery or retry path after reviewing the failure.
        </small>
      )}
      {role === "final_verifier" && session && !receipt && (
        <small>
          Fresh final invocation is never resumed. A replacement is a separate
          explicit paid retry after the failure cause is corrected.
        </small>
      )}
    </div>
  );
}

function SetupRecovery(
  { recovery, onChanged }: {
    recovery: TripSetupRecovery;
    onChanged: () => Promise<void> | void;
  },
) {
  const [evidence, setEvidence] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const retry = useRef<{ body: string; id: string } | undefined>(undefined);
  const resolve = async (decision: "confirm_quiescent" | "cancel") => {
    if (!evidence.trim() || busy) return;
    const request = {
      task_id: recovery.task_id,
      attempt_id: recovery.attempt_id,
      recovery_id: recovery.record_id,
      session_id: recovery.session_id,
      expected_version: recovery.task_version,
      decision,
      evidence,
    };
    const stable = reuseOperationIdentity(retry.current, request);
    const { id, request: stableRequest } = stable;
    retry.current = { body: JSON.stringify(stableRequest), id };
    setBusy(true);
    setError("");
    try {
      await command({
        kind: "resolve_recovery",
        operation_id: id,
        ...stableRequest,
      });
      retry.current = undefined;
      await onChanged();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="setup-recovery">
      <p className="warning">
        LLMRelay needs to check whether the earlier {roleName(recovery.role)}
        {recovery.validation_cell === "trip_runtime_probe"
          ? " verification session has stopped"
          : " setup session has stopped"}. Describe what happened below, then
        choose Check recovery and continue. LLMRelay will check the recorded
        processes before letting you continue. After the check, use the resume
        or retry action shown for this session.
      </p>
      <textarea
        aria-label={`Recovery evidence for ${recovery.role}`}
        value={evidence}
        onChange={(event) => setEvidence(event.target.value)}
      />
      <div className="button-row">
        <button
          disabled={busy || !evidence.trim()}
          onClick={() => void resolve("confirm_quiescent")}
        >
          Check recovery and continue
        </button>
        <button
          className="danger"
          disabled={busy || !evidence.trim()}
          onClick={() => void resolve("cancel")}
        >
          Verify and cancel
        </button>
      </div>
      {error && <ErrorNotice error={error} />}
    </div>
  );
}

function RuntimeAdmission(
  {
    admission,
    sessions,
    busy,
    onAuthorize,
    onLaunch,
    onResume,
    onPublish,
    onCorrect,
    onViewSession,
    cmuxSurfaces,
    recoveries,
    unavailableRoles,
    exactResumeUnavailableRoles,
    onChanged,
  }: {
    admission: RuntimeAdmissionState;
    sessions: TripSetupState["sessions"];
    busy: string;
    onAuthorize: (id: string, scopeHash: string) => void;
    onLaunch: (role: Role) => void;
    onResume: (role: Role) => void;
    onPublish: (role: Role) => void;
    onCorrect: (role: Role) => void;
    onViewSession: (
      sessionId: string,
    ) => Promise<CmuxViewOutcome>;
    cmuxSurfaces: Record<string, CmuxSessionSurface>;
    recoveries: TripSetupRecovery[];
    unavailableRoles: Set<Role>;
    exactResumeUnavailableRoles: Set<Role>;
    onChanged: () => Promise<void> | void;
  },
) {
  const [viewOutcomes, setViewOutcomes] = useState<
    Record<string, CmuxViewOutcome>
  >({});
  const [discarding, setDiscarding] = useState<Record<string, boolean>>({});
  const discardOperations = useRef<
    Record<
      string,
      { surfaceRouteId: string; sessionId: string; operationId: string }
    >
  >({});
  const durableSurfaceRefs = useRef<Record<string, CmuxSessionSurface>>({});
  const durableSurfaceForSession = (sessionId: string) => {
    const probe = admission.probes.find((item) =>
      item.session_id === sessionId
    );
    const latest = cmuxNewestSurface(
      durableSurfaceRefs.current[sessionId],
      probe?.cmux_surface || cmuxSurfaces[sessionId],
    );
    if (latest) durableSurfaceRefs.current[sessionId] = latest;
    return latest;
  };
  const commitViewOutcome = (sessionId: string, outcome: CmuxViewOutcome) => {
    const committed = cmuxOutcomeWithDurableSurface(
      outcome,
      durableSurfaceForSession(sessionId),
    ) || outcome;
    setViewOutcomes((current) => ({ ...current, [sessionId]: committed }));
    return committed;
  };
  const presentationOutcomeForSession = (sessionId: string) =>
    cmuxOutcomeWithDurableSurface(
      viewOutcomes[sessionId],
      durableSurfaceForSession(sessionId),
    );
  const viewOutput = async (sessionId: string) => {
    setViewOutcomes((current) => ({
      ...current,
      [sessionId]: {
        state: "pending",
        message: "Reserving the exact persistent cmux presentation…",
        retry_available: false,
      },
    }));
    try {
      const outcome = commitViewOutcome(
        sessionId,
        cmuxViewOutcomeFromSurface(await onViewSession(sessionId)),
      );
      await onChanged();
      return outcome;
    } catch (cause) {
      const outcome: CmuxViewOutcome = {
        state: "failed",
        message: cause instanceof Error ? cause.message : String(cause),
        retry_available: true,
      };
      return commitViewOutcome(sessionId, outcome);
    }
  };
  const setKeyboardControl = async (
    sessionId: string,
    surface: CmuxSessionSurface,
    action: CmuxKeyboardControlAction,
  ) => {
    const currentSurface = cmuxNewestSurface(
      durableSurfaceForSession(sessionId),
      surface,
    ) || surface;
    const actionability = cmuxSurfacePresentation(currentSurface);
    if (
      action === "acquire"
        ? !actionability.takeAvailable
        : !actionability.releaseAvailable
    ) return;
    try {
      commitViewOutcome(
        sessionId,
        await requestCmuxKeyboardControl(sessionId, currentSurface, action),
      );
      await onChanged();
    } catch (cause) {
      commitViewOutcome(
        sessionId,
        cmuxViewOutcomeFromSurface({
          state: "failed",
          message: cause instanceof Error ? cause.message : String(cause),
          retry_available: true,
          surface: currentSurface,
        }),
      );
    }
  };
  const takeKeyboardControl = async (sessionId: string) => {
    const outcome = await viewOutput(sessionId);
    if (
      !outcome?.surface ||
      !cmuxSurfacePresentation(outcome.surface).takeAvailable
    ) return;
    await setKeyboardControl(sessionId, outcome.surface, "acquire");
  };
  const discardUnknown = async (sessionId: string) => {
    const outcome = presentationOutcomeForSession(sessionId);
    const surface = outcome?.surface;
    if (!surface || !cmuxSurfacePresentation(surface).discardAvailable) return;
    const prior = discardOperations.current[sessionId];
    const retry =
      prior?.surfaceRouteId === surface.id && prior.sessionId === sessionId
        ? prior
        : { surfaceRouteId: surface.id, sessionId, operationId: operationId() };
    discardOperations.current[sessionId] = retry;
    setDiscarding((current) => ({ ...current, [sessionId]: true }));
    try {
      const result = await discardUnknownCmuxSurface(
        sessionId,
        surface.id,
        retry.operationId,
      );
      delete discardOperations.current[sessionId];
      commitViewOutcome(sessionId, cmuxViewOutcomeFromSurface(result));
      await onChanged();
    } catch (cause) {
      if (outcome) {
        commitViewOutcome(sessionId, {
          ...outcome,
          message: cause instanceof Error ? cause.message : String(cause),
        });
      }
    } finally {
      setDiscarding((current) => ({ ...current, [sessionId]: false }));
    }
  };
  return (
    <div className="runtime-admission">
      <p>
        <strong>{runtimeQualificationLabel(admission)}</strong>
        <br />
        Recorded group state:{" "}
        <strong>{admission.state.replaceAll("_", " ")}</strong>{" "}
        · fresh calls before launch:{" "}
        <strong>{admission.fresh_call_count}</strong>
        <br />Scope <code>{admission.scope_hash}</code>
      </p>
      {admission.state === "pending_approval" && (
        <button
          className="primary"
          disabled={!!busy}
          onClick={() => onAuthorize(admission.id, admission.scope_hash)}
        >
          Approve {admission.fresh_call_count} scoped fresh runtime calls
        </button>
      )}
      {admission.failure_reason && (
        <ErrorNotice error={admission.failure_reason} />
      )}
      <div className="profile-list">
        {admission.probes.map((probe) => {
          const recovery = recoveries.find((item) =>
            item.session_id === probe.session_id &&
            item.runtime_admission_id === admission.id
          );
          const contractReady = !unavailableRoles.has(probe.role);
          const retainedResume = contractReady &&
            !exactResumeUnavailableRoles.has(probe.role) &&
            probe.role !== "final_verifier" &&
            probe.session_status === "exited" && probe.has_native_session &&
            probe.state === "running";
          const publish = probe.state === "evidence_recorded" &&
            probe.session_status === "exited";
          const launch = contractReady && probe.state === "authorized";
          const dispatchWait = probeDispatchWait(
            probe.role,
            probe.attempt_id,
            sessions,
          );
          const cmuxOutcome = probe.session_id
            ? presentationOutcomeForSession(probe.session_id)
            : undefined;
          const cmuxPresentation = cmuxSurfacePresentation(
            cmuxOutcome?.surface,
            cmuxOutcome?.state === "pending",
          );
          const cmuxSurface = cmuxOutcome?.surface;
          return (
            <div key={probe.role}>
              <strong>{roleName(probe.role)}</strong>
              <small>
                {qualificationContractLabel(probe.qualification_contract)}
              </small>
              <small>
                {probe.profile.provider} · {probe.profile.model} · {probe
                  .profile.effort} · {probe.state.replaceAll("_", " ")}
                {probe.session_status
                  ? ` · ${probe.session_status} · ${
                    probe.readiness || "unknown trust"
                  }`
                  : ""}
              </small>
              <small>
                adapter {probe.adapter} · capability{" "}
                <code>{probe.capability_key.slice(0, 12)}</code>
              </small>
              {probe.failure_reason && (
                <ErrorNotice
                  error={probe.failure_reason ===
                        "ordinary runtime probe reported an observed failure" &&
                      probe.failure_category === "observation_unavailable"
                    ? `${probe.failure_reason}\nFailure category: ${probe.failure_category}`
                    : probe.failure_reason}
                />
              )}
              {probe.session_id && (
                <>
                  <button
                    disabled={probe.session_status === "running" &&
                      !cmuxPresentation.viewAvailable}
                    onClick={() => void viewOutput(probe.session_id!)}
                  >
                    {probe.session_status === "running"
                      ? cmuxPresentation.viewLabel
                      : "View recorded output"}
                  </button>
                  {probe.session_status === "running" && (
                    <button
                      disabled={!cmuxPresentation.takeAvailable}
                      onClick={() =>
                        void takeKeyboardControl(probe.session_id!)}
                    >
                      Take control
                    </button>
                  )}
                  {probe.session_status === "running" &&
                    cmuxSurface && cmuxPresentation.releaseAvailable && (
                    <button
                      onClick={() =>
                        void setKeyboardControl(
                          probe.session_id!,
                          cmuxSurface,
                          "release",
                        )}
                    >
                      Release control
                    </button>
                  )}
                </>
              )}
              {probe.session_id && (
                <CmuxRouteNotice
                  outcome={cmuxOutcome}
                  onRetry={() => void viewOutput(probe.session_id!)}
                  onDiscard={() => void discardUnknown(probe.session_id!)}
                  discarding={discarding[probe.session_id]}
                />
              )}
              {recovery && (
                <SetupRecovery recovery={recovery} onChanged={onChanged} />
              )}
              {dispatchWait && (
                <p className="hint" role="status">{dispatchWait}</p>
              )}
              {launch && (
                <button
                  disabled={!!busy || !!dispatchWait}
                  onClick={() => onLaunch(probe.role)}
                >
                  Launch bounded probe
                </button>
              )}
              {retainedResume && !recovery && (
                <button
                  disabled={!!busy || !!dispatchWait}
                  onClick={() => onResume(probe.role)}
                >
                  Resume same native session
                </button>
              )}
              {publish && (
                <button
                  className="primary"
                  disabled={!!busy}
                  onClick={() => onPublish(probe.role)}
                >
                  Publish exact ordinary proof
                </button>
              )}
              {contractReady && ["failed", "stale"].includes(probe.state) && (
                <button
                  className="primary"
                  disabled={!!busy}
                  onClick={() => onCorrect(probe.role)}
                >
                  Prepare a new verification
                </button>
              )}
              {probe.role === "final_verifier" && probe.session_id &&
                !["current", "published"].includes(probe.state) && (
                <small>
                  Fresh-only: this session is never resumed. A new call requires
                  a separate explicit corrected retry.
                </small>
              )}
            </div>
          );
        })}
      </div>
      <p className="hint">
        Authorization covers only these displayed disposable-fixture probes. It
        grants no installation, implementation, acceptance, retry, task launch,
        or blanket agent permission.
      </p>
    </div>
  );
}

function ActiveConfiguration(
  { project, runtimeAdmission }: {
    project: Project;
    runtimeAdmission?: RuntimeAdmissionState;
  },
) {
  const configuration = project.trip!.configuration!;
  const config = configuration.config;
  const verification = config.verification || configuration.verification;
  const projectRoles = isRecord(project.settings.roles)
    ? project.settings.roles
    : {};
  const profiles = config.profiles || {};
  const roleProfiles = config.roles || {};
  const currentRuntimeProofs =
    runtimeAdmission?.probes.filter((probe) =>
      ["current", "published"].includes(probe.state)
    ).length || 0;
  return (
    <section className="active-configuration">
      <header>
        <div>
          <span className="eyebrow">Current configuration</span>
          <h5>Project setup is activated</h5>
        </div>
        <span className="badge supported">Installed</span>
      </header>
      <div className="configuration-cards">
        <article>
          <small>Configuration</small>
          <strong>Revision {configuration.revision}</strong>
          <span>
            {configuration.preflight.receipt_count} preflight receipts
          </span>
        </article>
        <article>
          <small>Selected runtime verification</small>
          <strong>
            {runtimeAdmission
              ? runtimeAdmission.state.replaceAll("_", " ")
              : "Not verified"}
          </strong>
          <span>
            {runtimeAdmission
              ? `${currentRuntimeProofs}/${runtimeAdmission.probes.length} current proofs in this verification`
              : "Installation does not grant runtime authority"}
          </span>
          {runtimeAdmission && (
            <span>
              Covers{" "}
              {runtimeAdmission.probes.map((probe) => roleName(probe.role))
                .join(", ") || "no roles"}.{" "}
              This is not a readiness count for all project roles.
            </span>
          )}
        </article>
        <article>
          <small>Agent profiles</small>
          <strong>{Object.keys(roleProfiles).length + 1} configured</strong>
          <span>Host manager plus delegated roles</span>
        </article>
      </div>
      <details>
        <summary>View exact activated configuration</summary>
        <p>
          <strong>Guidance:</strong>{" "}
          {(config.guidance || []).join(" · ") || "None"}
        </p>
        <p>
          <strong>Coverage:</strong>{" "}
          {config.testing?.coverage || "Not recorded"} ·{" "}
          <strong>Observability:</strong>{" "}
          {String(config.observability?.cmux || "not recorded")} ·{" "}
          <strong>Preflight receipts:</strong>{" "}
          {configuration.preflight.receipt_count}
        </p>
        <p>
          <strong>Documentation:</strong>{" "}
          {String(config.documentation?.no_change_text || "")}
        </p>
        <div className="profile-list">
          <div>
            <strong>Host manager</strong>
            <small>
              {isRecord(projectRoles.manager)
                ? `${String(projectRoles.manager.provider)} · ${
                  String(projectRoles.manager.model)
                } · ${String(projectRoles.manager.effort)}`
                : "Not recorded"}
            </small>
          </div>
          {delegatedRoles.map((role) => {
            const profileId = roleProfiles[role]?.profile;
            const profile = profileId ? profiles[profileId] : undefined;
            return (
              <div key={role}>
                <strong>{roleName(role)}</strong>
                <small>
                  {profile
                    ? `${profile.provider} · ${profile.model} · ${profile.effort} · ${profile.authority} · ${profile.session} · adapter ${profile.adapter}`
                    : "Not recorded"}
                </small>
              </div>
            );
          })}
        </div>
        <p>
          <strong>Adapters:</strong>{" "}
          {Object.keys(configuration.adapters.adapters || {}).join(" · ") ||
            "None"}
        </p>
        <div className="form-grid three">
          <div>
            <strong>Focused</strong>
            <pre>{(verification?.focused || []).join("\n") || "None"}</pre>
          </div>
          <div>
            <strong>Broad</strong>
            <pre>{(verification?.broad || []).join("\n") || "None"}</pre>
          </div>
          <div>
            <strong>Cleanup</strong>
            <pre>{(verification?.cleanup || []).join("\n") || "None"}</pre>
          </div>
        </div>
        <p>
          <code>{configuration.configuration_hash}</code>
        </p>
      </details>
    </section>
  );
}
