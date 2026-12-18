import { isWorkflowProvider } from "./types";
import type {
  AgyInstallation,
  GeminiQuota,
  GeminiQuotaWindow,
  DesktopActivation,
  DesktopTarget,
  DiagnosticsRuntimeBinding,
  AppState,
  CapabilityRecordFunctionalProofOperation,
  CmuxKeyboardControlAction,
  CmuxKeyboardControlOutcome,
  CmuxViewOutcome,
  Command,
  CompatibilityUpdateStatus,
  HistorySelection,
  HistoricalSource,
  HistoricalSourceKey,
  HistorySearchFilters,
  HistorySearchPage,
  ModelCatalog,
  Operation,
  ProtocolDescriptor,
  Provider,
  ProviderValidationPreview,
  ProviderValidationSelection,
  RestartPreview,
  WorkflowCommand,
  WorkflowCommandResult,
  RolePreparation,
  StateCursor,
  StateWaitResult,
  TaskContent,
  UsageComparisonFilters,
  UsageComparisonPage,
  WorkflowComparisonQuery,
  WorkflowComparisonPage,
  ComparisonEvidenceQuery,
  ComparisonEvidencePage,
  GuidanceReauthorizationPreview,
  KnowledgeCommand,
  KnowledgeCommandResult,
} from "./types";
import { ROLES } from "./types";
import type {
  ConversationMutation,
  ConversationMutationResult,
  ConversationRead,
} from "./types";

import {
  field,
  decisionIsCurrent,
  cursorIsCanonical,
  hasStrings,
  hasNullableString,
  compatibilityIsCurrent,
  attentionItemIsCurrent,
  taskActionsAreCurrent,
  providerValidationPreviewIsCurrent,
  providerValidationBatchIsCurrent,
  providerValidationStartOutcomeIsFor,
  taskWorkflowIsCurrent,
  workflowExecutionIsCurrent,
  sessionGenerationIsCurrent,
  workflowCommandResultIsCurrent,
  providerValidationStateIsCurrent,
  taskContentRecordIsCurrent,
  currentInputIsCurrent,
  guidanceComparisonIsCurrent,
  guidanceApprovalResultMatches,
  projectSetupResultMatches,
  projectSetupLaunchMatches,
  conversationProfileIsCurrent,
  conversationMutationIsCurrent,
  conversationReadIsCurrent,
  transcriptPageIsCurrent,
  historyPaneOutcomeIsCurrent,
  historyPaneViewsAreCurrent,
  historyExportTextIsCurrent,
  comparisonRecipeAttributionIsCurrent,
  utf8Bytes,
  scheduleOutcomes,
  nonnegativeInteger,
  scheduleExecutionCommandIsCurrent,
  scheduleCommandResultMatches,
  scheduleOccurrenceIsCurrent,
  scheduleExecutionStateIsCurrent,
  knowledgeSelectionIsCurrent,
  knowledgeCommandIsCurrent,
} from "./apiValidation";
import type { ConversationReadResults } from "./apiValidation";
export {
  conversationMutationIsCurrent,
  utf8Bytes,
  scheduleLimitsAreCurrent,
  schedulePreviewRequestIsCurrent,
  scheduleStopBindingIsCurrent,
  scheduleStopIntentIsCurrent,
  scheduleExecutionCommandIsCurrent,
  knowledgeSelectionIsCurrent,
  knowledgeCommandIsCurrent,
} from "./apiValidation";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly operationId?: string,
    readonly ambiguous = false,
    readonly terminalRefusal = false,
    readonly instanceSwitched = false,
  ) {
    super(message);
  }
}
export function isInstanceSwitchRefusal(cause: unknown): boolean {
  return cause instanceof ApiError && cause.instanceSwitched;
}

export class ProtocolError extends Error {
  constructor(message: string, readonly reason: string) {
    super(message);
  }
}
const PROTOCOL_GENERATION = 1;
const PROTOCOL_FEATURE = "http_operational_v1";
const HISTORY_VIEW_FEATURE = "history_view_v1";
const PROVIDER_VALIDATION_FEATURE = "provider_validation_v1";
const MULTI_WORKFLOW_FEATURE = "multi_workflow_v1";
const PROTOCOL_GUIDANCE =
  "Reload the dashboard or use a CLI built for this service version. Do not restart the service automatically.";
const INSTANCE_SWITCH_MESSAGE =
  "The local service instance changed before this action was sent. Refresh and try again.";
const API_TOKEN_KEY = "llmrelay.api_token";
const SESSION_TOKEN_PREFIX = API_TOKEN_KEY + ".";
const SESSION_TOKEN_LIMIT = 8;
const SESSION_COOKIE_PREFIX = "llmrelay_sid_";
const SESSION_COOKIE_ID_HEADER = "X-LLMRelay-Session-Cookie-Id";
type SessionRecord =
  | { api_token: string; cookie_name: string; session_id: string }
  | { api_token: string; cookie_name?: undefined; session_id?: undefined };
let memorySession: SessionRecord | undefined;
let serverCookieName: string | undefined;
let instanceEpoch = 0;
let pendingRefreshEpoch: number | undefined;
let failedSessionWrite: { snapshot: string | null; wasReadable: boolean } | undefined;
let negotiated: ProtocolDescriptor | undefined;
let negotiating: Promise<ProtocolDescriptor> | undefined;
let negotiationEpoch = 0;
let observedIncarnation: string | undefined;

const nonEmptyString = (value: unknown): value is string =>
  typeof value === "string" && value.trim().length > 0;
const isSessionCookieName = (value: unknown): value is string =>
  typeof value === "string" && value.startsWith(SESSION_COOKIE_PREFIX) &&
  value.length > SESSION_COOKIE_PREFIX.length;
const isSessionToken = (value: unknown): value is string =>
  typeof value === "string" && /^[0-9a-f]{64}$/i.test(value);

function readSessionCookies(): [name: string, value: string][] | null {
  try {
    return document.cookie.split(";").flatMap<[string, string]>((entry) => {
      const cookie = entry.trim();
      const equals = cookie.indexOf("=");
      if (equals < 0) return [];
      return [[cookie.slice(0, equals).trim(), cookie.slice(equals + 1)]];
    });
  } catch {
    return null;
  }
}

function sessionCookies(): [name: string, value: string][] {
  return readSessionCookies() ?? [];
}

function readCookie(name: string): string | null {
  return sessionCookies().find(([cookieName]) => cookieName === name)?.[1] ?? null;
}

function hasSessionCookie(): boolean {
  return sessionCookies().some(([name]) => name.startsWith(SESSION_COOKIE_PREFIX));
}

function activeSessionCookieIds(): Set<string> | null {
  const cookies = readSessionCookies();
  if (cookies === null) return null;
  return new Set(cookies
    .filter(([name, sid]) => isSessionCookieName(name) && nonEmptyString(sid))
    .map(([, sid]) => sid));
}

function safeGetItem(key: string): string | null | undefined {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return undefined;
  }
}

function parseStoredSession(raw: string | null | undefined): SessionRecord | undefined {
  if (!nonEmptyString(raw)) return undefined;
  const first = raw.trimStart()[0];
  if (first === "[" || first === '"') return undefined;
  if (first !== "{") return { api_token: raw };
  try {
    const value: unknown = JSON.parse(raw);
    const cookie_name = field(value, "cookie_name");
    const session_id = field(value, "session_id");
    const api_token = field(value, "api_token");
    if (isSessionCookieName(cookie_name) && nonEmptyString(session_id) && isSessionToken(api_token)) {
      return { cookie_name, session_id, api_token };
    }
  } catch {
    // Malformed structured data is never a legacy token.
  }
}

function matchesSessionCookie(
  session: SessionRecord | undefined,
  name: string | undefined,
  sid: string,
): session is SessionRecord {
  return session !== undefined && session.cookie_name === name && session.session_id === sid;
}

function storedSessionForCookie(
  name: string,
  sid: string,
  pointer: SessionRecord | undefined,
  excludeToken?: string | null,
): SessionRecord | undefined {
  const token = safeGetItem(SESSION_TOKEN_PREFIX + sid);
  if (isSessionToken(token) && token !== excludeToken) {
    return { cookie_name: name, session_id: sid, api_token: token };
  }
  if (matchesSessionCookie(pointer, name, sid) && pointer.api_token !== excludeToken) return pointer;
}

function rememberSession(session: SessionRecord): void {
  memorySession = session;
  serverCookieName = session.cookie_name;
  failedSessionWrite = undefined;
}

function readSessionToken(): string | null {
  const raw = safeGetItem(API_TOKEN_KEY);
  const storedPointer = parseStoredSession(raw);
  const activeCookieName = serverCookieName ?? memorySession?.cookie_name ?? storedPointer?.cookie_name;
  if (activeCookieName) {
    const activeSid = readCookie(activeCookieName);
    if (activeSid === null) {
      return memorySession?.cookie_name === activeCookieName && isSessionToken(memorySession.api_token)
        ? memorySession.api_token
        : null;
    }
    const stored = storedSessionForCookie(activeCookieName, activeSid, storedPointer);
    if (stored) {
      if (!matchesSessionCookie(memorySession, activeCookieName, activeSid)) rememberSession(stored);
      return stored.api_token;
    }
    return matchesSessionCookie(memorySession, activeCookieName, activeSid) && isSessionToken(memorySession.api_token)
      ? memorySession.api_token
      : null;
  }

  if (hasSessionCookie()) return null;
  if (memorySession && failedSessionWrite) {
    if (!storedPointer || !failedSessionWrite.wasReadable || raw === failedSessionWrite.snapshot) {
      return memorySession.api_token;
    }
    rememberSession(storedPointer);
  }
  return storedPointer?.api_token ?? memorySession?.api_token ?? null;
}

function adoptAdvertisedSession(
  response: Response,
  sentToken: string | null,
  fetchEpoch: number,
): { token: string; switchedInstance: boolean } | null {
  if (fetchEpoch !== instanceEpoch) return null;
  const advertised = response.headers.get(SESSION_COOKIE_ID_HEADER)?.trim();
  if (!isSessionCookieName(advertised)) return null;
  const previousCookieName = serverCookieName ?? memorySession?.cookie_name;
  const switchedInstance = previousCookieName !== undefined && previousCookieName !== advertised;
  serverCookieName = advertised;
  if (switchedInstance) {
    instanceEpoch += 1;
    pendingRefreshEpoch = instanceEpoch;
    invalidateNegotiation();
  }
  const activeSid = readCookie(advertised);
  if (activeSid === null) {
    return memorySession?.cookie_name === advertised && isSessionToken(memorySession.api_token) &&
        memorySession.api_token !== sentToken
      ? { token: memorySession.api_token, switchedInstance }
      : null;
  }
  const pointer = parseStoredSession(safeGetItem(API_TOKEN_KEY));
  const candidate = storedSessionForCookie(advertised, activeSid, pointer, sentToken) ??
    (matchesSessionCookie(memorySession, advertised, activeSid) && isSessionToken(memorySession.api_token) &&
        memorySession.api_token !== sentToken
      ? memorySession
      : undefined);
  if (!candidate) return null;
  rememberSession(candidate);
  return { token: candidate.api_token, switchedInstance };
}

function pruneSessionTokens(storage: Storage, publishedSid: string): void {
  try {
    const keys = Array.from({ length: storage.length }, (_, index) => storage.key(index))
      .filter((key): key is string => key !== null && key.startsWith(SESSION_TOKEN_PREFIX));
    let excess = keys.length - SESSION_TOKEN_LIMIT;
    for (const key of keys) {
      if (excess <= 0) break;
      const sid = key.slice(SESSION_TOKEN_PREFIX.length);
      const activeSids = activeSessionCookieIds();
      if (activeSids === null) break;
      if (sid === publishedSid || activeSids.has(sid)) continue;
      storage.removeItem(key);
      excess--;
    }
  } catch {
    // Pruning is best effort when storage becomes unavailable.
  }
}

function publishSession(session: SessionRecord): void {
  if (session.cookie_name) {
    const activeSid = readCookie(session.cookie_name);
    if (activeSid !== session.session_id) {
      const memoryCookieName = memorySession?.cookie_name;
      if (memoryCookieName && readCookie(memoryCookieName) === memorySession?.session_id) return;
      if (activeSid === null) {
        rememberSession(session);
      } else {
        const pointer = parseStoredSession(safeGetItem(API_TOKEN_KEY));
        const active = storedSessionForCookie(session.cookie_name, activeSid, pointer);
        if (active) rememberSession(active);
      }
      return;
    }
  } else if (hasSessionCookie()) {
    return;
  }
  rememberSession(session);
  try {
    const storage = window.localStorage;
    if (session.cookie_name) {
      storage.setItem(SESSION_TOKEN_PREFIX + session.session_id, session.api_token);
      pruneSessionTokens(storage, session.session_id);
      // A concurrent tab can replace the tag while the per-session token is written.
      if (readCookie(session.cookie_name) !== session.session_id) return;
      storage.setItem(API_TOKEN_KEY, JSON.stringify(session));
    } else {
      storage.setItem(API_TOKEN_KEY, session.api_token);
    }
  } catch {
    const snapshot = safeGetItem(API_TOKEN_KEY);
    failedSessionWrite = { snapshot: snapshot ?? null, wasReadable: snapshot !== undefined };
  }
}

function setSessionHeader(headers: Headers): string | null {
  const token = readSessionToken();
  if (token) headers.set("X-LLMRelay-Session", token);
  return token;
}

function invalidateNegotiation(): void {
  negotiationEpoch += 1;
  negotiated = undefined;
  negotiating = undefined;
}

function protocolDescriptor(value: unknown): ProtocolDescriptor {
  const candidate = value as Partial<ProtocolDescriptor> | null;
  if (
    !candidate || typeof candidate !== "object" ||
    candidate.generation !== PROTOCOL_GENERATION ||
    typeof candidate.server_version !== "string" || !candidate.server_version ||
    typeof candidate.instance_id !== "string" || !candidate.instance_id ||
    !Array.isArray(candidate.supported_features) ||
    !candidate.supported_features.every((feature) =>
      typeof feature === "string"
    ) ||
    !candidate.supported_features.includes(PROTOCOL_FEATURE)
  ) {
    throw new ProtocolError(
      `Incompatible service protocol. ${PROTOCOL_GUIDANCE}`,
      "incompatible_generation",
    );
  }
  return candidate as ProtocolDescriptor;
}

const abortError = () => new DOMException("The request was aborted.", "AbortError");

function waitForProtocol(flight: Promise<ProtocolDescriptor>, signal?: AbortSignal): Promise<ProtocolDescriptor> {
  if (!signal) return flight;
  if (signal.aborted) return Promise.reject(abortError());
  return new Promise((resolve, reject) => {
    const abort = () => {
      signal.removeEventListener("abort", abort);
      reject(abortError());
    };
    signal.addEventListener("abort", abort, { once: true });
    void flight.then((descriptor) => {
      signal.removeEventListener("abort", abort);
      resolve(descriptor);
    }, (cause: unknown) => {
      signal.removeEventListener("abort", abort);
      reject(cause);
    });
  });
}

async function negotiate(signal?: AbortSignal): Promise<ProtocolDescriptor> {
  for (;;) {
    if (signal?.aborted) throw abortError();
    if (negotiated) return negotiated;
    let epoch = negotiationEpoch;
    if (!negotiating) {
      const flight = (async () => {
        const headers = new Headers();
        const sentToken = setSessionHeader(headers);
        const request: RequestInit = {
          credentials: "same-origin",
          headers,
          signal: AbortSignal.timeout(READ_TIMEOUT_MS),
        };
        const fetchEpoch = instanceEpoch;
        let response = await fetch("/api/protocol", request);
        if (response.status === 401) {
          const currentFlight = epoch === negotiationEpoch ? negotiating : undefined;
          const recovered = adoptAdvertisedSession(response, sentToken, fetchEpoch);
          if (recovered) {
            if (currentFlight && recovered.switchedInstance) {
              // Keep the replacement discovery shared after invalidating the old epoch.
              epoch = negotiationEpoch;
              negotiating = currentFlight;
            }
            headers.set("X-LLMRelay-Session", recovered.token);
            response = await fetch("/api/protocol", request);
          }
        }
        if (!response.ok) {
          if (response.status === 401 || response.status === 403) {
            throw new ApiError("browser session required", response.status);
          }
          throw new ProtocolError(
            `Protocol discovery failed. ${PROTOCOL_GUIDANCE}`,
            "malformed",
          );
        }
        let wire: unknown;
        try {
          wire = await response.json();
        } catch {
          throw new ProtocolError(
            `Invalid protocol descriptor. ${PROTOCOL_GUIDANCE}`,
            "malformed",
          );
        }
        const descriptor = protocolDescriptor(wire);
        if (epoch === negotiationEpoch) {
          if (pendingRefreshEpoch === undefined && observedIncarnation && descriptor.instance_id !== observedIncarnation) {
            // A state read can predate a replacement service. Retry discovery once
            // without treating that older observation as current authority.
            observedIncarnation = undefined;
            invalidateNegotiation();
          } else {
            negotiated = descriptor;
          }
        }
        return descriptor;
      })();
      negotiating = flight;
      void flight.finally(() => {
        if (negotiating === flight) negotiating = undefined;
      }).catch(() => {});
    }
    await waitForProtocol(negotiating, signal);
    if (signal?.aborted) throw abortError();
    if (epoch === negotiationEpoch && negotiated) return negotiated;
  }
}

function observeIncarnation(instanceId: string, responseEpoch: number, hasSnapshot: boolean): void {
  if (responseEpoch !== instanceEpoch) return;
  if (observedIncarnation !== instanceId ||
    (negotiated && negotiated.instance_id !== instanceId)) {
    invalidateNegotiation();
  }
  observedIncarnation = instanceId;
  if (hasSnapshot && pendingRefreshEpoch === instanceEpoch) pendingRefreshEpoch = undefined;
}

const wireGeneration = (value: unknown): value is number =>
  Number.isSafeInteger(value) && typeof value === "number" &&
  value >= 0 && value <= 0xffff_ffff;

function protocolRefusal(value: unknown): ProtocolError | undefined {
  const record = value as { protocol_error?: unknown } | null;
  const detail = record && typeof record === "object"
    ? record.protocol_error as Record<string, unknown> | null
    : null;
  if (!detail || typeof detail !== "object" || Array.isArray(detail)) return;
  const reasons = [
    "missing",
    "malformed",
    "incompatible_generation",
    "missing_required_feature",
    "wrong_client_kind",
  ];
  if (
    typeof detail.reason !== "string" || !reasons.includes(detail.reason) ||
    !wireGeneration(detail.expected_generation) ||
    typeof detail.guidance !== "string" || !detail.guidance ||
    !(detail.observed_generation === null ||
      wireGeneration(detail.observed_generation))
  ) return;
  return new ProtocolError(detail.guidance, detail.reason);
}
export const READ_TIMEOUT_MS = 8_000;
// Allow sequential, bounded CLI version, sign-in and usage commands to finish.
const PROVIDER_INSPECTION_TIMEOUT_MS = 40_000;
export const MUTATION_TIMEOUT_MS = 15_000;
export const transportTimeouts = {
  read: READ_TIMEOUT_MS,
  mutation: MUTATION_TIMEOUT_MS,
};
export function captureMutationEpoch(operationId?: string): number {
  assertMutationEpoch(instanceEpoch, operationId);
  return instanceEpoch;
}

export function assertMutationEpoch(expectedEpoch: number, operationId?: string): void {
  if (pendingRefreshEpoch !== undefined || instanceEpoch !== expectedEpoch) {
    throw new ApiError(INSTANCE_SWITCH_MESSAGE, 401, operationId, false, false, true);
  }
}

type RequestKind = "read" | "mutation";

async function json<T>(
  path: string,
  init?: RequestInit,
  timeoutMs?: number,
  features?: readonly string[],
  checkedOperationId?: string,
  mutationEpoch?: number,
  kind: RequestKind = "read",
): Promise<T> {
  return (await jsonWithEpoch<T>(path, init, timeoutMs, features, checkedOperationId, mutationEpoch, kind)).value;
}

async function jsonWithEpoch<T>(
  path: string,
  init?: RequestInit,
  timeoutMs?: number,
  features: readonly string[] = [],
  checkedOperationId?: string,
  mutationEpoch?: number,
  kind: RequestKind = "read",
): Promise<{ value: T; epoch: number }> {
  if (init?.signal?.aborted) throw abortError();
  const bootstrapExchange = path === "/api/bootstrap";
  const mutation = kind === "mutation";
  const guarded = mutationEpoch !== undefined || (mutation && !bootstrapExchange);
  const startInstanceEpoch = mutationEpoch ??
    (guarded ? captureMutationEpoch(checkedOperationId) : instanceEpoch);
  if (guarded) assertMutationEpoch(startInstanceEpoch, checkedOperationId);
  let businessDispatched = false;
  const controller = new AbortController();
  let timedOut = false;
  const deadline = window.setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs ?? transportTimeouts[kind]);
  const abortFromCaller = () => controller.abort();
  init?.signal?.addEventListener("abort", abortFromCaller, { once: true });
  try {
    const headers = new Headers(init?.headers);
    headers.set("content-type", "application/json");
    if (!bootstrapExchange && path !== "/api/protocol") {
      if (!negotiated) await negotiate(controller.signal);
      if (guarded) assertMutationEpoch(startInstanceEpoch, checkedOperationId);
      headers.set(
        "x-llmrelay-protocol",
        JSON.stringify({
          generation: PROTOCOL_GENERATION,
          client_kind: "browser",
          required_features: [PROTOCOL_FEATURE, ...features],
        }),
      );
    }
    if (controller.signal.aborted) throw abortError();
    const pairedRequest = !bootstrapExchange && path.startsWith("/api/");
    const sentToken = pairedRequest ? setSessionHeader(headers) : null;
    const epoch = negotiationEpoch;
    businessDispatched = true;
    const request: RequestInit = {
      credentials: "same-origin",
      ...init,
      headers,
      signal: controller.signal,
    };
    let winningFetchEpoch = instanceEpoch;
    let response = await fetch(path, request);
    if (pairedRequest && response.status === 401) {
      const recovered = adoptAdvertisedSession(response, sentToken, winningFetchEpoch);
      if (guarded &&
        (pendingRefreshEpoch !== undefined || recovered?.switchedInstance || instanceEpoch !== startInstanceEpoch)) {
        if (epoch === negotiationEpoch) invalidateNegotiation();
        throw new ApiError(INSTANCE_SWITCH_MESSAGE, 401, checkedOperationId, false, false, true);
      }
      if (recovered && !controller.signal.aborted) {
        // Browser authentication refuses the request before dispatch.
        headers.set("X-LLMRelay-Session", recovered.token);
        winningFetchEpoch = instanceEpoch;
        response = await fetch(path, request);
      }
      if (response.status === 401 && epoch === negotiationEpoch) invalidateNegotiation();
    }
    const text = await response.text();
    let value: unknown;
    try {
      value = text ? JSON.parse(text) : {};
    } catch {
      value = { error: text || response.statusText };
    }
    if (!response.ok) {
      if (response.status === 409) {
        const refusal = protocolRefusal(value);
        if (refusal) throw refusal;
      }
      const operationId = mutationIdentity(value);
      if (mutation && checkedOperationId !== undefined) {
        const outcomeUnknown = field(value, "outcome_unknown");
        const refused = outcomeUnknown === false &&
          (operationId === checkedOperationId ||
            (path === "/api/knowledge/command" && response.status === 409 && operationId === undefined));
        const rejectedBeforeWork = [400, 401, 403, 413, 415, 422].includes(response.status);
        const ambiguous = outcomeUnknown === true ||
          !(refused || (rejectedBeforeWork && operationId === undefined));
        const error = field(value, "error");
        throw new ApiError(
          typeof error === "string" && error ? error : "The service could not confirm the saved request.",
          response.status,
          checkedOperationId,
          ambiguous,
          (path === "/api/operation" || path === "/api/command") && operationId === checkedOperationId &&
            outcomeUnknown === false && field(value, "terminal_refusal") === true,
        );
      }
      const error = field(value, "error");
      throw new ApiError(
        typeof error === "string" && error ? error : response.statusText,
        response.status,
        operationId,
        mutation && field(value, "outcome_unknown") === true,
      );
    }
    return { value: value as T, epoch: winningFetchEpoch };
  } catch (cause) {
    if (cause instanceof ApiError || cause instanceof ProtocolError) {
      throw cause;
    }
    if (timedOut) {
      const ambiguous = mutation && businessDispatched;
      throw new ApiError(
        ambiguous
          ? "The local service did not respond before the request deadline. Refresh and reconcile before retrying."
          : "The local service did not respond before the request deadline.",
        0,
        checkedOperationId,
        ambiguous,
      );
    }
    if (mutation && businessDispatched) {
      throw new ApiError(
        "The local service connection ended after the mutation may have been dispatched. Refresh and reconcile before retrying.",
        0,
        undefined,
        true,
      );
    }
    throw cause;
  } finally {
    window.clearTimeout(deadline);
    init?.signal?.removeEventListener("abort", abortFromCaller);
  }
}
let desktopActivation: DesktopActivation | "stale" | undefined;

export function pendingDesktopActivation(): DesktopActivation | "stale" | undefined {
  return desktopActivation;
}

export function clearDesktopActivation(
  activation: DesktopActivation | "stale",
): void {
  if (desktopActivation === activation) desktopActivation = undefined;
}

export function desktopTarget(
  activation: DesktopActivation,
  signal?: AbortSignal,
): Promise<DesktopTarget> {
  const query = new URLSearchParams({ ...activation });
  return json<DesktopTarget>(
    `/api/desktop-target?${query}`,
    { signal },
    transportTimeouts.read,
    ["desktop_target_v1"],
  );
}

export async function bootstrap(): Promise<void> {
  const { location, history } = window;
  const hash = new URLSearchParams(location.hash.slice(1));
  const token = hash.get("bootstrap");
  // Scrub before decoding metadata or sending the exchange, including errors.
  if (location.hash) history.replaceState(null, "", location.pathname + location.search);
  const encoded = hash.get("activation");
  if (hash.get("desktop_stale") === "1") desktopActivation = "stale";
  if (encoded) {
    desktopActivation = "stale";
    try {
      if (encoded.length > 2048) throw new Error("Desktop activation is too large");
      const bytes = Uint8Array.from(atob(encoded.replace(/-/g, "+").replace(/_/g, "/")), (character) => character.charCodeAt(0));
      const candidate: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
      const instance = field(candidate, "instance_key");
      const attention = field(candidate, "attention_id");
      const episode = field(candidate, "episode_key");
      if (typeof instance === "string" && /^[a-f0-9]{64}$/.test(instance) &&
        typeof attention === "string" && attention.length > 0 && attention.length <= 512 &&
        typeof episode === "string" && /^v1:[a-f0-9]{64}$/.test(episode)) {
        desktopActivation = { instance_key: instance, attention_id: attention, episode_key: episode };
      }
    } catch { /* Invalid navigation metadata grants no navigation authority. */ }
  }
  if (!token) return;
  const locks = globalThis.navigator?.locks;
  if (typeof locks?.request === "function") {
    await locks.request("llmrelay.bootstrap", { mode: "exclusive" }, () => bootstrapSession(token));
  } else {
    await bootstrapSession(token);
  }
}

async function bootstrapSession(token: string): Promise<void> {
  const result = await json<unknown>("/api/bootstrap", {
    method: "POST",
    body: JSON.stringify({ token }),
  }, undefined, [], undefined, undefined, "mutation");
  const api_token = field(result, "api_token");
  if (!nonEmptyString(api_token)) {
    throw new Error("The service did not return a browser session token.");
  }
  const session_id = field(result, "session_id");
  const cookie_name = field(result, "session_cookie_id_name");
  if (session_id === undefined && cookie_name === undefined) {
    publishSession({ api_token });
  } else if (nonEmptyString(session_id) && isSessionCookieName(cookie_name) && isSessionToken(api_token)) {
    publishSession({ cookie_name, session_id, api_token });
  } else {
    throw new Error("The service returned invalid browser session metadata.");
  }
  invalidateNegotiation();
}
const currentSnapshot = (state: AppState): AppState => {
  const recipePins = (value: unknown) => {
    const family = field(value, "family");
    if (family == null || family === "trip") {
      return ["profile_revision_id", "config_revision_id"].every((key) => typeof field(value, key) === "string");
    }
    const preset = field(value, "preset");
    return family === "single_agent" &&
      ["single_agent", "repository_research", "build_and_review"].includes(String(preset)) &&
      field(value, "profile_revision_id") === null && field(value, "config_revision_id") === null &&
      ["definition_id", "execution_config_revision_id", "primary_profile_revision_id"].every((key) => typeof field(value, key) === "string") &&
      (preset === "build_and_review" ? typeof field(value, "reviewer_profile_revision_id") === "string" : field(value, "reviewer_profile_revision_id") === null);
  };
  const recipeArray = (value: unknown, keys: string[]) =>
    Array.isArray(value) && value.every((item) =>
      keys.every((key) => typeof field(item, key) === "string") &&
      Number.isSafeInteger(field(item, "version")) &&
      typeof field(item, "archived") === "boolean"
    );
  if (
    state.schema !== 8 ||
    !recipeArray(state.profile_sets, ["id", "project_id", "name", "revision_id", "config_revision_id", "configuration_hash"]) ||
    !state.profile_sets.every((item) =>
      Number.isSafeInteger(item.revision) &&
      item.roles !== null && typeof item.roles === "object" &&
      Object.keys(item.roles).length === 6 &&
      ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"].every((role) => {
        const config = field(item.roles, role);
        return isWorkflowProvider(field(config, "provider")) &&
          typeof field(config, "model") === "string" &&
          typeof field(config, "effort") === "string";
      })
    ) ||
    !recipeArray(state.task_recipes, ["id", "project_id", "name", "revision_id", "configuration_hash", "workflow_version", "workflow_hash", "title", "description"]) ||
    !state.task_recipes.every((item) =>
      recipePins(item) && Number.isSafeInteger(item.revision) && Number.isSafeInteger(item.priority) &&
      Array.isArray(item.acceptance_criteria) && item.acceptance_criteria.every((text) => typeof text === "string") &&
      Array.isArray(item.required_check_ids) && item.required_check_ids.every((id) => typeof id === "string")
    ) ||
    !recipeArray(state.recipe_schedules, ["id", "project_id", "name", "recipe_revision_id", "recipe_name", "recipe_config_revision_id", "cadence", "anchor_utc"]) ||
    !state.recipe_schedules.every((item) =>
      scheduleExecutionStateIsCurrent(item) && typeof item.paused === "boolean" && typeof item.recipe_archived === "boolean" &&
      ["daily", "weekly"].includes(item.cadence) &&
      (item.next_fire_utc === null || typeof item.next_fire_utc === "string") &&
      (item.last_fire === null ||
        (scheduleOutcomes.includes(item.last_fire.outcome) &&
          typeof item.last_fire.scheduled_for_utc === "string" &&
          nonnegativeInteger(item.last_fire.missed_count) &&
          ["task_id", "reason", "missed_first_utc", "missed_last_utc"].every((key) => hasNullableString(item.last_fire, key)) &&
          (item.mode === undefined || scheduleOccurrenceIsCurrent(item.last_fire, item))))
    )
    || !Array.isArray(state.tasks) || !state.tasks.every((task) => {
      if (typeof task.can_archive !== "boolean") return false;
      const deletion = task.draft_deletion;
      if (deletion != null &&
        (typeof deletion.allowed !== "boolean" ||
          (deletion.reason !== null && typeof deletion.reason !== "string"))) {
        return false;
      }
      const provenance = task.recipe_provenance;
      const requiredCheckIds = field(provenance, "required_check_ids");
      return provenance == null ||
        (recipePins(provenance) && ["recipe_id", "recipe_name", "recipe_revision_id", "configuration_hash", "workflow_version", "workflow_hash"].every((key) => typeof field(provenance, key) === "string") &&
          Number.isSafeInteger(field(provenance, "recipe_revision")) &&
          Array.isArray(requiredCheckIds) && requiredCheckIds.every((id) => typeof id === "string") &&
          (field(provenance, "schedule_id") === null || typeof field(provenance, "schedule_id") === "string") &&
          (field(provenance, "scheduled_for_utc") === null || typeof field(provenance, "scheduled_for_utc") === "string"));
    })
  ) {
    throw new Error("The service returned unsupported recipe state. Refresh after updating the service; recipe controls were not applied.");
  }
  if (
    typeof state.incarnation !== "string" ||
    typeof state.revision !== "string" ||
    !cursorIsCanonical(state.incarnation, state.revision)
  ) {
    throw new Error(
      "The service returned a snapshot without a canonical state cursor. Refresh after updating the service; the last state was kept.",
    );
  }
  if (
    !Array.isArray(state.decisions) || !state.decisions.every(decisionIsCurrent)
  ) {
    throw new Error(
      "The service returned an unsupported decision schema. Refresh after updating the service; no decision controls were applied.",
    );
  }
  if (
    !Array.isArray(state.attention) ||
    !state.attention.every(attentionItemIsCurrent) ||
    !taskActionsAreCurrent(state)
  ) {
    throw new Error(
      "The service returned an unsupported attention schema. Refresh after updating the service; no attention navigation was applied.",
    );
  }
  if (
    !Array.isArray(state.capabilities) ||
    !state.capabilities.every((item) =>
      compatibilityIsCurrent(item.compatibility)
    ) ||
    !(state.trip_setups || []).every((setup) =>
      setup.selected_profiles.every((selection) =>
        compatibilityIsCurrent(selection.compatibility)
      )
    )
  ) {
    throw new Error(
      "The service returned unsupported compatibility data. Refresh after updating the service.",
    );
  }
  if (!providerValidationStateIsCurrent(state.provider_validation)) {
    throw new Error(
      "The service returned unsupported provider check data. Refresh after updating the service.",
    );
  }
  if (
    !state.tasks.every((task) => taskWorkflowIsCurrent(task.workflow)) ||
    !workflowExecutionIsCurrent(state.workflow_execution) ||
    !(state.active_sessions || []).every(sessionGenerationIsCurrent)
  ) {
    throw new Error(
      "The service returned unsupported workflow data. Refresh after updating the service; no workflow decision was applied.",
    );
  }
  return state;
};
export const getState = async (signal?: AbortSignal): Promise<AppState> => {
  const { value, epoch } = await jsonWithEpoch<AppState>(
    "/api/state",
    signal && { signal },
    transportTimeouts.read,
  );
  const state = currentSnapshot(value);
  observeIncarnation(state.incarnation, epoch, true);
  return state;
};
interface StateWaitWire {
  outcome?: unknown;
  incarnation?: unknown;
  revision?: unknown;
  state?: AppState;
}
/** Parks until the committed revision differs from `cursor` or the wait times out. */
export const waitForState = async (
  cursor: StateCursor,
  timing: { waitMs: number; requestMs: number },
  signal: AbortSignal,
): Promise<StateWaitResult> => {
  const query = new URLSearchParams({
    incarnation: cursor.incarnation,
    revision: cursor.revision,
    timeout_ms: String(timing.waitMs),
  });
  const { value: { outcome, incarnation, revision, state }, epoch } = await jsonWithEpoch<StateWaitWire>(
    `/api/state/wait?${query}`,
    { signal },
    timing.requestMs,
  );
  if (
    typeof incarnation !== "string" || typeof revision !== "string" ||
    !cursorIsCanonical(incarnation, revision)
  ) {
    throw new Error(
      "The service returned a state wait without a canonical cursor; the last state was kept.",
    );
  }
  if (outcome === "unchanged") {
    if (
      state !== undefined || incarnation !== cursor.incarnation ||
      revision !== cursor.revision
    ) {
      throw new Error(
        "The service returned an unchanged state wait for a different cursor; the last state was kept.",
      );
    }
    observeIncarnation(incarnation, epoch, false);
    return { outcome, incarnation, revision };
  }
  if ((outcome !== "state_changed" && outcome !== "reset") || !state) {
    throw new Error(
      "The service returned an unsupported state wait outcome; the last state was kept.",
    );
  }
  const snapshot = currentSnapshot(state);
  if (snapshot.incarnation !== incarnation || snapshot.revision !== revision) {
    throw new Error(
      "The service returned a state wait whose snapshot does not match its cursor; the last state was kept.",
    );
  }
  observeIncarnation(incarnation, epoch, true);
  return { outcome, incarnation, revision, state: snapshot };
};
export const getRestartPreview = async (): Promise<RestartPreview> => {
  const preview = await json<RestartPreview>(
    "/api/restart-preview",
    undefined,
    transportTimeouts.mutation,
  );
  if (
    preview.decision_schema !== 1 || !Array.isArray(preview.sessions) ||
    typeof preview.snapshot?.notice !== "string" ||
    !preview.sessions.every((session) =>
      decisionIsCurrent(session.decision) &&
      [
        "resumable",
        "fresh_only",
        "blocked",
        "uncertain",
        "awaiting_approval",
        "complete",
      ].includes(session.classification) &&
      typeof session.can_resume_now === "boolean" &&
      typeof session.could_resume_after_confirmed_shutdown === "boolean"
    )
  ) {
    throw new Error(
      "Restart preview has an unsupported decision schema; no resume action is available from it.",
    );
  }
  return preview;
};
export const getRolePreparations = async (taskId: string, signal?: AbortSignal) => {
  const preparations = await json<RolePreparation[]>(
    `/api/tasks/${encodeURIComponent(taskId)}/role-preparations`,
    { signal },
    transportTimeouts.read,
  );
  if (
    !Array.isArray(preparations) ||
    !preparations.every((item) => compatibilityIsCurrent(item.compatibility))
  ) {
    throw new Error(
      "The service returned unsupported role compatibility data.",
    );
  }
  return preparations;
};
/** Plans, reports and feedback for the task's current attempt. */
export const getTaskContent = async (taskId: string, signal?: AbortSignal) => {
  const content = await json<TaskContent>(
    `/api/tasks/${encodeURIComponent(taskId)}/content`,
    signal && { signal },
    transportTimeouts.read,
  );
  if (
    content.task_id !== taskId ||
    !(content.attempt_id === null || typeof content.attempt_id === "string") ||
    typeof content.content_revision !== "string" ||
    typeof content.truncated !== "boolean" ||
    !Array.isArray(content.records) ||
    !content.records.every(taskContentRecordIsCurrent) ||
    !currentInputIsCurrent(content.current_input, content.attempt_id)
  ) {
    throw new Error(
      "The service returned unsupported task content. Refresh after updating the service.",
    );
  }
  return content;
};
export const getGuidanceReauthorization = async (taskId: string) => {
  const preview = await json<GuidanceReauthorizationPreview>(
    `/api/tasks/${encodeURIComponent(taskId)}/guidance-reauthorization`,
    undefined, transportTimeouts.read,
  );
  if (preview.task_id !== taskId ||
    !hasStrings(preview, ["attempt_id", "plan_hash", "config_revision_id", "policy_hash"]) ||
    !Number.isSafeInteger(preview.expected_version) || !Array.isArray(preview.files) ||
    (preview.workspace !== undefined &&
      !hasStrings(preview.workspace, ["path", "base_revision"])) ||
    preview.files.length > 32 || !preview.files.every((file) =>
      hasStrings(file, ["path", "previous_sha256", "sha256", "content"]) &&
      /^[0-9a-f]{64}$/.test(file.previous_sha256) && /^[0-9a-f]{64}$/.test(file.sha256) &&
      guidanceComparisonIsCurrent(file)
    )) {
    throw new Error("The service returned unsupported instruction-file recovery information. Refresh after updating the service.");
  }
  return preview;
};

export async function inspectAgyStartup(session: string, epoch: string, signal: AbortSignal) {
  const response = await json<unknown>(
    `/api/providers/agy/sessions/${encodeURIComponent(session)}/${encodeURIComponent(epoch)}/startup`,
    { signal, cache: "no-store" }, transportTimeouts.read,
  );
  const stage = field(response, "stage");
  if (typeof stage !== "string") throw new Error("Unrecognized AGY session status.");
  return stage;
}

function quotaTime(value: unknown): value is string {
  return typeof value === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)$/.test(value) &&
    Number.isFinite(Date.parse(value));
}

function geminiQuota(result: unknown, signedIn: boolean): GeminiQuota {
  const state = field(result, "gemini_quota_status");
  if (state === "unsupported" || state === "unchecked") return { state };
  if (!signedIn) return { state: "unchecked" };
  const timestamp = field(result, "gemini_quota_checked_at");
  const checkedAt = state !== undefined && quotaTime(timestamp) ? timestamp : undefined;
  if (state === "failed" && checkedAt) return { state, checkedAt };
  // Older services sent just the windows. Never fall back to them on an explicit failure.
  if (state !== undefined && (state !== "available" || !checkedAt)) return { state: "unknown" };
  const quota = field(result, "gemini_quota");
  if (!Array.isArray(quota) || !quota.length || quota.length > 2) return { state: "unknown" };
  const windows: GeminiQuotaWindow[] = [];
  for (const item of quota) {
    const window = field(item, "window");
    const remaining = field(item, "remaining_fraction");
    const reset = field(item, "reset_time");
    if ((window !== "weekly" && window !== "5h") || windows.some((w) => w.window === window) ||
      typeof remaining !== "number" || !Number.isFinite(remaining) || remaining < 0 || remaining > 1 ||
      (reset !== undefined && !quotaTime(reset))) return { state: "unknown" };
    windows.push({ window, remaining_fraction: remaining, reset_time: reset });
  }
  return { state: "available", checkedAt, windows };
}

export async function inspectAgyInstallation(signal: AbortSignal): Promise<AgyInstallation> {
  const result = await json<unknown>("/api/providers/agy/installation",
    { signal, cache: "no-store" }, PROVIDER_INSPECTION_TIMEOUT_MS).catch(() => {
      throw new Error("LLMRelay could not check AGY. Choose Check AGY status to retry.");
    });
  const state = field(result, "state");
  if (state === "unavailable" || state === "inspection_failed") return { state };
  const version = field(result, "version");
  const runtime = field(result, "runtime");
  const sign_in = field(result, "sign_in");
  if (state === "installed" && typeof version === "string" && /^[0-9][A-Za-z0-9.+-]{0,95}$/.test(version) &&
    (runtime === "unqualified" || runtime === "managed_sign_in_blocked_in_qualification" ||
      runtime === "interactive_role_tools_observed" || runtime === "interactive_candidate") &&
    (sign_in === "unchecked" || sign_in === "cli_available" || sign_in === "authentication_required" || sign_in === "undetermined")) {
    return { state, version, runtime, sign_in, quota: geminiQuota(result, sign_in === "cli_available") };
  }
  throw new Error("The service returned an unfamiliar AGY inspection result. Refresh after updating LLMRelay.");
}

export type CompatibilityRequest =
  | { kind: "status" | "refresh" }
  | { kind: "settings"; automatic: boolean }
  | { kind: "import"; file: File };

function validCompatibilityUpdateStatus(value: unknown): value is CompatibilityUpdateStatus {
  const versions = field(value, "conversation_versions");
  const sequence = field(value, "sequence");
  return (sequence === null || nonnegativeInteger(sequence)) &&
    ["updated_at", "last_checked_at", "expires_at"].every((key) => {
      const date = field(value, key);
      return date === null || typeof date === "string" && Number.isFinite(Date.parse(date));
    }) &&
    typeof field(value, "automatic") === "boolean" && typeof field(value, "expired") === "boolean" &&
    (field(value, "problem") === null || typeof field(value, "problem") === "string") &&
    Array.isArray(versions) && versions.every((version: unknown) => typeof version === "string" && version.length > 0);
}

export async function providerCompatibility(
  request: CompatibilityRequest,
  signal: AbortSignal,
  epoch = captureMutationEpoch(),
): Promise<CompatibilityUpdateStatus> {
  const read = request.kind === "status";
  const path = read ? "/api/compatibility" : `/api/compatibility/${request.kind}`;
  const input = request.kind === "import" ? { envelope: await request.file.text() } :
    request.kind === "settings" ? { automatic: request.automatic } : {};
  const value = await json<unknown>(
    path, read ? { signal } : { signal, method: "POST", body: JSON.stringify(input) },
    request.kind === "refresh" ? 40_000 : undefined, [], undefined, epoch, read ? "read" : "mutation",
  );
  assertMutationEpoch(epoch);
  if (!validCompatibilityUpdateStatus(value) || request.kind === "settings" && value.automatic !== request.automatic) {
    throw new Error("Could not confirm the compatibility status.");
  }
  return value;
}

export const getModelCatalog = (provider: Provider) =>
  json<ModelCatalog>(
    `/api/model-catalog?provider=${encodeURIComponent(provider)}`,
    undefined,
    transportTimeouts.read,
  );
export const diagnostics = () =>
  json<{ events: Array<Record<string, unknown>> }>(
    "/api/diagnostics",
    undefined,
    transportTimeouts.read,
  );
export async function diagnosticsRuntimeBindings(signal: AbortSignal): Promise<DiagnosticsRuntimeBinding[]> {
  const response = await json<unknown>("/api/diagnostics/runtime-bindings", {
    signal,
    cache: "no-store",
  });
  const bindings = field(response, "bindings");
  if (!Array.isArray(bindings) || !bindings.every((binding: unknown): binding is DiagnosticsRuntimeBinding =>
    hasStrings(binding, [
      "project_id", "setup_operation_id", "profile_hash", "runtime_profile_hash", "project_config_revision_id",
      "adapter_hash", "capability_id", "capability_key",
    ]) && ROLES.some((role) => role === field(binding, "role"))
  )) {
    throw new Error("The service returned unsupported runtime verification data.");
  }
  return bindings;
}
function mutationIdentity(body: unknown): string | undefined {
  for (const candidate of [
    body,
    field(body, "command"),
    field(body, "request"),
    field(body, "operation"),
    field(field(body, "operation"), "input"),
    field(body, "proof"),
  ]) {
    const id = field(candidate, "operation_id");
    if (typeof id === "string" && id) return id;
  }
}

const unsupportedResult = "The service returned an unsupported response. Refresh after updating the service.";

function unsupportedMutationResult(id?: string) {
  const message = "The service returned an unsupported response. The outcome is uncertain. Refresh and check the saved request before retrying.";
  return new ApiError(message, 200, id, true);
}

const resultRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);

function commandReceiptMatches(result: unknown, expectedOperationId?: string): boolean {
  return resultRecord(result) &&
    nonEmptyString(result.entity_kind) && nonEmptyString(result.entity_id) &&
    nonEmptyString(result.state) && nonEmptyString(result.operation_id) &&
    (result.version === undefined || result.version === null || Number.isSafeInteger(result.version)) &&
    (expectedOperationId === undefined || result.operation_id === expectedOperationId);
}

const isOneOf = (value: unknown, allowed: readonly string[]): boolean =>
  typeof value === "string" && allowed.includes(value);

function cmuxSurfaceIsCurrent(surface: unknown): boolean {
  return resultRecord(surface) &&
    hasStrings(surface, ["id", "task_workspace_id", "updated_at"]) &&
    ["workspace_id", "surface_id", "last_error"].every((key) =>
      surface[key] === undefined || hasNullableString(surface, key)) &&
    ["binding_revision", "control_revision", "applied_revision"].every((key) => nonnegativeInteger(surface[key])) &&
    isOneOf(surface.surface_state, ["opening", "open", "failed", "unknown", "lost", "retired"]) &&
    isOneOf(surface.attachment_state, ["pending", "live", "ended", "failed"]) &&
    isOneOf(surface.desired_input_state, ["view_only", "control"]) &&
    isOneOf(surface.actual_input_state, ["view_only", "control", "blocked", "lost"]);
}

function browserOperationReceiptMatches(body: { kind: string }, result: unknown, id?: string): boolean {
  if (!resultRecord(body) || !resultRecord(result) || (result.operation_id !== undefined && result.operation_id !== id)) return false;
  switch (body.kind) {
    case "cmux_view":
      return isOneOf(result.state, ["pending", "control", "view_only", "blocked", "unknown", "unknown_live", "lost", "failed", "recorded_output"]) &&
        typeof result.message === "string" && typeof result.retry_available === "boolean" &&
        (result.surface === undefined || cmuxSurfaceIsCurrent(result.surface)) &&
        (result.recorded_output === undefined
          ? result.state !== "recorded_output"
          : transcriptPageIsCurrent(result.recorded_output));
    case "cmux_discard_unknown":
      return result.state === "failed" &&
        typeof result.message === "string" && typeof result.retry_available === "boolean" &&
        cmuxSurfaceIsCurrent(result.surface) &&
        field(result.surface, "id") === field(body, "surface_route_id") &&
        (result.recorded_output === undefined || result.recorded_output === null);
    case "cmux_set_keyboard_control":
      return isOneOf(result.state, ["pending", "control", "view_only", "blocked", "retired"]) &&
        typeof result.message === "string" && cmuxSurfaceIsCurrent(result.surface) &&
        field(result.surface, "id") === field(body, "surface_route_id");
    case "trip_setup_dispatch":
    case "runtime_probe_launch":
    case "runtime_probe_resume":
      return projectSetupLaunchMatches(body, result);
    case "role_resume":
      return isOneOf(result.status, ["running_resumed", "running_resumed_unverified"]) &&
        projectSetupLaunchMatches(body, { ...result, status: "running_resumed_unverified" });
    case "restart_resume":
      return result.operation_id === id &&
        isOneOf(result.mode, ["selected", "eligible"]) &&
        isOneOf(result.state, ["admitting", "resumed", "queued", "completed"]) &&
        ["selected_ids", "queued_ids", "omitted_ids"].every((key) => {
          const values = result[key];
          return Array.isArray(values) && values.every(nonEmptyString);
        }) &&
        nonnegativeInteger(result.omitted_count) &&
        Array.isArray(result.outcomes) && result.outcomes.every((outcome) =>
          hasStrings(outcome, ["session_id", "state"]));
    case "legacy_import":
      return result.operation_id === id && result.imported === true &&
        result.project_id === field(body, "project_id") && result.source_hash === field(body, "expected_source_hash") &&
        nonEmptyString(result.task_id) && typeof result.source === "string" && result.source.startsWith("/");
    // These endpoints return a target-bound outcome without echoing the operation ID.
    case "switch_role_request":
      return result.state === "stopping_old" && nonEmptyString(result.intent_id);
    case "check_run":
      return result.attempt_id === field(body, "attempt_id") &&
        nonEmptyString(result.check_id) && nonEmptyString(result.candidate_hash) &&
        (result.state === "running" || typeof result.passed === "boolean");
    case "capability_record_functional_proof":
      return result.status === "supported" && result.qualification_contract === "functional-v2" &&
        result.mode === "main_checkout" && hasStrings(result, ["session_id", "config_hash"]) &&
        result.session_id === field(field(body, "proof"), "session_id");
    case "capability_record_proof":
      return result.status === "supported" && hasStrings(result, ["provider", "role", "model"]);
    case "snapshot_freeze":
      return nonEmptyString(result.snapshot_id) && nonEmptyString(result.manifest_hash);
    case "interrupt":
      return result.interrupt_requested === true;
    default:
      return id === undefined ? Object.keys(result).length > 0 : commandReceiptMatches(result, id);
  }
}

const preserveMutationIdentity = <T>(
  request: Promise<T>,
  operationId: string | undefined,
) =>
  request.catch((cause) => {
    if (cause instanceof ApiError && cause.ambiguous && operationId !== undefined && cause.operationId !== operationId) {
      throw new ApiError(cause.message, cause.status, operationId, true, cause.terminalRefusal, cause.instanceSwitched);
    }
    throw cause;
  });
export const command = async (body: Command, checked = false, mutationEpoch?: number) => {
  if (body.kind === "authorize_recipe_schedule_execution") throw new Error("Automatic recipe execution has been retired. Create a draft schedule instead.");
  const id = mutationIdentity(body);
  const epoch = mutationEpoch ?? captureMutationEpoch(id);
  assertMutationEpoch(epoch, id);
  const scheduleCommand = ["authorize_recipe_schedule_execution", "stop_recipe_schedule_occurrence", "request_recipe_schedule_occurrence_stop"].includes(body.kind);
  const taskKnowledgeCommand = body.kind === "set_task_knowledge" || body.kind === "prepare_next_run_knowledge";
  const scheduleFeatures = ["schedule_execution_authorization_v1", "project_knowledge_v1", ...(body.kind === "request_recipe_schedule_occurrence_stop" ? ["schedule_occurrence_stop_intent_v1"] : [])];
  if (scheduleCommand && !scheduleExecutionCommandIsCurrent(body)) return Promise.reject(new Error("Refresh the schedule and review its exact authorization or stop target before sending."));
  if (scheduleCommand) {
    const descriptor = negotiated ?? await negotiate();
    if (!scheduleFeatures.every((feature) => descriptor.supported_features.includes(feature))) throw new ProtocolError("This service cannot authorize or stop this scheduled run. Reload with a supporting service.", "missing_required_feature");
  }
  // The journal keeps project context; typed intent commands have no top-level project on the wire.
  const response = await preserveMutationIdentity(
    json<{ result: Record<string, unknown> }>(
      "/api/command",
      {
        method: "POST",
        body: JSON.stringify(body.kind === "request_recipe_schedule_occurrence_stop" ? { kind: body.kind, operation_id: body.operation_id, intent: body.intent } : body.kind === "prepare_next_run_knowledge" ? { kind: body.kind, request: body.request } : body),
      },
      transportTimeouts.mutation,
      ["add_task_comment", "edit_guidance", "cancel_guidance"].includes(
          String(body.kind),
        )
        ? ["task_interactions_v1"]
        : scheduleCommand ? scheduleFeatures : taskKnowledgeCommand ? ["project_knowledge_v1"] : body.kind === "upsert_single_agent_recipe" ? ["single_agent_presets_v1"] : [],
      checked || taskKnowledgeCommand || body.kind === "reauthorize_attempt_guidance" ? id : undefined,
      epoch,
      "mutation",
    ),
    id,
  );
  if (!commandReceiptMatches(field(response, "result"), id)) throw unsupportedMutationResult(id);
  if (scheduleCommand && !scheduleCommandResultMatches(body, field(response, "result"))) throw new ApiError("The schedule response could not be matched to the saved operation. Its outcome is uncertain. Refresh and check the schedule before recovering the exact request.", 200, id, true);
  if (taskKnowledgeCommand && !taskKnowledgeResultMatches(body, field(response, "result"))) {
    throw new ApiError("The service response did not confirm the saved task knowledge request.", 200, id, true);
  }
  if (body.kind === "reauthorize_attempt_guidance" &&
    !guidanceApprovalResultMatches(body, field(response, "result"))) {
    throw new ApiError("The service response did not confirm the saved instruction approval.", 200, id, true);
  }
  return response;
};

export const projectSetupCommand = async (body: Command, mutationEpoch?: number) => {
  const response = await command(body, true, mutationEpoch);
  if (!projectSetupResultMatches(body, field(response, "result"))) {
    throw new ApiError("The service response did not confirm the saved setup request.", 200, body.operation_id, true);
  }
  return response;
};

const requestOperation = async <T>(
  body: Operation | CapabilityRecordFunctionalProofOperation,
  checked = false,
  mutationEpoch?: number,
) => {
  const id = mutationIdentity(body);
  if (mutationEpoch !== undefined) assertMutationEpoch(mutationEpoch, id);
  const kind = ["legacy_preview", "snapshot_verify", "transcript"].includes(body.kind)
    ? "read"
    : "mutation";
  const response = await preserveMutationIdentity(
    json<{ result: T }>("/api/operation", {
      method: "POST",
      body: JSON.stringify(body),
    }, undefined, [], checked ? id : undefined, mutationEpoch, kind),
    kind === "mutation" ? id : undefined,
  );
  const result = field(response, "result");
  if (body.kind === "check_run" && resultRecord(result) &&
    result.state === "rejected" && nonEmptyString(result.reason)) {
    const terminalRefusal = id !== undefined && result.operation_id === id &&
      result.proven_nondelivery === true;
    throw new ApiError(result.reason, 200, id, !terminalRefusal, terminalRefusal);
  }
  if (kind === "mutation" && !browserOperationReceiptMatches(body, result, id)) {
    throw unsupportedMutationResult(id);
  }
  return response;
};

export const operation = async <T = Record<string, unknown>>(
  body: Operation | CapabilityRecordFunctionalProofOperation,
  mutationEpoch?: number,
): Promise<T> => (await requestOperation<T>(body, false, mutationEpoch)).result;

export const legacyImport = async (
  body: Operation & { kind: "legacy_import"; operation_id: string },
  mutationEpoch?: number,
): Promise<unknown> => field(await requestOperation<unknown>(body, true, mutationEpoch), "result");

export const projectSetupLaunch = async (body: Operation & { operation_id: string }, mutationEpoch?: number) => {
  const response = await requestOperation<unknown>(body, true, mutationEpoch);
  if (!projectSetupLaunchMatches(body, field(response, "result"))) {
    throw new ApiError("The service response did not confirm the saved setup launch.", 200, body.operation_id, true);
  }
};
export const viewCmuxSurface = (
  sessionId: string,
  id: string,
) =>
  operation<CmuxViewOutcome>({
    kind: "cmux_view",
    operation_id: id,
    session_id: sessionId,
  });
export const setCmuxKeyboardControl = (
  sessionId: string,
  surfaceRouteId: string,
  expectedBindingRevision: number,
  expectedControlRevision: number,
  action: CmuxKeyboardControlAction,
  id: string,
) =>
  operation<CmuxKeyboardControlOutcome>({
    kind: "cmux_set_keyboard_control",
    operation_id: id,
    session_id: sessionId,
    surface_route_id: surfaceRouteId,
    expected_binding_revision: expectedBindingRevision,
    expected_control_revision: expectedControlRevision,
    action,
  });
export const discardUnknownCmuxSurface = (
  sessionId: string,
  surfaceRouteId: string,
  id: string,
) =>
  operation<CmuxViewOutcome>({
    kind: "cmux_discard_unknown",
    operation_id: id,
    session_id: sessionId,
    surface_route_id: surfaceRouteId,
  });
/**
 * Operations added after protocol generation 1 declare their feature on the
 * request; a service that does not advertise it is never sent the request.
 */
const featureOperation = async <T>(
  kind: RequestKind,
  feature: string,
  body: Operation,
  current: (value: unknown) => value is T,
  mutationEpoch?: number,
  signal?: AbortSignal,
): Promise<T> => (await featureOperationWithEpoch(kind, feature, body, current, mutationEpoch, signal)).value;

async function featureOperationWithEpoch<T>(
  kind: RequestKind,
  feature: string,
  body: Operation,
  current: (value: unknown) => value is T,
  mutationEpoch?: number,
  signal?: AbortSignal,
): Promise<{ value: T; epoch: number }> {
  if (signal?.aborted) throw abortError();
  const id = mutationIdentity(body);
  if (mutationEpoch !== undefined) assertMutationEpoch(mutationEpoch, id);
  const epoch = mutationEpoch ?? (kind === "mutation" ? captureMutationEpoch(id) : undefined);
  const descriptor = negotiated ?? await negotiate(signal);
  if (!descriptor.supported_features.includes(feature)) {
    throw new ProtocolError(
      `This service version does not support this action. ${PROTOCOL_GUIDANCE}`,
      "missing_required_feature",
    );
  }
  const timeout = body.kind === "provider_validation_preview" ? PROVIDER_INSPECTION_TIMEOUT_MS : undefined;
  const response = await preserveMutationIdentity(
    jsonWithEpoch<{ result: unknown }>("/api/operation", {
      method: "POST",
      body: JSON.stringify(body),
      signal,
    }, timeout, [feature], undefined, epoch, kind),
    kind === "mutation" ? id : undefined,
  );
  const result = field(response.value, "result");
  if (!current(result)) {
    throw kind === "mutation" ? unsupportedMutationResult(id) : new Error(unsupportedResult);
  }
  return { value: result, epoch: response.epoch };
}

export async function conversationRead<T extends ConversationRead>(operation: T, mutationEpoch?: number, signal?: AbortSignal): Promise<ConversationReadResults[T["action"]]> {
  return (await conversationReadWithEpoch(operation, mutationEpoch, signal)).value;
}

export async function conversationReadWithEpoch<T extends ConversationRead>(
  operation: T,
  mutationEpoch?: number,
  signal?: AbortSignal,
): Promise<{ value: ConversationReadResults[T["action"]]; epoch: number }> {
  if (signal?.aborted) throw abortError();
  const epoch = mutationEpoch ?? (operation.action === "workspace_identity" ? captureMutationEpoch() : undefined);
  return featureOperationWithEpoch("read", "conversation_v1", { kind: "conversation", operation },
    (value): value is ConversationReadResults[T["action"]] => conversationReadIsCurrent(operation.action, value), epoch, signal);
}
export async function prepareConversationMutation(operation: ConversationMutation, initialEpoch?: number): Promise<number> {
  if (!conversationMutationIsCurrent(operation)) throw new Error("The conversation request is invalid. Review its fields before sending.");
  const operationId = operation.action === "create_profile" ? operation.input.operation_id : operation.operation_id;
  const mutationEpoch = initialEpoch ?? captureMutationEpoch(operationId);
  const checkEpoch = () => {
    if (pendingRefreshEpoch !== undefined || instanceEpoch !== mutationEpoch) {
      throw new ApiError(INSTANCE_SWITCH_MESSAGE, 401, operationId, false, false, true);
    }
  };
  checkEpoch();
  if (operation.action === "with_knowledge") {
    await prepareConversationMutation(operation.operation, mutationEpoch);
    checkEpoch();
    await requireKnowledgeFeature();
    checkEpoch();
    if (utf8Bytes(JSON.stringify({ kind: "conversation", operation })) > 16384) throw new Error("Select fewer entries or shorten the message; the conversation request exceeds 16 KiB.");
    return mutationEpoch;
  }
  const encoder = new TextEncoder();
  if (encoder.encode(JSON.stringify(operation)).length > 16384) throw new Error("The serialized conversation request exceeds 16 KiB. Shorten the input before sending.");
  const fields = operation.action === "create_profile" ? operation.input : operation;
  for (const [key, value] of Object.entries(fields)) {
    if (typeof value === "string" && key !== "action" && key !== "instructions" && key !== "input" &&
      (!value.trim() || value.includes("\0") || encoder.encode(value).length > (key === "effort" ? 32 : 128))) {
      throw new Error("The conversation request contains an invalid identifier. Review its fields before sending.");
    }
  }
  const descriptor = negotiated ?? await negotiate();
  checkEpoch();
  if (!descriptor.supported_features.includes("conversation_v1")) throw new ProtocolError(
    `This service version does not support conversations. ${PROTOCOL_GUIDANCE}`, "missing_required_feature");
  const input = operation.action === "create_profile" ? operation.input.instructions : "input" in operation ? operation.input : undefined;
  if (input !== undefined && ((operation.action !== "create_profile" && !input.trim()) || input.includes("\0") || encoder.encode(input).length > 12288)) {
    throw new Error("Enter a message or instructions within the 12 KiB limit before sending.");
  }
  return mutationEpoch;
}
const conversationMutationResultIsCurrent = (value: unknown): value is ConversationMutationResult =>
  resultRecord(value) &&
  ["state", "conversation_id", "admission_id", "knowledge_manifest_id", "profile"].some((key) => field(value, key) !== undefined) &&
  ["state", "conversation_id", "admission_id", "knowledge_manifest_id"].every((key) =>
    field(value, key) === undefined || typeof field(value, key) === "string") &&
  (field(value, "profile") === undefined || conversationProfileIsCurrent(field(value, "profile")));

export function conversationMutate(operation: ConversationMutation, mutationEpoch?: number): Promise<ConversationMutationResult> {
  if (operation.action === "with_knowledge") return knowledgeConversationMutate(operation, mutationEpoch);
  return preserveMutationIdentity(featureOperation("mutation", "conversation_v1", { kind: "conversation", operation },
    conversationMutationResultIsCurrent, mutationEpoch),
    operation.action === "create_profile" ? operation.input.operation_id : operation.operation_id);
}

/** One page of one exact epoch; follow `next_sequence` while `has_more`. */
export const readHistoryPage = (
  selection: HistorySelection,
  afterSequence: number,
  limitBytes = 512 * 1024,
  signal?: AbortSignal,
) =>
  featureOperation("read", HISTORY_VIEW_FEATURE, {
    kind: "history_page",
    session_id: selection.session_id,
    transcript_epoch: selection.transcript_epoch,
    after_sequence: afterSequence,
    limit_bytes: limitBytes,
  }, transcriptPageIsCurrent, undefined, signal);
/** The complete retained selection, for search and download. */
export const getHistoryExportText = (selection: HistorySelection) =>
  featureOperation("read", HISTORY_VIEW_FEATURE, {
    kind: "history_export_text",
    session_id: selection.session_id,
    transcript_epoch: selection.transcript_epoch,
  }, historyExportTextIsCurrent);
/**
 * Opens a read-only cmux pane. Reusing `id` replays the recorded outcome; a
 * new request after an unknown outcome must name that unknown view.
 */
export const openHistoryPane = (
  selection: HistorySelection,
  id: string,
  acknowledgedUnknownViewId?: string,
) =>
  featureOperation("mutation", HISTORY_VIEW_FEATURE, {
    kind: "history_pane_open",
    operation_id: id,
    session_id: selection.session_id,
    transcript_epoch: selection.transcript_epoch,
    acknowledged_unknown_view_id: acknowledgedUnknownViewId ?? null,
  }, historyPaneOutcomeIsCurrent);
export const listHistoryPaneViews = (selection: HistorySelection) =>
  featureOperation("read", HISTORY_VIEW_FEATURE, {
    kind: "history_pane_views",
    session_id: selection.session_id,
    transcript_epoch: selection.transcript_epoch,
  }, historyPaneViewsAreCurrent);
/** Inspects providers locally and plans each check; no model is contacted. */
export const previewProviderValidation = (
  selections: ProviderValidationSelection[],
  epoch?: number,
  signal?: AbortSignal,
) =>
  featureOperation("read", PROVIDER_VALIDATION_FEATURE, {
    kind: "provider_validation_preview",
    selections,
  }, providerValidationPreviewIsCurrent, epoch, signal);
/**
 * Starts exactly the previewed plan. Reusing `id` replays the same batch; a
 * changed local input since the preview is refused, so preview again.
 */
export const startProviderValidation = (
  preview: ProviderValidationPreview,
  selections: ProviderValidationSelection[],
  approval: { authorizeModelCalls: boolean; maxModelCalls: number },
  id: string,
) =>
  featureOperation("mutation", PROVIDER_VALIDATION_FEATURE, {
    kind: "provider_validation_start",
    operation_id: id,
    preview_hash: preview.preview_hash,
    selections,
    authorize_model_calls: approval.authorizeModelCalls,
    max_model_calls: approval.maxModelCalls,
  }, providerValidationBatchIsCurrent);
/**
 * Settles the exact earlier start request without running anything: returns
 * its batch, or closes a request that never started so it never can. The
 * request must repeat the start exactly.
 */
export const reconcileProviderValidationStart = (
  preview: ProviderValidationPreview,
  selections: ProviderValidationSelection[],
  approval: { authorizeModelCalls: boolean; maxModelCalls: number },
  id: string,
) =>
  featureOperation("mutation", PROVIDER_VALIDATION_FEATURE, {
    kind: "provider_validation_reconcile",
    operation_id: id,
    preview_hash: preview.preview_hash,
    selections,
    authorize_model_calls: approval.authorizeModelCalls,
    max_model_calls: approval.maxModelCalls,
  }, providerValidationStartOutcomeIsFor(id));
export const inspectProviderValidation = (batchId: string) =>
  featureOperation("read", PROVIDER_VALIDATION_FEATURE, {
    kind: "provider_validation_inspect",
    batch_id: batchId,
  }, providerValidationBatchIsCurrent);
/**
 * Submits one multi-workflow human operation. Reusing `operation_id` replays
 * its first outcome; changed input under the same ID is refused.
 */
export const submitWorkflowCommand = (command: WorkflowCommand, mutationEpoch?: number) =>
  featureOperation("mutation", (command.kind === "save_agent_profile" && command.profile.purpose && command.profile.purpose !== "workspace_writer") ||
    (command.kind === "set_project_workflow_default" && command.preset && command.preset !== "single_agent") ||
    ((command.kind === "set_task_workflow" || command.kind === "create_task") && command.selection && ((command.selection.preset && command.selection.preset !== "single_agent") || command.selection.reviewer_profile_revision_id)) ? "single_agent_presets_v1" : MULTI_WORKFLOW_FEATURE, {
    kind: "workflow",
    command,
  }, (value): value is WorkflowCommandResult =>
    workflowCommandResultIsCurrent(value, command.operation_id), mutationEpoch);
export const cancelProviderValidation = (batchId: string) =>
  featureOperation("mutation", PROVIDER_VALIDATION_FEATURE, {
    kind: "provider_validation_cancel",
    batch_id: batchId,
  }, providerValidationBatchIsCurrent);
export const operationId = () => crypto.randomUUID();

export type StableOperationIdentity = { body: string; id: string };

export const recoveryJournalChanged = "llmrelay:recovery-journal-changed";

export const operationIntent = (request: Record<string, unknown>) =>
  JSON.stringify(
    Object.fromEntries(
      Object.entries(request).filter(([key]) => !key.startsWith("expected_")),
    ),
  );

export const reuseOperationIdentity = (
  previous: StableOperationIdentity | undefined,
  request: Record<string, unknown>,
) => {
  const intent = operationIntent(request);
  if (previous) {
    try {
      const prior = JSON.parse(previous.body) as Record<string, unknown>;
      if (operationIntent(prior) === intent) {
        return { id: previous.id, request: prior };
      }
    } catch {}
  }
  return { id: operationId(), request };
};

export const permissionCoverage = (
  request_id: string,
  expected_revision: number,
  command: string,
  lifetime: "session" | "project",
  signal?: AbortSignal,
) =>
  json<import("./types").PermissionCoveragePreview>(
    "/api/permission-coverage",
    {
      method: "POST",
      signal,
      body: JSON.stringify({
        request_id,
        expected_revision,
        command,
        lifetime,
      }),
    },
    transportTimeouts.read,
    ["task_interactions_v1"],
  );

export const taskActivity = (taskId: string, cursor?: string) =>
  json<import("./types").TaskActivityPage>(
    `/api/tasks/${encodeURIComponent(taskId)}/activity${
      cursor ? `?cursor=${encodeURIComponent(cursor)}` : ""
    }`,
    undefined,
    transportTimeouts.read,
    ["task_interactions_v1"],
  );

export function historySearch(filters: HistorySearchFilters, cursor?: string, signal?: AbortSignal): Promise<HistorySearchPage> {
  const params = new URLSearchParams({ query: filters.query, exclude_archived: String(filters.exclude_archived) });
  if (filters.project_id) params.set("project_id", filters.project_id);
  if (filters.kind) params.set("kind", filters.kind);
  if (cursor) params.set("cursor", cursor);
  return json<HistorySearchPage>(`/api/history/search?${params}`, { signal }, transportTimeouts.read, ["history_insights_v1"]);
}

export function historicalSource(key: HistoricalSourceKey, signal?: AbortSignal): Promise<HistoricalSource> {
  const params = new URLSearchParams({ task_id: key.task_id, kind: key.kind, id: key.id });
  if (key.attempt_id !== null) params.set("attempt_id", key.attempt_id);
  return json<HistoricalSource>(`/api/history/source?${params}`, { signal }, transportTimeouts.read, ["history_insights_v1"]);
}

export function usageComparisons(filters: UsageComparisonFilters, cursor?: string, signal?: AbortSignal): Promise<UsageComparisonPage> {
  const params = new URLSearchParams({ group_by: filters.group_by });
  for (const [key, value] of Object.entries(filters)) if (value) params.set(key, value);
  if (cursor) params.set("cursor", cursor);
  return json<UsageComparisonPage>(`/api/history/usage?${params}`, { signal }, transportTimeouts.read, ["history_insights_v1"]);
}

async function requireWorkflowComparisons(signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) throw new DOMException("Request cancelled", "AbortError");
  const descriptor = await negotiate(signal);
  if (signal?.aborted) throw new DOMException("Request cancelled", "AbortError");
  if (!descriptor.supported_features.includes("workflow_comparisons_v1")) {
    throw new ProtocolError(`This service version does not support workflow comparisons. ${PROTOCOL_GUIDANCE}`, "missing_required_feature");
  }
}

export async function workflowComparisons(selection: WorkflowComparisonQuery, signal?: AbortSignal): Promise<WorkflowComparisonPage> {
  await requireWorkflowComparisons(signal);
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(selection)) {
    if (value !== undefined && value !== null && value !== "") params.set(key, value);
  }
  return json<WorkflowComparisonPage>(`/api/history/comparisons?${params}`, { signal }, transportTimeouts.read, ["workflow_comparisons_v1"]);
}

export async function comparisonEvidence(query: ComparisonEvidenceQuery, signal?: AbortSignal): Promise<ComparisonEvidencePage> {
  await requireWorkflowComparisons(signal);
  const params = new URLSearchParams({ selection: query.selection, snapshot: query.snapshot, group: query.group, metric: query.metric });
  if (query.cursor) params.set("cursor", query.cursor);
  const page = await json<ComparisonEvidencePage>(`/api/history/comparisons/evidence?${params}`, { signal }, transportTimeouts.read, ["workflow_comparisons_v1"]);
  if (!Array.isArray(page.rows) || !page.rows.every((row) => comparisonRecipeAttributionIsCurrent(field(row, "recipe_attribution")))) {
    throw new ProtocolError("Saved schedule attribution could not be read. Refresh and apply the comparison again.", "invalid_comparison_attribution");
  }
  return page;
}

export async function recipeScheduleExecutionPreview(_request: import("./types").RecipeSchedulePreviewRequest): Promise<import("./types").RecipeScheduleExecutionPreview> {
  throw new Error("Automatic recipe execution has been retired. Create a draft schedule instead.");
}
async function requireKnowledgeFeature(signal?: AbortSignal): Promise<void> {
  const descriptor = await negotiate(signal);
  if (!descriptor.supported_features.includes("project_knowledge_v1")) throw new ProtocolError(`Reload the dashboard with a service supporting project knowledge. ${PROTOCOL_GUIDANCE}`, "missing_required_feature");
}
async function knowledgeRequest<T>(kind: RequestKind, path: string, body: unknown, id?: string, features: readonly string[] = [], mutationEpoch?: number, signal?: AbortSignal): Promise<T> {
  if (signal?.aborted) throw abortError();
  const epoch = mutationEpoch ?? (kind === "mutation" ? captureMutationEpoch(id) : undefined);
  if (mutationEpoch !== undefined) assertMutationEpoch(mutationEpoch, id);
  await requireKnowledgeFeature(signal);
  const serialized = JSON.stringify(body);
  if (utf8Bytes(serialized) > 32768) throw new Error("Shorten the input or select fewer entries; knowledge requests allow at most 32 KiB.");
  return preserveMutationIdentity(json<T>(path, { method: "POST", body: serialized, signal }, undefined, ["project_knowledge_v1", ...features], id, epoch, kind), id);
}
export async function knowledgeRead<T extends import("./types").KnowledgeRead>(projectId: string, read: T, signal?: AbortSignal): Promise<import("./types").KnowledgeReadResults[T["kind"]]> {
  const result = await knowledgeRequest<import("./types").KnowledgeReadResults[T["kind"]]>("read", "/api/knowledge/read", { project_id: projectId, read }, undefined, [], undefined, signal);
  const omitted = field(result, "sources_omitted");
  if (read.kind === "freshness" && omitted !== undefined) {
    const sources = field(result, "sources");
    const fingerprint = field(result, "fingerprint");
    const restore = field(result, "restore_operation_id");
    if (!nonnegativeInteger(omitted) || omitted === 0 ||
      !Array.isArray(sources) || sources.length !== 0 ||
      field(result, "revision_id") !== read.revision_id ||
      !hasStrings(result, ["check_started_at", "checked_at"]) ||
      typeof fingerprint !== "string" || !fingerprint.trim() ||
      (restore !== undefined && typeof restore !== "string") ||
      !knowledgeFreshnessIsKnown(field(result, "state"))) {
      throw new Error("The service returned unreadable Knowledge freshness. Refresh Knowledge and try again.");
    }
  }
  return result;
}
export async function knowledgePreview(request: import("./types").KnowledgePreviewRequest, signal?: AbortSignal): Promise<import("./types").KnowledgePreview> {
  if (signal?.aborted) throw abortError();
  if (request.selection.length > 16 || !request.selection.every(knowledgeSelectionIsCurrent)) return Promise.reject(new Error("Select at most 16 exact revisions with bounded identifiers and current observation fingerprints."));
  if (request.consumer.kind === "schedule") {
    const descriptor = await negotiate(signal);
    if (!descriptor.supported_features.includes("schedule_execution_authorization_v1")) throw new ProtocolError("This service cannot preview schedule Knowledge. Reload with a supporting service.", "missing_required_feature");
  }
  return knowledgeRequest("read", "/api/knowledge/preview", request, undefined, request.consumer.kind === "schedule" ? ["schedule_execution_authorization_v1"] : [], undefined, signal);
}
export async function knowledgeCommand(request: KnowledgeCommand, mutationEpoch?: number): Promise<KnowledgeCommandResult> {
  if (!knowledgeCommandIsCurrent(request)) throw new Error("Review the exact knowledge request before sending.");
  const id = request.kind === "mutate" ? request.request.operation_id : request.operation_id;
  const result = await knowledgeRequest<unknown>("mutation", "/api/knowledge/command", request, id, [], mutationEpoch);
  if (!knowledgeResultMatches(request, id, result)) {
    throw new ApiError("The service response did not confirm the saved knowledge request.", 200, id, true);
  }
  return result;
}

const knowledgeFreshnessIsKnown = (value: unknown) =>
  value === "verified" || value === "needs_revalidation" ||
  value === "source_unavailable" || value === "user_assertion";

function knowledgeResultMatches(request: KnowledgeCommand, operationId: string, result: unknown): result is KnowledgeCommandResult {
  if (field(result, "operation_id") !== operationId) return false;
  if (request.kind === "revalidate") {
    if (field(result, "kind") === "revalidation_confirmed") {
      const fingerprint = field(result, "fingerprint");
      return field(result, "project_id") === request.project_id &&
        field(result, "entry_id") === request.entry_id &&
        field(result, "revision_id") === request.revision_id &&
        typeof fingerprint === "string" && fingerprint.trim().length > 0;
    }
    const sources = field(result, "sources");
    const restore = field(result, "restore_operation_id");
    return field(result, "revision_id") === request.revision_id &&
      hasStrings(result, ["check_started_at", "checked_at", "fingerprint"]) &&
      knowledgeFreshnessIsKnown(field(result, "state")) &&
      (restore === undefined || typeof restore === "string") &&
      Array.isArray(sources) && sources.every((source: unknown) =>
        hasStrings(source, ["identity_hash", "original_content_hash", "reason"]) &&
        hasNullableString(source, "observed_content_hash") && knowledgeFreshnessIsKnown(field(source, "state"))
      );
  }
  const { mutation, project_id } = request.request;
  const id = field(result, "id");
  if (typeof id !== "string" || !id ||
    (mutation.entry_id !== null && id !== mutation.entry_id) ||
    field(result, "project_id") !== project_id ||
    field(result, "version") !== (mutation.expected_version ?? 0) + 1 ||
    !["latest_draft_id", "approved_revision_id", "archived_at"].every((key) => hasNullableString(result, key))) return false;
  if (mutation.kind === "draft") return !!field(result, "latest_draft_id");
  if (mutation.kind === "approve") {
    return field(result, "approved_revision_id") === mutation.revision_id && field(result, "latest_draft_id") === null;
  }
  return !!field(result, "archived_at");
}

function taskKnowledgeResultMatches(body: Command, result: unknown): boolean {
  if (field(result, "operation_id") !== body.operation_id) return false;
  const request = body.request;
  const entity = field(result, "entity_id");
  if (typeof entity !== "string" || !entity) return false;
  const version = field(result, "version");
  const state = field(result, "state");
  const detail = field(result, "detail");
  const expected = field(request, body.kind === "set_task_knowledge" ? "expected_consumer_version" : "expected_task_version");
  if (!nonnegativeInteger(expected)) return false;
  if (body.kind === "set_task_knowledge") {
    return state === "knowledge_saved" && field(result, "entity_kind") === "task" &&
      entity === field(field(request, "consumer"), "task_id") && version === expected + 1;
  }
  if (field(request, "action") === "save_only") {
    return state === "knowledge_prepared" && field(result, "entity_kind") === "task" &&
      entity === field(request, "task_id") && version === expected &&
      field(detail, "child_attempt_id") === null && nonnegativeInteger(field(detail, "preparation_version"));
  }
  return field(request, "action") === "save_and_continue_rework" &&
    state === (field(request, "continuation_kind") === "terminal_replan" ? "replan_created_pending_quiescence" : "rework_created") &&
    field(result, "entity_kind") === "attempt" &&
    version === expected + 1 && field(detail, "child_attempt_id") === entity &&
    field(detail, "parent_attempt_id") === field(request, "parent_attempt_id") &&
    nonnegativeInteger(field(detail, "preparation_version"));
}
async function knowledgeConversationMutate(operation: Extract<ConversationMutation, { action: "with_knowledge" }>, mutationEpoch?: number): Promise<ConversationMutationResult> {
  const epoch = mutationEpoch ?? captureMutationEpoch(operation.operation_id);
  await requireKnowledgeFeature();
  const response = await preserveMutationIdentity(json<{ result: ConversationMutationResult }>("/api/operation", { method: "POST", body: JSON.stringify({ kind: "conversation", operation }) }, undefined, ["conversation_v1", "project_knowledge_v1"], undefined, epoch, "mutation"), operation.operation_id);
  const result = field(response, "result");
  if (!conversationMutationResultIsCurrent(result)) throw unsupportedMutationResult(operation.operation_id);
  return result;
}
