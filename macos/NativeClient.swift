import AppKit
import Combine
import CryptoKit
import Darwin
import Foundation

enum J: Codable, Equatable, Sendable, ExpressibleByDictionaryLiteral, ExpressibleByArrayLiteral,
        ExpressibleByStringLiteral, ExpressibleByBooleanLiteral, ExpressibleByIntegerLiteral {
    case null, bool(Bool), int(Int64), double(Double), string(String), array([J]), object([String: J])

    init(dictionaryLiteral elements: (String, J)...) { self = .object(Dictionary(elements, uniquingKeysWith: { _, new in new })) }
    init(arrayLiteral elements: J...) { self = .array(elements) }
    init(stringLiteral value: String) { self = .string(value) }
    init(booleanLiteral value: Bool) { self = .bool(value) }
    init(integerLiteral value: Int64) { self = .int(value) }

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let bool = try? value.decode(Bool.self) { self = .bool(bool) }
        else if let integer = try? value.decode(Int64.self) { self = .int(integer) }
        else if let number = try? value.decode(Double.self) { self = .double(number) }
        else if let string = try? value.decode(String.self) { self = .string(string) }
        else if let array = try? value.decode([J].self) { self = .array(array) }
        else { self = .object(try value.decode([String: J].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .null: try value.encodeNil()
        case .bool(let bool): try value.encode(bool)
        case .int(let integer): try value.encode(integer)
        case .double(let number): try value.encode(number)
        case .string(let string): try value.encode(string)
        case .array(let array): try value.encode(array)
        case .object(let object): try value.encode(object)
        }
    }

    subscript(_ key: String) -> J {
        get { fields[key] ?? .null }
        set {
            var object = fields
            object[key] = newValue
            self = .object(object)
        }
    }

    var text: String { if case .string(let value) = self { return value }; return "" }
    var items: [J] { if case .array(let value) = self { return value }; return [] }
    var fields: [String: J] { if case .object(let value) = self { return value }; return [:] }
    var flag: Bool { self == .bool(true) }
    var number: Int64? { if case .int(let value) = self { return value }; return nil }
    var id: String { self["id"].text }
    var isNull: Bool { self == .null }

    fileprivate var isArray: Bool { if case .array = self { return true }; return false }
    fileprivate var isString: Bool { if case .string = self { return true }; return false }
    fileprivate var isBool: Bool { if case .bool = self { return true }; return false }
    fileprivate var present: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    fileprivate var nonnegative: Bool { (number ?? -1) >= 0 }
    fileprivate func has(_ keys: String...) -> Bool { keys.allSatisfy { self[$0].present } }
    fileprivate func oneOf(_ choices: String...) -> Bool { choices.contains(text) }
    fileprivate func matches(_ other: J, _ keys: String...) -> Bool {
        keys.allSatisfy { fields[$0] != nil && fields[$0] == other.fields[$0] }
    }
    fileprivate func nullableStrings(_ keys: String...) -> Bool {
        keys.allSatisfy { fields[$0] != nil && (self[$0].isNull || self[$0].isString) }
    }
    fileprivate func row(_ collection: String, _ id: String) -> J {
        self[collection].items.first { $0.id == id && !id.isEmpty } ?? .null
    }
}

// Keep the original strings for API requests, sorting and identity checks.
extension J {
    var timestampDate: Date? {
        try? Date.ISO8601FormatStyle(includingFractionalSeconds: text.contains(".")).parse(text)
    }

    var localTime: String {
        guard let date = timestampDate else { return text }
        return date.formatted(.dateTime.year().month().day().hour().minute(.twoDigits).second(.twoDigits)
            .timeZone(.specificName(.short)))
    }

    var actorName: String {
        switch text {
        case "human", "authenticated_human", "human_control", "human_rule": return desktopWords(text)
        default: return text
        }
    }

    func displayField(_ key: String) -> String? {
        guard !text.isEmpty else { return nil }
        if key.hasSuffix("_at") || ["scheduled_for_utc", "observed_start", "observed_end"].contains(key) {
            return localTime
        }
        switch key {
        case "actor", "author", "decision_actor": return actorName
        case "phase", "source_phase", "actor_kind", "metric", "stage", "outcome", "classification_reason", "reason_code":
            return desktopWords(text)
        default: return nil
        }
    }
}

// Only translate app-owned identifiers. Notes, model output and raw exports
// must preserve the exact text that was recorded.
func desktopWords(_ code: String) -> String {
    switch code {
    case "awaiting_human_review", "awaiting_human", "workflow.awaiting_human_review": return "awaiting your review"
    case "workflow.awaiting_human_plan_approval": return "awaiting plan approval"
    case "workflow.awaiting_human_implementation_authorization": return "awaiting permission to change files"
    case "restart.awaiting_human_authority", "restart.human_hold": return "restart requires your approval"
    case "restart.human_and_queue_holds": return "restart approval and queue status"
    case "human_control": return "user"
    case "human_rule": return "user-created rule"
    case "human_plan_approval": return "approve plan"
    case "human_implementation_authorization": return "allow file changes"
    case "human_accept_or_rework": return "accept result or request changes"
    case "human_change", "human_changes": return "change requests"
    case "human_guidance_edited": return "guidance updated"
    case "needs_human_review": return "review required"
    case "human_review": return "result review"
    case "human_acceptance_at": return "accepted at"
    case "human_only": return "manual only"
    case "human_annotation": return "task note"
    default:
        let words = code.replacingOccurrences(of: "_", with: " ")
        guard words.contains("human") else { return words }
        return words.replacingOccurrences(of: #"\bhuman\b"#, with: "user", options: .regularExpression)
    }
}

func desktopSegment(_ value: String) -> String {
    let unreserved = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~")
    return value.addingPercentEncoding(withAllowedCharacters: unreserved) ?? ""
}

func desktopPath(_ path: String, _ query: [String: String]) -> String {
    guard !query.isEmpty else { return path }
    return path + "?" + query.keys.sorted().map {
        desktopSegment($0) + "=" + desktopSegment(query[$0] ?? "")
    }.joined(separator: "&")
}

func desktopDigest(_ text: String) -> String {
    SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
}

enum DesktopPage: String, CaseIterable {
    case inbox, board, overview, tickets, decisions, sessions, conversations, projects, providers, history, automation, diagnostics
}

struct DesktopIdentity: Codable, Equatable {
    let instanceKey: String
    let incarnation: String
}

enum DesktopError: LocalizedError {
    case changed, stale, unsupported, invalid, unavailable, tooLarge, storage, pending, uncertain
    case refused(terminal: Bool)

    var errorDescription: String? {
        switch self {
        case .changed: return "The selected service changed. Refresh and check the instance before continuing."
        case .stale: return "This item changed or is no longer available. Refresh and review the current item."
        case .unsupported: return "This service does not support the requested native action. Use Open dashboard for compatibility."
        case .invalid: return "The service returned an unexpected response. Refresh or check for a service update."
        case .unavailable: return "The service did not respond. Check its status and refresh. Open dashboard is available for older services."
        case .tooLarge: return "The request or response exceeds the native size limit. Try a smaller selection or use Open dashboard."
        case .storage: return "LLMRelay could not verify private request storage. Keep the saved files and refresh before making changes."
        case .pending: return "Check the saved request before submitting another change."
        case .uncertain: return "The outcome is uncertain. Refresh and check the saved request before trying again."
        case .refused: return "The service refused this request. Refresh and review the current requirements before continuing."
        }
    }
}

struct DesktopRequest: Codable, Equatable {
    let path: String
    let body: J?

    var kind: String { body?["kind"].text ?? "" }
    // Allow the bounded version, account and usage checks to finish in sequence.
    var commandTimeout: TimeInterval {
        if path == "/api/providers/agy/installation" || kind == "provider_validation_preview" { return 40 }
        return 15
    }
    var operationID: String {
        guard let body else { return "" }
        switch (path, kind) {
        case ("/api/operation", "workflow"): return body["command"]["operation_id"].text
        case ("/api/operation", "conversation"):
            let operation = body["operation"]
            return (operation["action"] == "create_profile" ? operation["input"] : operation)["operation_id"].text
        case ("/api/knowledge/command", "mutate"), ("/api/command", "prepare_next_run_knowledge"):
            return body["request"]["operation_id"].text
        default: return body["operation_id"].text
        }
    }

    var isConversation: Bool { path == "/api/operation" && kind == "conversation" }
    var isRead: Bool {
        guard let body else {
            let route = String(path.prefix { $0 != "?" })
            if ["/api/state", "/api/desktop-target", "/api/restart-preview", "/api/model-catalog",
                "/api/providers/agy/installation", "/api/diagnostics", "/api/diagnostics/runtime-bindings",
                "/api/history/search", "/api/history/source", "/api/history/usage", "/api/history/comparisons",
                "/api/history/comparisons/evidence"].contains(route) { return true }
            let parts = route.split(separator: "/")
            if parts.count == 4 && route.hasPrefix("/api/tasks/") {
                return ["role-preparations", "content", "guidance-reauthorization", "activity"].contains(String(parts[3]))
            }
            return parts.count == 7 && route.hasPrefix("/api/providers/agy/sessions/") && parts.last == "startup"
        }
        if ["/api/permission-coverage", "/api/knowledge/read", "/api/knowledge/preview", "/api/snapshot-diff"].contains(path) { return true }
        guard path == "/api/operation" else { return false }
        if isConversation {
            return body["operation"]["action"].oneOf("workspace_identity", "list", "profiles", "admissions",
                                                     "detail", "messages", "task_sources", "receipt")
        }
        return body["kind"].oneOf("legacy_preview", "snapshot_verify", "transcript", "history_page", "history_export_text",
                                  "history_pane_views", "provider_validation_preview", "provider_validation_inspect")
    }

    func validateMutation() throws {
        guard let body, !kind.isEmpty, !isRead, !body.containsCredentials,
              (!operationID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && operationID.utf8.count <= 128)
                || (path == "/api/operation" && body["kind"].oneOf("provider_validation_cancel", "snapshot_freeze"))
        else { throw DesktopError.unsupported }
        if kind == "snapshot_freeze" {
            guard path == "/api/operation", body.validCheckpointRequest else { throw DesktopError.invalid }
            return
        }
        switch path {
        case "/api/command":
            guard kind != "authorize_recipe_schedule_execution" else { throw DesktopError.unsupported }
        case "/api/knowledge/command":
            guard body["kind"].oneOf("mutate", "revalidate") else { throw DesktopError.unsupported }
        case "/api/operation":
            switch kind {
            case "conversation":
                let op = body["operation"]
                guard op["action"].oneOf("create_profile", "prepare", "probe", "activate", "start", "submit", "steer",
                                         "interrupt_turn", "disconnect_idle", "resume", "reconcile", "with_knowledge")
                else { throw DesktopError.unsupported }
                if op["action"] == "with_knowledge" {
                    guard op["operation"]["action"].oneOf("start", "submit", "steer"),
                          op["operation"]["operation_id"] == op["operation_id"] else { throw DesktopError.invalid }
                }
            case "role_resume", "cmux_view":
                guard body.has("session_id", "expected_epoch") else { throw DesktopError.stale }
            case "check_run":
                guard body.has("attempt_id", "check_id", "expected_candidate_hash"),
                      body["suite_name"].isNull else { throw DesktopError.stale }
            case "switch_role_request":
                guard body["operation_id"].boundedIdentifier else { throw DesktopError.invalid }
            case "workflow", "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume",
                 "cmux_set_keyboard_control", "cmux_discard_unknown", "restart_resume", "legacy_import",
                 "history_pane_open", "provider_validation_start", "provider_validation_cancel",
                 "provider_validation_reconcile": break
            default: throw DesktopError.unsupported
            }
        default: throw DesktopError.unsupported
        }
    }

    func encoded(for identity: DesktopIdentity) throws -> Data {
        guard !identity.instanceKey.isEmpty, !identity.incarnation.isEmpty, path.hasPrefix("/api/"),
              !path.contains("#"), !path.contains("\\"), !path.contains("/../"),
              body == nil || body?.fields.isEmpty == false else { throw DesktopError.invalid }
        let envelope: J = ["incarnation": .string(identity.incarnation), "path": .string(path),
                           "method": body == nil ? "GET" : "POST", "body": body ?? .null]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes, .sortedKeys]
        let data = try encoder.encode(envelope)
        // Reserve space for the CLI's control envelope.
        guard data.count <= 1024 * 1024 - 4096 else { throw DesktopError.tooLarge }
        return data
    }
}

private extension J {
    var containsCredentials: Bool {
        switch self {
        case .array(let elements): return elements.contains { $0.containsCredentials }
        case .object(let object):
            return object.contains { key, value in
                ["password", "access_token", "refresh_token", "api_key", "authorization_header", "client_secret",
                 "token", "session_token", "cookie", "credentials", "private_key", "bootstrap_token"].contains(key.lowercased())
                    || value.containsCredentials
            }
        default: return false
        }
    }
}

struct NativeClient: Sendable {
    static let responseLimit = 16 * 1024 * 1024
    let identity: DesktopIdentity
    let exchange: @Sendable (Data, TimeInterval) async throws -> Data

    func read(_ path: String, body: J? = nil) async throws -> J {
        let request = DesktopRequest(path: path, body: body)
        guard request.isRead else { throw DesktopError.unsupported }
        return try await send(request)
    }

    func send(_ request: DesktopRequest) async throws -> J {
        if !request.isRead { try request.validateMutation() }
        let input = try request.encoded(for: identity)
        try Task.checkCancellation()
        let output = try await exchange(input, request.commandTimeout)
        try Task.checkCancellation()
        return try decode(output, for: request)
    }

    func decode(_ data: Data, for request: DesktopRequest) throws -> J {
        guard data.count <= Self.responseLimit + (data.last == 10 ? 1 : 0) else { throw DesktopError.tooLarge }
        guard let envelope = try? JSONDecoder().decode(J.self, from: data),
              let status = envelope["status"].number, (100...599).contains(status),
              let body = envelope.fields["body"] else { throw DesktopError.invalid }
        guard envelope["instance_key"].text == identity.instanceKey, !identity.instanceKey.isEmpty,
              envelope["incarnation"].text == identity.incarnation, !identity.incarnation.isEmpty else {
            throw DesktopError.changed
        }
        guard status == 200 else {
            if request.isRead {
                if status == 404 || !body["protocol_error"].isNull { throw DesktopError.unsupported }
                throw DesktopError.refused(terminal: false)
            }
            let id = body["operation_id"]
            let exact = id.present && id.text == request.operationID
            let preflight = [400, 401, 403, 413, 415, 422].contains(status) && body.fields["operation_id"] == nil
            let knowledge = request.path == "/api/knowledge/command" && status == 409 && body.fields["operation_id"] == nil
            guard body["error"].present, !request.isConversation,
                  ((body["outcome_unknown"] == false && (exact || knowledge))
                   || (preflight && (body.fields["outcome_unknown"] == nil || body["outcome_unknown"] == false)))
            else { throw DesktopError.uncertain }
            throw DesktopError.refused(terminal: exact && body["terminal_refusal"].flag)
        }
        if request.isRead {
            let value = request.path == "/api/operation" ? body["result"] : body
            guard body.fields["error"] == nil, !value.isNull, value.isArray || !value.fields.isEmpty,
                  request.readMatches(value, identity: identity) else { throw DesktopError.invalid }
            if request.path == "/api/state" { try body.validateSnapshot(identity) }
        } else {
            try request.validateReceipt(body)
        }
        return body
    }
}

private extension DesktopRequest {
    func matchesDiff(_ value: J) -> Bool {
        guard let body, value.has("task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "task_id", "attempt_id", "snapshot_id", "candidate_hash"),
              value.fields["index"] == body["index"] else { return false }
        func valid(_ file: J) -> Bool {
            file["index"].nonnegative && file["path"].present && file["status"].oneOf("added", "deleted", "modified") &&
                file["before_bytes"].nonnegative && file["after_bytes"].nonnegative &&
                ["before_mode", "after_mode"].allSatisfy { file.fields[$0] == .null || file[$0].nonnegative }
        }
        if body["index"].isNull {
            let files = value["files"]
            return files.isArray && files.items.allSatisfy(valid)
                && Set(files.items.compactMap { $0["index"].number }).count == files.items.count
        }
        let file = value["file"], content = value["content"]
        guard valid(file), file["index"] == body["index"] else { return false }
        if content["kind"].oneOf("binary", "too_large") {
            return content["before"].isNull && content["after"].isNull
        }
        return content["kind"] == "text" && ["before", "after"].allSatisfy {
            content[$0].isString && content[$0].text.utf8.count <= 512 * 1024
        }
    }

    func readMatches(_ value: J, identity: DesktopIdentity) -> Bool {
        let route = String(path.prefix { $0 != "?" })
        if route.hasPrefix("/api/tasks/") {
            let parts = route.split(separator: "/")
            guard parts.count == 4, let task = String(parts[2]).removingPercentEncoding else { return false }
            switch parts[3] {
            case "content":
                return value["task_id"].text == task && value.nullableStrings("attempt_id")
                    && value["content_revision"].isString && value["records"].isArray && value["truncated"].isBool
            case "guidance-reauthorization":
                return value["task_id"].text == task && value.has("attempt_id", "plan_hash", "config_revision_id", "policy_hash")
                    && value["expected_version"].nonnegative && value["files"].isArray && value["files"].items.count <= 32
                    && value["files"].items.allSatisfy { $0.has("path", "previous_sha256", "sha256") && $0["content"].isString }
            case "role-preparations": return value.isArray
            case "activity": return value["events"].isArray && value.nullableStrings("next_cursor")
            default: return false
            }
        }
        switch route {
        case "/api/restart-preview":
            return value["decision_schema"] == 1 && value["snapshot"]["notice"].isString && value["sessions"].isArray
                && value["sessions"].items.allSatisfy {
                    $0["decision"].validDecision && $0["can_resume_now"].isBool && $0["could_resume_after_confirmed_shutdown"].isBool
                        && $0["classification"].oneOf("resumable", "fresh_only", "blocked", "uncertain", "awaiting_approval", "complete")
                }
        case "/api/snapshot-diff": return matchesDiff(value)
        case "/api/diagnostics": return value["events"].isArray
        case "/api/diagnostics/runtime-bindings": return value["bindings"].isArray
        case "/api/operation": break
        default: return true
        }
        guard let body else { return false }
        switch kind {
        case "transcript": return value.validTranscript
        case "history_page":
            let epoch = body["transcript_epoch"]
            return epoch.present && value.validTranscript && (value.fields["next_epoch"] == nil || value["next_epoch"] == epoch)
                && value["frames"].items.allSatisfy { $0["gap"].flag ? $0["encoding"] == "utf8" : $0["epoch"] == epoch }
        case "history_export_text":
            return value.matches(body, "session_id", "transcript_epoch") && value["export_hash"].present
                && value["text"].isString && value["high_water_sequence"].nonnegative
        case "history_pane_views":
            return value.isArray && value.items.allSatisfy { $0.matches(body, "session_id", "transcript_epoch") && $0.has("id", "state") }
        case "snapshot_verify": return value.matches(body, "snapshot_id") && value["verified"].isBool
        case "legacy_preview": return value.has("source", "source_hash") && value["source_text"].isString
        case "provider_validation_preview":
            return value.has("preview_hash") && value["checks"].isArray && value["installations"].isArray
                && value["model_calls_required"].nonnegative
        case "provider_validation_inspect": return value.validBatch && value["id"] == body["batch_id"]
        case "conversation":
            let op = body["operation"]
            switch op["action"].text {
            case "workspace_identity":
                return value.matches(op, "project_id") && value["storage_scope"].text == identity.instanceKey
            case "list", "profiles", "admissions":
                return value["items"].isArray && value["items"].items.count <= 50 && value.nullableStrings("next_cursor")
                    && value["items"].items.allSatisfy {
                        $0["id"].present && (op["action"] == "admissions" || $0.matches(op, "project_id"))
                    }
            case "detail":
                let current = value["conversation"]
                return current.matches(op, "project_id") && current["id"] == op["conversation_id"] && current.has("generation", "state")
                    && value["unresolved_operation"].isBool && value["has_more"].isBool && value["next_after"].nonnegative
                    && value["requests"].isArray && value["events"].isArray && value["events"].items.count <= 50
            case "messages":
                return value["messages"].isArray && value["through_sequence"].nonnegative && value["messages"].items.allSatisfy {
                    $0.has("id", "content_hash", "coverage") && $0["text"].isString && $0["selectable"].isBool
                        && $0["source"].matches(op, "conversation_id")
                }
            case "task_sources": return value.matches(op, "project_id", "task_id")
            case "receipt":
                return value.matches(op, "operation_id", "request_hash") && value["found"].isBool
                    && value["error"].isNull && !value["outcome_unknown"].flag
                    && (value["retained_uncertainty_session_id"].isNull || value["retained_uncertainty_session_id"].present)
                    && value.nullableStrings("kind", "delivery_state", "conversation_id", "generation",
                                             "profile_revision_id", "admission_id", "state", "quiescence")
            default: return false
            }
        default: return false
        }
    }

    func validateReceipt(_ response: J) throws {
        guard let body, !response["outcome_unknown"].flag, response.fields["error"] == nil else {
            throw DesktopError.uncertain
        }
        let result = path == "/api/knowledge/command" ? response : response["result"]
        guard !result["outcome_unknown"].flag, result["error"].isNull else { throw DesktopError.uncertain }
        if kind == "check_run" && result["state"] == "rejected" {
            guard result.has("reason", "operation_id"), result["operation_id"].text == operationID,
                  result["proven_nondelivery"].flag else { throw DesktopError.uncertain }
            throw DesktopError.refused(terminal: true)
        }
        guard !result.fields.isEmpty,
              result.fields["operation_id"] == nil || result["operation_id"].text == operationID
                || kind == "provider_validation_cancel" else { throw DesktopError.uncertain }
        let valid: Bool
        switch path {
        case "/api/command": valid = commandMatches(body, result)
        case "/api/knowledge/command": valid = knowledgeMatches(body, result)
        case "/api/operation": valid = operationMatches(body, result)
        default: valid = false
        }
        if !valid { throw DesktopError.uncertain }
    }

    func operationMatches(_ request: J, _ result: J) -> Bool {
        let state = result["state"]
        let exact = !operationID.isEmpty && result["operation_id"].text == operationID
        switch kind {
        case "workflow":
            return commandMatches(request["command"], result)
        case "conversation":
            let op = request["operation"]
            if op["action"] == "reconcile" {
                return result.matches(op, "conversation_id") && result["reservation"] == "released"
                    && result["process_quiescence"] == "verified" && result["replayed"] == false
            }
            guard state.present, state != "refused" else { return false }
            switch op["action"].text {
            case "create_profile":
                let profile = result["profile"]
                return state == "saved" && profile.has("id", "profile_hash", "instructions_hash")
                    && profile.matches(op["input"], "project_id", "execution_config_revision_id", "model", "effort", "instructions")
            case "prepare": return state == "prepared" && result["admission_id"].present
            case "activate": return state == "active" && result.matches(op, "admission_id")
            default:
                let input = op["action"] == "with_knowledge" ? op["operation"] : op
                return (input["conversation_id"].isNull || result.matches(input, "conversation_id"))
                    && (input["expected_generation"].isNull || result["generation"].isNull || result["generation"] == input["expected_generation"])
                    && (input["expected_session_id"].isNull || result["session_id"].isNull || result["session_id"] == input["expected_session_id"])
                    && result["conversation_id"].present
            }
        case "provider_validation_start": return exact && result.validBatch
        case "provider_validation_cancel": return result.validBatch && result["id"] == request["batch_id"]
        case "provider_validation_reconcile":
            if result["outcome"] == "closed_without_start" { return exact && result["closed_at"].present }
            return result["outcome"] == "started" && result["batch"].validBatch
                && result["batch"]["operation_id"].text == operationID
        case "history_pane_open":
            let view = result["view"]
            return result["message"].isString && view["operation_id"].text == operationID
                && view.matches(request, "session_id", "transcript_epoch")
                && view.has("id", "service_boot_id", "created_at", "updated_at")
                && view["state"].oneOf("reserved", "opened", "unknown", "failed", "closed")
                && view["retry_allowed"].isBool && view["high_water_sequence"].nonnegative
                && view.nullableStrings("role_generation_id", "export_hash", "workspace_id", "surface_id", "failure_reason")
        case "cmux_view", "cmux_set_keyboard_control", "cmux_discard_unknown":
            return cmuxMatches(request, result)
        case "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume", "role_resume":
            let launch = result["launch"], process = result["process"], status = result["status"]
            guard exact, result.has("session_id", "task_id", "attempt_id", "role_generation_id"),
                  launch.has("provider", "role", "model"), process.has("native_start_marker", "observed_started_at"),
                  (process["pid"].number ?? 0) > 0, (process["process_group_id"].number ?? 0) > 0 else { return false }
            if kind == "role_resume" {
                return status.oneOf("running_resumed", "running_resumed_unverified") && result.matches(request, "session_id")
            }
            guard launch.matches(request, "role") else { return false }
            if kind == "trip_setup_dispatch" { return status == "running" && result.matches(request, "attempt_id") }
            let expected: J = kind == "runtime_probe_launch" ? "running" : "running_resumed_unverified"
            return status == expected && result["admission_id"].present && result.matches(request, "admission_id")
        case "restart_resume":
            let selected = request["session_ids"]
            let mode: J = selected.isNull ? "eligible" : "selected"
            guard exact, result["mode"] == mode, state.oneOf("admitting", "resumed", "queued", "completed"),
                  ["selected_ids", "queued_ids", "omitted_ids"].allSatisfy({ key in
                    result[key].isArray && result[key].items.allSatisfy { $0.present }
                  }), result["omitted_count"].nonnegative, result["outcomes"].isArray,
                  result["outcomes"].items.allSatisfy({ $0.has("session_id", "state") }) else { return false }
            if selected.isNull { return true }
            let requested = Set(selected.items.map(\.text))
            let included = Set(result["selected_ids"].items.map(\.text) + result["queued_ids"].items.map(\.text))
                .union(result["outcomes"].items.map { $0["session_id"].text })
            return selected.isArray && included.isSubset(of: requested)
                && requested.isSubset(of: included.union(result["omitted_ids"].items.map(\.text)))
        case "legacy_import":
            return exact && result["imported"].flag && result.matches(request, "project_id")
                && result["source_hash"].present && result["source_hash"] == request["expected_source_hash"]
                && result["task_id"].present && result["source"].text.hasPrefix("/")
        case "switch_role_request":
            return result["operation_id"].matchesIdentifier(request["operation_id"]) && state == "stopping_old"
                && result["intent_id"].boundedIdentifier
        case "check_run":
            // The response's check_id identifies the run.
            return exact && result.matches(request, "attempt_id") && result.has("check_id", "candidate_hash", "selected_check_id")
                && result["selected_check_id"] == request["check_id"]
                && result["candidate_hash"] == request["expected_candidate_hash"]
                && (state == "running" || result["passed"].isBool)
        case "snapshot_freeze":
            return request.validCheckpointRequest && result.fields["operation_id"] == nil
                && result["snapshot_id"].boundedIdentifier && result["kind"] == request["snapshot_kind"]
                && result["attempt_id"].matchesIdentifier(request["attempt_id"])
                && result["source_role_generation_id"].matchesIdentifier(request["expected_generation_id"])
                && result["manifest_hash"].text.utf8.count == 64 && result["manifest_hash"].isDigest
        default: return false
        }
    }

    func cmuxMatches(_ request: J, _ result: J) -> Bool {
        let state = result["state"], surface = result["surface"]
        guard result["message"].isString else { return false }
        if !surface.isNull {
            guard surface.has("id", "task_workspace_id", "updated_at"),
                  surface["binding"].matches(request, "session_id"),
                  surface["surface_state"].oneOf("opening", "open", "failed", "unknown", "lost", "retired"),
                  surface["attachment_state"].oneOf("pending", "live", "ended", "failed"),
                  surface["desired_input_state"].oneOf("view_only", "control"),
                  surface["actual_input_state"].oneOf("view_only", "control", "blocked", "lost"),
                  ["binding_revision", "control_revision", "applied_revision"].allSatisfy({ surface[$0].nonnegative })
            else { return false }
        }
        if kind == "cmux_view" {
            guard result["retry_available"].isBool,
                  state.oneOf("pending", "control", "view_only", "blocked", "unknown", "unknown_live", "lost", "failed", "recorded_output"),
                  surface.isNull || surface["binding"]["transcript_epoch"] == request["expected_epoch"] else { return false }
            let page = result["recorded_output"]
            if page.isNull { return state != "recorded_output" && (!state.oneOf("control", "view_only") || !surface.isNull) }
            return page.validTranscript
        }
        guard surface["id"].present, surface["id"] == request["surface_route_id"] else { return false }
        if kind == "cmux_discard_unknown" {
            return state == "failed" && result["retry_available"].isBool && result["recorded_output"].isNull
        }
        return state.oneOf("pending", "control", "view_only", "blocked", "retired")
    }

    func commandMatches(_ command: J, _ result: J) -> Bool {
        let entity = result["entity_id"], type = result["entity_kind"], state = result["state"]
        let version = result["version"], detail = result["detail"]
        guard result.has("operation_id", "entity_kind", "entity_id", "state"),
              result["operation_id"].text == operationID, version.isNull || version.nonnegative else { return false }
        if type == "task", command["task_id"].present, command["task_id"] != entity { return false }
        if type == "project", command["project_id"].present, command["project_id"] != entity { return false }
        let advanced = version.follows(command["expected_version"])
        let task = type == "task" && entity == command["task_id"]
        switch command["kind"].text {
        case "control":
            guard task, advanced else { return false }
            switch command["action"].text {
            case "run_next": return state.oneOf("run_next_requested", "control_requested")
            case "continue": return state.oneOf("continued", "main_resume_failure_released", "control_requested")
            case "continue_manager": return state == "manager_stop_released"
            case "stop_manager": return state == "manager_stop_held"
            case "change_manager_interrupt": return state == "manager_change_interrupt_requested"
            case "change_manager_safe_boundary": return state == "manager_change_waiting_safe_boundary"
            case "pause_after_role", "pause_now", "retry", "cancel", "checkpoint_switch": return state == "control_requested"
            default: return false
            }
        case "apply_transition":
            return task && advanced && state.oneOf("transitioned_plan_review", "transitioned_code_review",
                                                    "transitioned_final_review", "transitioned_human_review")
        case "dismiss_native_prompt":
            return type == "session" && entity == command["session_id"] && version.isNull && state == "native_prompt_dismissed"
        case "stop_failed_session":
            return type == "session" && entity == command["session_id"] && version.follows(command["expected_task_version"])
                && detail["control_id"].present && state.oneOf("stop_requested", "stop_already_requested", "stop_recovery_required")
        case "retry_graceful_stop", "force_stop_exact_process":
            let requested: J = kind == "retry_graceful_stop" ? "graceful_stop_retried" : "force_stop_requested"
            return type == "session" && entity == command["session_id"] && version == command["expected_version"]
                && detail["action"] == command["kind"] && detail["automatic"] == false
                && (state == "stop_recovery_required" || (state == requested && detail["quiescence_required"].flag
                    && detail["replacement_or_resume"] == false))
        case "set_auto_resume":
            return type == "instance_settings" && entity == "local" && advanced && command["enabled"].isBool
                && state == (command["enabled"].flag ? "auto_resume_enabled" : "auto_resume_disabled")
        case "decide_permission":
            guard type == "permission_request", entity == command["request_id"], version.follows(command["expected_revision"]),
                  detail["human_only"].flag, (command["decision"] == "always_approve") == detail["matching_rule_id"].present
            else { return false }
            switch command["decision"].text {
            case "always_approve": return state == "approved_rule"
            case "approve_once": return state == "approved_once"
            case "deny": return state == "denied"
            default: return false
            }
        case "revoke_permission_rule":
            return type == "permission_rule" && entity == command["rule_id"] && version.follows(command["expected_revision"])
                && state == "revoked" && detail["future_decisions_only"].flag
        case "abandon_unconfirmed_guidance":
            return type == "guidance_message" && entity == command["guidance_id"] && advanced && state == "guidance_delivery_abandoned"
        case "cancel_stale_restart_candidate":
            return type == "restart_candidate" && entity == command["session_id"] && advanced && state == "restart_candidate_cancelled"
        case "trip": return setupMatches(command, result)
        case "add_project": return type == "project" && state == "created" && version == 1
        case "relink_project", "update_project_settings", "upsert_check_suite", "remove_check_suite", "set_queue_paused":
            guard type == "project", entity == command["project_id"], advanced else { return false }
            switch command["kind"].text {
            case "relink_project": return state == "relinked"
            case "update_project_settings": return state == "settings_updated"
            case "upsert_check_suite": return state == "check_suite_updated"
            case "remove_check_suite": return state == "check_suite_removed"
            default: return command["paused"].isBool && state == (command["paused"].flag ? "paused" : "running")
            }
        case "set_project_workflow_default":
            return type == "project_workflow_default" && entity == command["project_id"] && advanced
                && state == command["family"] && state.oneOf("single_agent", "trip")
        case "save_execution_configuration":
            return type == "execution_configuration" && state == "saved" && version.follows(command["expected_revision"])
                && detail["content_hash"].present
        case "save_agent_profile":
            guard type == "agent_profile", detail["profile_revision_id"].present else { return false }
            if command["profile_id"].isNull { return state == "created" && version == 1 }
            return entity == command["profile_id"] && advanced && state.oneOf("renamed", "revised")
        case "prepare_profile_admission", "probe_profile_admission", "activate_profile_admission":
            guard type == "profile_admission", result.fields["version"] == J.null else { return false }
            if command["kind"] == "prepare_profile_admission" { return state.oneOf("pending", "activated") }
            guard entity == command["admission_id"] else { return false }
            if command["kind"] == "activate_profile_admission" { return state == "activated" }
            return state == "probe_queued" && detail["probe_task_id"].present
        case "upsert_task_recipe", "upsert_single_agent_recipe", "upsert_profile_set", "upsert_recipe_schedule",
             "archive_task_recipe", "archive_profile_set", "archive_recipe_schedule", "pause_recipe_schedule",
             "resume_recipe_schedule", "create_draft_from_recipe":
            return recipeMatches(command, result)
        case "create_task":
            guard type == "task" else { return false }
            if kind == "workflow" {
                if command["selection"].isNull { return version == 1 && state == "created" && detail["family"] == "trip" }
                return version == 2 && state == "created" && detail.matches(command["selection"], "family")
            }
            return version == 1 && (command["ready"].flag
                ? state.oneOf("ready", "profile_pending", "start_baseline_stale") : state == "backlog")
        case "update_task": return task && advanced && state.oneOf("updated", "profile_pending", "admission_invalidated")
        case "set_task_workflow": return task && advanced && state.oneOf("selected", "selection_changed_make_ready_again")
        case "archive": return task && advanced && state == "archived"
        case "restore": return task && advanced && state == "restored"
        case "normalize_legacy_task": return task && advanced && state == "legacy_task_normalized"
        case "delete_draft_task": return task && advanced && state == "draft_deleted"
        case "make_ready":
            return task && advanced && state == "ready"
                && detail["checkout_authorization"]["scope_hash"] == command["checkout_authorization"]["scope_hash"]
        case "add_dependency": return task && advanced && state == "dependency_added"
        case "remove_dependency": return task && advanced && state == "dependency_removed"
        case "record_integration": return task && advanced && state == "integration_recorded"
        case "set_role_settings":
            return task && advanced && state.oneOf("settings_pending_project_activation", "settings_pending_next_invocation")
        case "activate_task_profile":
            return task && advanced && state.oneOf("task_profile_activated", "replacement_eligible_at_safe_boundary")
                && detail.matches(command, "role", "settings_revision")
        case "retry_workspace_reservation", "cancel_workspace_reservation":
            guard type == "workspace", entity == command["workspace_id"], detail.matches(command, "attempt_id") else { return false }
            if state.oneOf("workspace_recovery_stale", "workspace_recovery_required") {
                return detail.matches(command, "task_id") && detail["reason"].present && detail["worktree_deleted"] == false
                    && (version.isNull || version == command["expected_version"])
            }
            guard detail["workspace_path"].present else { return false }
            if command["kind"] == "retry_workspace_reservation" { return state == "workspace_reservation_recovered" }
            return state == "workspace_reservation_cancelled" && advanced && detail["worktree_deleted"] == false
        case "resolve_recovery":
            guard type == "attempt", entity == command["attempt_id"], advanced else { return false }
            switch command["decision"].text {
            case "cancel": return state == "recovery_cancelled"
            case "retry_materialization": return state == "materialization_retry_reserved"
            case "retry_failed_step": return state == "failed_step_released"
            case "confirm_quiescent": return state.oneOf("recovery_quiescence_confirmed", "recovery_identity_confirmed_more_pending")
            default: return false
            }
        case "release_provider_failure_hold":
            guard type == "provider_failure_hold", entity == command["hold_id"] else { return false }
            if state == "released" { return version.follows(command["expected_task_version"]) }
            return state.oneOf("already_released", "expired", "superseded") && version == command["expected_task_version"]
        case "approve_plan": return task && advanced && state == "plan_approved"
        case "extend_review_budget": return task && advanced && state == "review_budget_extended"
        case "verify_main_checkout":
            return task && state == "main_verification_requested" && version == command["expected_version"]
                && detail["actor"] == (command.fields["role"] ?? "single_agent") && !detail["authorization"].isNull
        case "accept_result": return task && advanced && state == "accepted"
        case "human_review", "request_rework", "replan_missing_checks", "replan_after_terminal_review":
            if command["kind"] == "human_review" && command["decision"] == "accept" {
                return task && advanced && state == "accepted"
            }
            guard type == "attempt", command["attempt_id"].present else { return false }
            if state == "knowledge_hold" { return entity == command["attempt_id"] && version == command["expected_version"] }
            let replan = command["kind"].oneOf("replan_missing_checks", "replan_after_terminal_review")
            let expected: J = replan ? "replan_created_pending_quiescence" : "rework_created"
            return state == expected && advanced && entity != command["attempt_id"]
                && (detail.fields["parent_attempt_id"] == nil || detail["parent_attempt_id"] == command["attempt_id"])
                && (detail.fields["child_attempt_id"] == nil || detail["child_attempt_id"] == entity)
        case "resume_run":
            return type == "session" && entity == command["session_id"] && state == "resume_reserved"
                && version.nonnegative && (advanced || version == command["expected_version"])
                && detail.matches(command, "attempt_id", "session_id") && detail["prior_transcript_epoch"] == command["transcript_epoch"]
                && detail["transcript_epoch"].present && detail["transcript_epoch"] != command["transcript_epoch"]
                && detail["automatic"] == false
        case "authorize_check":
            return type == "check_authorization" && state == command["decision"] && detail.matches(command, "attempt_id", "check_id")
        case "add_task_comment": return type == "comment" && state == "comment_added"
        case "guidance": return task && advanced && state == "guidance_queued"
        case "edit_guidance", "cancel_guidance":
            let expected: J = command["kind"] == "edit_guidance" ? "guidance_edited" : "guidance_cancelled"
            return type == "guidance" && entity == command["guidance_id"] && advanced && state == expected
                && detail["message_revision"].follows(command["expected_revision"])
        case "set_task_knowledge", "prepare_next_run_knowledge":
            let input = command["request"]
            if kind == "set_task_knowledge" {
                return state == "knowledge_saved" && type == "task" && entity == input["consumer"]["task_id"]
                    && version.follows(input["expected_consumer_version"])
            }
            let previous: J = input["expected_preparation_version"].isNull ? 0 : input["expected_preparation_version"]
            guard detail["preparation_version"].follows(previous), input["expected_task_version"].nonnegative else { return false }
            if input["action"] == "save_only" {
                return state == "knowledge_prepared" && type == "task" && entity == input["task_id"]
                    && version == input["expected_task_version"] && detail["child_attempt_id"].isNull
            }
            let expected: J = input["continuation_kind"] == "terminal_replan" ? "replan_created_pending_quiescence" : "rework_created"
            return input["action"] == "save_and_continue_rework" && state == expected && type == "attempt"
                && version.follows(input["expected_task_version"]) && detail["child_attempt_id"] == entity
                && detail.matches(input, "parent_attempt_id")
        case "reauthorize_attempt_guidance":
            return type == "attempt" && entity == command["attempt_id"] && state == "guidance_reauthorized"
                && version.follows(command["expected_version"]) && detail["task_version"] == command["expected_version"]
                && detail.matches(command, "attempt_id", "plan_hash", "config_revision_id", "files")
                && detail["previous_policy_hash"] == command["policy_hash"] && detail["approved_at"].present
                && detail["policy_hash"].isDigest
        case "request_recipe_schedule_occurrence_stop", "stop_recipe_schedule_occurrence":
            let intent = kind == "request_recipe_schedule_occurrence_stop"
            let key = intent ? "intent" : "binding"
            return type == "recipe_schedule_occurrence" && entity == command[key]["occurrence_id"]
                && state == "stop_requested" && version == (intent ? command[key] : command)["expected_version"]
                && detail.matches(command, key)
        default: return false
        }
    }

    func recipeMatches(_ command: J, _ result: J) -> Bool {
        let type = result["entity_kind"], state = result["state"], version = result["version"]
        let detail = result["detail"], key: String
        switch command["kind"].text {
        case "create_draft_from_recipe":
            return type == "task" && state == "backlog" && (version == 1 || version == 2)
        case "upsert_profile_set", "archive_profile_set":
            guard type == "profile_set" else { return false }
            key = "profile_set_id"
        case "upsert_task_recipe", "upsert_single_agent_recipe", "archive_task_recipe":
            guard type == "recipe" else { return false }
            key = "recipe_id"
        default:
            guard type == "recipe_schedule" else { return false }
            key = "schedule_id"
        }
        let creating = command[key].isNull
        if creating {
            guard command["kind"].text.hasPrefix("upsert_"), command["expected_version"].isNull, version == 1 else { return false }
        } else {
            guard result["entity_id"] == command[key], version.follows(command["expected_version"]) else { return false }
        }
        switch command["kind"].text {
        case "upsert_profile_set", "upsert_task_recipe", "upsert_single_agent_recipe":
            return state == "saved" && detail["revision_id"].present && detail["revision"] == version
        case "upsert_recipe_schedule": return state == "paused" || (!creating && state == "enabled")
        case "pause_recipe_schedule": return state == "paused"
        case "resume_recipe_schedule": return state == "enabled"
        default: return state == "archived"
        }
    }

    func setupMatches(_ command: J, _ result: J) -> Bool {
        let entity = result["entity_id"], type = result["entity_kind"], state = result["state"]
        let detail = result["detail"], action = command["action"].text
        let version = result["version"], advanced = version.follows(command["expected_task_version"])
        switch action {
        case "migrate_attempt":
            return type == "attempt" && entity == command["attempt_id"] && state == "migration_review_required"
                && detail["policy_materialized"].flag && (advanced || version == command["expected_task_version"])
        case "authorize_check":
            return type == "check_authorization" && entity == command["check_id"] && state == command["decision"]
                && detail.matches(command, "attempt_id", "exact_command_hash", "lifetime") && detail["source"] == "service_check"
                && (command["lifetime"] == "family") == detail["matching_rule_id"].present
        case "revoke_check_permission_rule":
            return type == "check_permission_rule" && entity == command["rule_id"] && state == "revoked"
                && version.follows(command["expected_revision"]) && detail["source"] == "service_check"
                && detail["future_reservations_only"].flag
        case "authorize_implementation", "authorize_additional_explorer":
            guard type == "task", entity == command["task_id"], advanced, detail.matches(command, "attempt_id") else { return false }
            if action == "authorize_implementation" {
                return state == "implementation_authorized" && detail.matches(command, "plan_hash") && detail["structured_plan_id"].present
            }
            return state == "additional_explorer_authorized" && detail["stage"] == "rescue" && detail["allowance"] == 1
        case "extend_review_budget":
            return type == "task" && entity == command["task_id"] && advanced && state == "review_budget_extended"
        case "authorize_final_repair_recheck":
            return type == "attempt" && entity == command["attempt_id"] && advanced && state == "final_repair_recheck_authorized"
        default: break
        }
        guard case .object = detail, result.fields["version"] != nil,
              result["version"].isNull || result["version"].nonnegative else { return false }
        let setup = type == "trip_setup" && entity == command["setup_operation_id"]
        let admission = type == "runtime_admission" && entity == command["admission_id"]
        switch action {
        case "inspect_project", "adopt_installation":
            let expected: J = action == "inspect_project" ? "trip_inspected" : "trip_adopted"
            return type == "project" && entity == command["project_id"] && state == expected
        case "begin_setup":
            return type == "trip_setup" && state == "discovery_ready" && detail["setup_operation_id"] == entity
                && detail.matches(command, "project_id")
        case "save_setup_draft", "revise_setup_draft":
            guard version == command["expected_project_version"],
                  detail["proposal_hash"].isDigest, detail["approved_preimages_hash"].isDigest else { return false }
            if action == "save_setup_draft" { return setup && state == "draft_saved" }
            return type == "trip_setup" && state == "revision_draft_saved" && entity != command["setup_operation_id"]
                && detail["supersedes_setup_operation_id"] == command["setup_operation_id"]
        case "stop_setup_manager":
            return setup && state.oneOf("manager_interrupt_requested", "manager_quiescent", "manager_stop_held", "manager_signal_delivery_failed")
        case "change_setup_manager":
            return type == "trip_setup" && state == "manager_replacement_ready"
                && detail["source_setup_operation_id"] == command["setup_operation_id"]
        case "authorize_setup_probes": return setup && state.oneOf("probes_authorized", "preflight_complete")
        case "prepare_runtime_admission":
            let profiles = detail["profiles"].items
            let fresh = profiles.filter { !$0["already_supported"].flag }.count
            guard type == "runtime_admission", entity == detail["admission_id"], detail["scope_hash"].isDigest,
                  !profiles.isEmpty, profiles.allSatisfy({ $0["role"].present && $0["already_supported"].isBool }),
                  detail["fresh_call_count"].number == Int64(fresh), state == (fresh == 0 ? "ready" : "pending_approval")
            else { return false }
            return command["role"].isNull || (profiles.count == 1 && profiles[0].matches(command, "role"))
        case "authorize_runtime_admission": return admission && state == "authorized" && detail.matches(command, "scope_hash")
        case "publish_runtime_proof": return admission && state.oneOf("proof_published", "ready") && detail.matches(command, "role")
        case "finalize_installation": return setup && state == "installation_finalized"
        case "authorize_installation": return setup && state == "installation_authorized"
        case "apply_installation", "recover_installation": return setup && state == "activated"
        default: return false
        }
    }

    func knowledgeMatches(_ command: J, _ result: J) -> Bool {
        guard result["operation_id"].text == operationID else { return false }
        if kind == "revalidate" {
            guard result.matches(command, "revision_id"), result["fingerprint"].present else { return false }
            if result["kind"] == "revalidation_confirmed" { return result.matches(command, "project_id", "entry_id") }
            return result.has("check_started_at", "checked_at") && result["state"].validFreshness
                && result["sources"].isArray && result["sources"].items.allSatisfy {
                    $0.has("identity_hash", "original_content_hash", "reason") && $0["state"].validFreshness
                        && $0.nullableStrings("observed_content_hash")
                }
        }
        let input = command["request"], mutation = input["mutation"]
        let previous: J = mutation["expected_version"].isNull ? 0 : mutation["expected_version"]
        guard result["id"].present, mutation["entry_id"].isNull || result["id"] == mutation["entry_id"],
              result.matches(input, "project_id"), result["version"].follows(previous),
              result.nullableStrings("latest_draft_id", "approved_revision_id", "archived_at") else { return false }
        switch mutation["kind"].text {
        case "draft": return result["latest_draft_id"].present
        case "approve": return result["approved_revision_id"] == mutation["revision_id"] && result["latest_draft_id"].isNull
        case "archive": return result["archived_at"].present
        default: return false
        }
    }
}

private extension J {
    var isDigest: Bool { text.range(of: "^[a-f0-9]{64}$", options: .regularExpression) != nil }

    var boundedIdentifier: Bool {
        !text.isEmpty && text.utf8.count <= 128
            && text.rangeOfCharacter(from: CharacterSet.whitespacesAndNewlines.union(.controlCharacters)) == nil
    }

    func matchesIdentifier(_ expected: J) -> Bool {
        expected.boundedIdentifier && text.utf8.elementsEqual(expected.text.utf8)
    }

    var validCheckpointRequest: Bool {
        fields.count == 4 && self["kind"] == "snapshot_freeze" && self["snapshot_kind"] == "checkpoint"
            && self["attempt_id"].boundedIdentifier && self["expected_generation_id"].boundedIdentifier
    }

    func follows(_ previous: J) -> Bool {
        guard let number, number > 0 else { return false }
        return previous.number == number - 1
    }

    var validFreshness: Bool { oneOf("verified", "needs_revalidation", "source_unavailable", "user_assertion") }

    var validTranscript: Bool {
        self["frames"].isArray && self["next_sequence"].nonnegative && self["has_more"].isBool
            && self["frames"].items.allSatisfy {
                $0.has("epoch", "captured_at") && $0["data"].isString && $0["encoding"].oneOf("base64", "utf8")
                    && $0["sequence"].nonnegative && $0["gap"].isBool
            }
    }

    var validBatch: Bool {
        has("id", "operation_id", "created_at", "updated_at") && nullableStrings("finished_at")
            && self["state"].oneOf("running", "cancel_requested", "finished", "cancelled")
            && self["model_calls_authorized"].isBool && self["max_model_calls"].nonnegative
            && self["checks"].isArray && self["checks"].items.allSatisfy {
                $0.has("id", "updated_at") && $0["model"].isString && $0["effort"].isString
                    && $0["provider"].oneOf("codex", "claude", "agy")
                    && $0["ordinal"].nonnegative && $0["reused_proof"].isBool
                    && $0.nullableStrings("reason", "proof_observed_at", "proof_expires_at")
                    && $0["state"].oneOf("pending", "reserved", "running", "succeeded", "failed",
                                         "delivery_unknown", "cancel_requested", "cancelled", "skipped")
            }
    }
}

private extension J {
    func validateSnapshot(_ identity: DesktopIdentity) throws {
        guard self["incarnation"].text == identity.incarnation else { throw DesktopError.changed }
        let revision = self["revision"].text
        guard self["schema"] == 8, identity.incarnation.utf8.count <= 128,
              let cursor = Int64(revision), cursor >= 0, String(cursor) == revision else { throw DesktopError.invalid }
        let lists = ["projects", "tasks", "active_sessions", "attention", "task_actions", "permission_requests",
                     "permission_rules", "trip_setups", "trip_explorer", "trip_lanes", "trip_checks", "trip_task_verification",
                     "decisions", "continuation_actions", "recovery", "profile_sets", "task_recipes", "recipe_schedules",
                     "production_role_restrictions", "capabilities", "controls", "guidance", "check_suites", "checks",
                     "switches", "history", "restart_candidates", "workflow_execution"]
        guard lists.allSatisfy({ self[$0].isArray }) else { throw DesktopError.invalid }
        for key in ["projects", "tasks", "active_sessions", "attention", "permission_requests"] {
            var seen = Set<String>()
            guard self[key].items.allSatisfy({ $0["id"].present && seen.insert($0.id).inserted }) else {
                throw DesktopError.invalid
            }
        }
        let projects = Set(self["projects"].items.map(\.id))
        guard self["projects"].items.allSatisfy({
            $0.has("display_name", "repository_path") && $0["version"].nonnegative && $0["queue_paused"].isBool
        }), self["tasks"].items.allSatisfy({ task in
            let workflow = task["workflow"]
            return projects.contains(task["project_id"].text) && task.has("title", "lifecycle")
                && task["version"].nonnegative && task["archived"].isBool && task["can_archive"].isBool
                && (task["draft_deletion"].isNull || task["draft_deletion"]["allowed"].isBool)
                && (workflow.isNull || (workflow["family"].oneOf("trip", "single_agent")
                    && workflow["admission_state"].oneOf("draft", "admitted", "invalidated")
                    && workflow["selection_revision"].nonnegative && workflow["check_ids"].isArray))
        }), self["active_sessions"].items.allSatisfy({
            $0.has("role_generation_id", "attempt_id", "task_id", "provider", "status")
                && ($0["transcript_epoch"].isNull || $0["transcript_epoch"].isString)
        }), self["decisions"].items.allSatisfy({ $0.validDecision }),
        self["provider_validation"]["batches"].isArray, self["provider_validation"]["proofs"].isArray,
        self["provider_validation"]["batches"].items.allSatisfy({ $0.validBatch }) else { throw DesktopError.invalid }

        var tasksByAttention = [String: String]()
        for item in self["attention"].items {
            guard item.has("title", "category"), item["reason"].isString, item["held_tasks"].isArray,
                  item.fields["target"] != nil, item["target"].isNull || item["target"].destination != nil,
                  item["action"].has("kind", "label") else { throw DesktopError.invalid }
            tasksByAttention[item.id] = item["target"]["task_id"].text
        }
        for action in self["task_actions"].items {
            let ids = action["item_ids"].items
            guard action.has("task_id", "item_id"), ids.first == action["item_id"],
                  ids.allSatisfy({ tasksByAttention[$0.text] == action["task_id"].text }) else { throw DesktopError.invalid }
        }
    }

    var validDecision: Bool {
        let action = self["next_action"], controls = self["control_policy"]["allowed_controls"]
        return self["decision_schema"] == 1 && self["reason_code"].isString
            && self["disposition"].oneOf("ready", "waiting", "held", "retry_deferred", "terminal")
            && self["ownership"]["owner"].oneOf("service", "human", "provider", "external")
            && !self["subject"].isNull && controls.isArray && controls.items.allSatisfy { $0.isString }
            && self["prerequisites"].isArray && self["prerequisites"].items.allSatisfy {
                $0["code"].isString && $0["state"].oneOf("satisfied", "missing", "stale", "pending", "uncertain", "unknown")
            } && (action.isNull || (action["operation"].present && action["enabled"].isBool && action.fields["binding"] != nil))
    }

    var destination: DesktopPage? {
        switch self["kind"].text {
        case "task", "role_settings": return .tickets
        case "attempt", "recovery_record": return .decisions
        case "session", "permission_request": return .sessions
        case "project_setup": return .projects
        case "conversation": return .conversations
        case "diagnostics": return .diagnostics
        default: return nil
        }
    }

    func offers(_ target: J, attentionID: String?) -> Bool {
        guard !target.isNull else { return false }
        return self["attention"].items.contains { item in
            if let attentionID, item.id != attentionID { return false }
            if item["target"] == target { return true }
            return attentionID == nil && target["kind"] == "task" && item["held_tasks"].items.contains {
                var held = $0
                held["kind"] = "task"
                return held == target
            }
        }
    }

    func resolves(_ target: J) -> Bool {
        let kind = target["kind"].text
        if kind == "diagnostics" { return true }
        let project = row("projects", target["project_id"].text)
        guard !project.isNull else { return false }
        switch kind {
        case "conversation":
            return target.has("conversation_id", "generation") && target.nullableStrings("request_id", "turn_id", "operation_id")
        case "project_setup":
            return target.nullableStrings("setup_operation_id") && project["trip"]["setup_operation_id"] == target["setup_operation_id"]
        case "permission_request":
            let request = row("permission_requests", target["request_id"].text)
            return request["actionable"].flag && target["request_revision"].nonnegative
                && request["revision"] == target["request_revision"]
                && request.matches(target, "project_id", "task_id", "attempt_id", "session_id")
        case "session":
            let session = row("active_sessions", target["session_id"].text)
            let task = row("tasks", target["task_id"].text)
            return target.has("task_id", "attempt_id", "role_generation_id")
                && (task.isNull || task.matches(target, "project_id"))
                && session.matches(target, "task_id", "attempt_id", "role_generation_id")
        default: break
        }
        let task = row("tasks", target["task_id"].text)
        guard task.matches(target, "project_id") else { return false }
        let attempt = task["active_attempt"]
        switch kind {
        case "task": return task["version"] == target["task_version"]
        case "attempt":
            return target.has("attempt_id", "phase") && attempt["id"] == target["attempt_id"]
                && attempt["phase"] == target["phase"] && target.nullableStrings("plan_hash", "candidate_hash")
                && attempt["plan_hash"] == target["plan_hash"] && attempt["candidate_hash"] == target["candidate_hash"]
        case "role_settings":
            return target["settings_revision"].nonnegative && task["role_settings"].items.contains {
                $0.matches(target, "role") && $0["revision"] == target["settings_revision"]
            }
        case "recovery_record":
            let recovery = row("recovery", target["recovery_id"].text)
            return target.has("attempt_id", "recovery_id") && attempt["id"] == target["attempt_id"]
                && (recovery["task_id"].isNull || recovery.matches(target, "task_id"))
                && recovery.matches(target, "attempt_id") && recovery["state"] == "attention_required"
        default: return false
        }
    }

    var validPromotion: Bool {
        let source = self["source"], messages = source["messages"].items, previews = self["previews"].items
        guard self["project_id"].present, self["original_request"].isString, source["conversation_id"].present,
              source["messages"].isArray, self["previews"].isArray, messages.count == previews.count else { return false }
        if self["link_only"].flag { return messages.isEmpty }
        guard !messages.isEmpty else { return false }
        var seen = Set<String>()
        return zip(messages, previews).allSatisfy { message, preview in
            message.has("message_id", "content_hash") && message["message_id"] == preview["id"]
                && seen.insert(preview.id).inserted && message["content_hash"] == preview["content_hash"]
                && preview["source"].matches(source, "conversation_id") && preview["text"].isString
                && preview["coverage"].isString && preview["selectable"].flag
        }
    }
}

enum DesktopRecovery: String, Codable {
    case conversation, provider, resend, inspect
}

extension DesktopRequest {
    var recovery: DesktopRecovery {
        guard let body, !isRead else { return .inspect }
        switch path {
        case "/api/command":
            switch kind {
            case "add_project", "relink_project", "update_project_settings", "upsert_check_suite", "remove_check_suite",
                 "set_queue_paused", "create_task", "update_task", "archive", "restore", "delete_draft_task", "make_ready",
                 "add_dependency", "remove_dependency", "record_integration", "set_role_settings", "activate_task_profile",
                 "normalize_legacy_task",
                 "approve_plan", "extend_review_budget", "human_review", "replan_missing_checks", "add_task_comment",
                 "guidance", "edit_guidance", "cancel_guidance", "set_task_knowledge", "prepare_next_run_knowledge",
                 "reauthorize_attempt_guidance", "upsert_profile_set", "archive_profile_set", "upsert_task_recipe",
                 "upsert_single_agent_recipe", "archive_task_recipe", "create_draft_from_recipe", "upsert_recipe_schedule",
                 "pause_recipe_schedule", "resume_recipe_schedule", "archive_recipe_schedule": return .resend
            case "trip":
                return body["action"].oneOf("inspect_project", "adopt_installation", "begin_setup", "save_setup_draft",
                    "revise_setup_draft", "change_setup_manager", "authorize_setup_probes", "prepare_runtime_admission",
                    "authorize_runtime_admission", "publish_runtime_proof", "finalize_installation", "authorize_installation",
                    "apply_installation", "recover_installation", "migrate_attempt", "authorize_implementation",
                    "authorize_additional_explorer", "revoke_check_permission_rule") ? .resend : .inspect
            default: return .inspect
            }
        case "/api/knowledge/command": return body["kind"].oneOf("mutate", "revalidate") ? .resend : .inspect
        case "/api/operation":
            switch kind {
            case "conversation": return .conversation
            case "provider_validation_start", "provider_validation_reconcile": return .provider
            case "workflow":
                return body["command"]["kind"].oneOf("set_project_workflow_default", "save_execution_configuration",
                    "save_agent_profile", "prepare_profile_admission", "probe_profile_admission", "activate_profile_admission",
                    "set_task_workflow", "accept_result", "request_rework", "create_task") ? .resend : .inspect
            case "check_run": return body["expected_candidate_hash"].present ? .resend : .inspect
            case "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume",
                 "role_resume", "legacy_import", "history_pane_open": return .resend
            // A provider hold may end a restart before a durable receipt exists.
            case "restart_resume": return .inspect
            default: return .inspect
            }
        default: return .inspect
        }
    }

    func conversationHash() throws -> String {
        guard isConversation, let operation = body?["operation"] else { throw DesktopError.invalid }
        // serde_json sorts keys by UTF-8 bytes. Foundation's sortedKeys uses a different collation.
        let input = operation["action"] == "create_profile" ? operation["input"] : operation
        func canonical(_ value: J) throws -> String {
            switch value {
            case .object(let fields):
                let keys = fields.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
                return "{" + (try keys.map { try canonical(.string($0)) + ":" + canonical(value[$0]) }).joined(separator: ",") + "}"
            case .array(let items): return "[" + (try items.map(canonical)).joined(separator: ",") + "]"
            case .double: throw DesktopError.invalid
            default:
                let encoder = JSONEncoder()
                encoder.outputFormatting = [.withoutEscapingSlashes]
                return String(decoding: try encoder.encode(value), as: UTF8.self)
            }
        }
        return desktopDigest(try canonical(input))
    }
}

private struct RuntimeReview: Codable, Equatable {
    let configurationID: String
    let configurationHash: String
    let adapters: [String: String]

    init(command: J, snapshot: J) throws {
        let project = snapshot.row("projects", command["project_id"].text)
        let trip = project["trip"], configuration = trip["configuration"]
        let setups = snapshot["trip_setups"].items.filter { $0.matches(command, "project_id") }
        let current = setups.filter {
            trip["setup_operation_id"].isNull ? !$0["state"].oneOf("aborted", "superseded")
                : $0["setup_operation_id"] == trip["setup_operation_id"]
        }
        guard current.count == 1, project["version"] == command["expected_version"],
              configuration["id"].present, configuration["configuration_hash"].isDigest,
              configuration["id"] == trip["active_config_revision_id"]
        else { throw DesktopError.stale }
        let activeID = current[0]["state"] == "activated" ? current[0]["setup_operation_id"] : current[0]["supersedes_setup_operation_id"]
        guard activeID.present, let active = setups.first(where: {
            $0["state"] == "activated" && $0["setup_operation_id"] == activeID
        }) else { throw DesktopError.stale }
        let roles = command["role"].isNull
            ? ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
            : [command["role"].text]
        var hashes = [String: String]()
        for role in roles {
            let profiles = active["selected_profiles"].items.filter { $0["role"].text == role && $0["selection_state"] == "selected" }
            guard profiles.count == 1, profiles[0]["current_adapter_hash"].isDigest else { throw DesktopError.stale }
            hashes[role] = profiles[0]["current_adapter_hash"].text
        }
        configurationID = configuration.id
        configurationHash = configuration["configuration_hash"].text
        adapters = hashes
    }

    func matches(_ profiles: [J]) -> Bool {
        guard profiles.count == adapters.count, Set(profiles.map { $0["role"].text }) == Set(adapters.keys) else { return false }
        return profiles.allSatisfy {
            $0["source"] == "project_default" && $0.fields["settings_revision"] == J.null
                && $0["project_config_revision_id"].text == configurationID
                && $0["project_configuration_hash"].text == configurationHash
                && $0["adapter_hash"].text == adapters[$0["role"].text]
        }
    }
}

private extension DesktopRequest {
    var preparesProjectRuntime: Bool {
        kind == "trip" && body?["action"] == "prepare_runtime_admission" && body?["task_id"].isNull == true
    }
}

private struct ConversationProcess: Codable, Equatable {
    let conversation: String
    let generation: String
    let session: String

    func matches(_ current: J) -> Bool {
        current.id == conversation && current["generation"].text == generation && current["session_id"].text == session
    }
}

private enum ConversationRepair: Equatable {
    case retrySetup
    case reconcile(ConversationProcess)
    case separate(ConversationProcess)

    var title: String {
        switch self {
        case .retrySetup: return "Retry saved setup request"
        case .reconcile: return "Reconcile process state"
        case .separate: return "Retain uncertainty and allow separate work"
        }
    }
}

struct SavedMutation: Codable, Equatable {
    let id: UUID
    let identity: DesktopIdentity
    let revision: String
    let projectID: String
    let taskID: String
    let operationID: String
    let title: String
    let detail: String
    let request: DesktopRequest?
    let requestHash: Data?
    let conversationHash: String?
    private let draftVersion: Int64?
    private let schedulePaused: Bool?
    private let runtimeReview: RuntimeReview?
    private let paneGeneration: String?
    fileprivate var process: ConversationProcess?
    fileprivate(set) var reconciliationID: UUID?
    fileprivate var retainedReceipt: J?

    var recovery: DesktopRecovery {
        guard let request else { return .inspect }
        if request.kind == "create_draft_from_recipe" && draftVersion == nil { return .inspect }
        if request.kind == "upsert_recipe_schedule" && schedulePaused == nil { return .inspect }
        if request.preparesProjectRuntime && runtimeReview == nil { return .inspect }
        if request.kind == "history_pane_open" && paneGeneration == nil { return .inspect }
        return request.recovery
    }

    init(identity: DesktopIdentity, revision: String, projectID: String, taskID: String,
         request: DesktopRequest, title: String, detail: String, snapshot: J = .null, paneGeneration: String? = nil) throws {
        try request.validateMutation()
        let payload = try request.encoded(for: identity)
        id = UUID()
        self.identity = identity
        self.revision = revision
        self.projectID = projectID
        self.taskID = taskID
        operationID = request.operationID
        self.title = title
        self.detail = detail
        self.request = request.recovery == .inspect ? nil : request
        requestHash = request.recovery == .inspect ? nil : Data(SHA256.hash(data: payload))
        conversationHash = request.isConversation ? try request.conversationHash() : nil
        let command = request.body ?? .null
        runtimeReview = request.preparesProjectRuntime ? try RuntimeReview(command: command, snapshot: snapshot) : nil
        if request.kind == "history_pane_open" {
            let session = snapshot.row("active_sessions", command["session_id"].text)
            let current = session["role_generation_id"].text
            if let paneGeneration, !paneGeneration.isEmpty, !current.isEmpty, paneGeneration != current { throw DesktopError.stale }
            self.paneGeneration = (paneGeneration ?? "").isEmpty ? current : paneGeneration
        } else { self.paneGeneration = nil }
        if request.kind == "create_draft_from_recipe" && !snapshot.isNull {
            let recipe = snapshot.row("task_recipes", command["recipe_id"].text)
            guard recipe.matches(command, "project_id"), recipe["revision_id"] == command["recipe_revision_id"],
                  recipe["version"] == command["expected_recipe_version"], recipe["family"].oneOf("trip", "single_agent")
            else { throw DesktopError.stale }
            draftVersion = recipe["family"] == "single_agent" ? 2 : 1
        } else { draftVersion = nil }
        if request.kind == "upsert_recipe_schedule" && !snapshot.isNull {
            if command["schedule_id"].isNull {
                schedulePaused = true
            } else {
                let schedule = snapshot.row("recipe_schedules", command["schedule_id"].text)
                guard schedule.matches(command, "project_id"), schedule["version"] == command["expected_version"],
                      schedule["paused"].isBool else { throw DesktopError.stale }
                schedulePaused = schedule["paused"].flag
            }
        } else { schedulePaused = nil }
    }

    fileprivate func matchesReviewedResult(_ result: J) -> Bool {
        if let runtimeReview { return runtimeReview.matches(result["detail"]["profiles"].items) }
        if let paneGeneration {
            let view = result["view"]
            return view["service_boot_id"].text == identity.incarnation
                && (paneGeneration.isEmpty || view["role_generation_id"].text == paneGeneration)
        }
        if let draftVersion { return result["version"].number == draftVersion }
        if let schedulePaused { return result["state"] == (schedulePaused ? "paused" : "enabled") }
        return true
    }

    fileprivate func conversationReceipt(_ client: NativeClient) async throws -> J {
        guard let request, let op = request.body?["operation"], let conversationHash,
              identity == client.identity, !projectID.isEmpty, request.operationID == operationID,
              op["action"] != "create_profile" || op["input"]["project_id"].text == projectID,
              op["action"] != "with_knowledge" || op["project_id"].text == projectID,
              try request.conversationHash() == conversationHash
        else { throw DesktopError.storage }
        let query: J = ["kind": "conversation", "operation": [
            "action": "receipt", "project_id": .string(projectID), "operation_id": .string(operationID),
            "original_request": op, "request_hash": .string(conversationHash)
        ]]
        let response = try await client.read("/api/operation", body: query)
        let receipt = response["result"]
        if !receipt["found"].flag {
            guard receipt.missingConversationReceipt else { throw DesktopError.uncertain }
            return receipt
        }
        let wrapped = op["action"] == "with_knowledge"
        let action = wrapped ? op["operation"] : op
        let refusal = receipt["delivery_state"] == "failed" && receipt["state"] == "refused"
        guard receipt["kind"] == action["action"] || (refusal && receipt["kind"] == op["action"]),
              receipt["conversation_id"].isNull || action["conversation_id"].isNull || receipt.matches(action, "conversation_id"),
              receipt["admission_id"].isNull || action["admission_id"].isNull || receipt.matches(action, "admission_id"),
              receipt["profile_revision_id"].isNull || action["profile_revision_id"].isNull || receipt.matches(action, "profile_revision_id")
        else { throw DesktopError.uncertain }
        if let process {
            guard receipt["conversation_id"].text == process.conversation, receipt["generation"].text == process.generation
            else { throw DesktopError.uncertain }
        }
        if refusal {
            throw DesktopError.refused(terminal: true)
        }
        return receipt
    }

    func checkConversation(_ client: NativeClient, reply: J? = nil) async throws {
        let receipt = try await conversationReceipt(client)
        guard receipt["found"].flag, let op = request?.body?["operation"] else { throw DesktopError.uncertain }
        let wrapped = op["action"] == "with_knowledge"
        let action = wrapped ? op["operation"] : op
        let bound = action["action"].oneOf("start", "submit", "steer", "probe") && receipt["delivery_state"] == "bound"
        guard receipt["delivery_state"] == "completed" || bound, receipt["state"] != "refused" else {
            throw DesktopError.uncertain
        }
        switch action["action"].text {
        case "create_profile":
            guard receipt["state"] == "saved", receipt["profile_revision_id"].present else { throw DesktopError.uncertain }
        case "prepare":
            guard receipt["state"] == "prepared", receipt["admission_id"].present,
                  receipt.matches(action, "profile_revision_id") else { throw DesktopError.uncertain }
        case "activate":
            guard receipt["state"] == "active", receipt.matches(action, "admission_id") else { throw DesktopError.uncertain }
        case "start", "probe":
            // A knowledge wrapper keeps the admission inside the hashed original request.
            guard receipt.has("conversation_id", "generation"), wrapped || receipt.matches(action, "admission_id")
            else { throw DesktopError.uncertain }
        case "submit", "steer", "interrupt_turn", "disconnect_idle", "resume", "reconcile":
            guard receipt.has("conversation_id", "generation"), receipt.matches(action, "conversation_id"),
                  action["expected_generation"].isNull || receipt["generation"] == action["expected_generation"]
            else { throw DesktopError.uncertain }
        default: throw DesktopError.uncertain
        }
        if let result = reply?["result"] {
            for key in ["conversation_id", "admission_id", "generation"] where result[key].present {
                guard receipt[key] == result[key] else { throw DesktopError.uncertain }
            }
            if result["profile"]["id"].present && result["profile"]["id"] != receipt["profile_revision_id"] {
                throw DesktopError.uncertain
            }
        }
    }

    fileprivate func repair(receipt: J, current: J) -> ConversationRepair? {
        guard recovery == .conversation, let op = request?.body?["operation"], let conversationHash,
              receipt["operation_id"].text == operationID, receipt["request_hash"].text == conversationHash else { return nil }
        if receipt.missingConversationReceipt {
            guard current.isNull, reconciliationID == nil, process == nil,
                  op["action"].oneOf("create_profile", "prepare", "activate") else { return nil }
            return .retrySetup
        }
        let action = op["action"] == "with_knowledge" ? op["operation"] : op
        guard receipt["found"].flag, receipt["kind"] == action["action"], receipt["state"] != "refused",
              action["action"].oneOf("start", "submit", "steer", "resume", "probe", "disconnect_idle", "interrupt_turn"),
              receipt["delivery_state"].oneOf("unknown", "reserved", "sending") ||
                (receipt["delivery_state"] == "bound" && action["action"].oneOf("disconnect_idle", "interrupt_turn")),
              receipt.has("conversation_id", "generation"), current.has("session_id", "reservation_state"),
              current["project_id"].text == projectID, current.id == receipt["conversation_id"].text,
              current["generation"] == receipt["generation"], current["binding_valid"].isBool,
              action["conversation_id"].isNull || action["conversation_id"].text == current.id,
              action["admission_id"].isNull || action["admission_id"] == current["admission_id"],
              action["expected_session_id"].isNull || action["expected_session_id"] == current["session_id"],
              action["expected_generation"].isNull || action["expected_generation"] == current["generation"],
              current["state"].oneOf("recovery_required", "history_only", "idle", "stopping"),
              current["reservation_state"].oneOf("reserved", "stopping", "unknown", "released") else { return nil }
        let reviewed = ConversationProcess(conversation: current.id, generation: current["generation"].text,
                                           session: current["session_id"].text)
        guard process == nil || process == reviewed else { return nil }
        if !receipt["retained_uncertainty_session_id"].isNull {
            guard reconciliationID == nil, receipt["delivery_state"] == "unknown",
                  receipt["retained_uncertainty_session_id"] == current["session_id"],
                  current["state"] == "history_only", current["binding_valid"] == false,
                  current["reservation_state"] == "released" else { return nil }
            return .separate(reviewed)
        }
        return .reconcile(reviewed)
    }

    fileprivate func reconciliation() throws -> SavedMutation {
        guard let process, let reconciliationID, operationID != reconciliationID.uuidString,
              recovery == .conversation else { throw DesktopError.storage }
        let child = DesktopRequest(path: "/api/operation", body: ["kind": "conversation", "operation": [
            "action": "reconcile", "conversation_id": .string(process.conversation),
            "operation_id": .string(reconciliationID.uuidString)
        ]])
        var record = try SavedMutation(identity: identity, revision: revision, projectID: projectID, taskID: taskID,
                                       request: child, title: "Reconcile process state", detail: "")
        record.process = process
        return record
    }
}

private extension J {
    var missingConversationReceipt: Bool {
        self["found"] == false && ["kind", "delivery_state", "conversation_id", "generation", "profile_revision_id",
                                   "admission_id", "state", "quiescence", "retained_uncertainty_session_id"]
            .allSatisfy { self[$0].isNull }
    }
}

struct DesktopJournal: Sendable {
    private static let queue = DispatchQueue(label: "com.llmrelay.desktop.recovery")
    private static let limit = 2 * 1024 * 1024
    private let root: URL

    init(root: URL = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")) {
        self.root = root
    }

    func load(_ key: String) async throws -> SavedMutation? {
        try await access(key) { try self.current($0, key: key) }
    }

    func save(_ record: SavedMutation, replacing previous: SavedMutation? = nil) async throws {
        try await access(record.identity.instanceKey) { directory in
            guard try self.current(directory, key: record.identity.instanceKey) == previous else { throw DesktopError.pending }
            if var parent = previous {
                parent.process = parent.process ?? record.process
                parent.reconciliationID = record.reconciliationID
                guard parent == record, parent.recovery == .conversation else { throw DesktopError.storage }
            }
            try self.write(record, directory: directory, name: "pending.json")
        }
    }

    private func write(_ record: SavedMutation, directory: URL, name: String) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        let bytes = try encoder.encode(record)
        guard bytes.count <= Self.limit else { throw DesktopError.tooLarge }
        let destination = directory.appendingPathComponent(name)
        let staging = directory.appendingPathComponent(UUID().uuidString)
        let fd = Darwin.open(staging.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd); Darwin.unlink(staging.path) }
        try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: bytes)
        guard fsync(fd) == 0, Darwin.rename(staging.path, destination.path) == 0,
              try current(directory, key: record.identity.instanceKey, name: name) == record else { throw DesktopError.storage }
        try sync(directory)
    }

    func remove(_ record: SavedMutation, retaining receipt: J? = nil) async throws {
        try await access(record.identity.instanceKey) { directory in
            let key = record.identity.instanceKey
            guard record.reconciliationID == nil, try self.current(directory, key: key) == record else { throw DesktopError.storage }
            if let receipt {
                guard !receipt.containsCredentials, receipt["delivery_state"] == "unknown",
                      receipt["operation_id"].text == record.operationID, receipt["request_hash"].text == record.conversationHash,
                      receipt.has("conversation_id", "generation", "retained_uncertainty_session_id")
                else { throw DesktopError.storage }
                let name = "retained-" + record.id.uuidString + ".json"
                var archive = record
                archive.retainedReceipt = receipt
                // A crash between the two directory syncs may leave both copies.
                if let existing = try self.current(directory, key: key, name: name) {
                    guard existing == archive else { throw DesktopError.storage }
                    try self.sync(directory)
                } else {
                    try self.write(archive, directory: directory, name: name)
                }
            }
            guard Darwin.unlink(directory.appendingPathComponent("pending.json").path) == 0 else { throw DesktopError.storage }
            try self.sync(directory)
        }
    }

    private func sync(_ directory: URL) throws {
        let fd = Darwin.open(directory.path, O_DIRECTORY | O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        guard fsync(fd) == 0 else { throw DesktopError.storage }
    }

    private func current(_ directory: URL, key: String, name: String = "pending.json") throws -> SavedMutation? {
        let url = directory.appendingPathComponent(name)
        let fd = Darwin.open(url.path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC)
        if fd < 0 && errno == ENOENT { return nil }
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == getuid(), info.st_nlink == 1,
              info.st_mode & S_IFMT == S_IFREG, info.st_mode & 0o077 == 0,
              info.st_size > 0, info.st_size <= Self.limit,
              let bytes = try FileHandle(fileDescriptor: fd, closeOnDealloc: false).read(upToCount: Self.limit + 1),
              bytes.count == info.st_size else { throw DesktopError.storage }
        let saved = try JSONDecoder().decode(SavedMutation.self, from: bytes)
        guard saved.identity.instanceKey == key, !saved.identity.incarnation.isEmpty,
              (name == "pending.json") == (saved.retainedReceipt == nil) else { throw DesktopError.storage }
        if let process = saved.process {
            guard saved.recovery == .conversation, !process.conversation.isEmpty, !process.generation.isEmpty,
                  !process.session.isEmpty else { throw DesktopError.storage }
        }
        if saved.reconciliationID != nil { _ = try saved.reconciliation() }
        if let request = saved.request {
            if saved.recovery != .inspect { try request.validateMutation() }
            let payload = try request.encoded(for: saved.identity)
            guard request.operationID == saved.operationID, request.body?.containsCredentials == false,
                  saved.requestHash == Data(SHA256.hash(data: payload)) else { throw DesktopError.storage }
            if request.isConversation, try request.conversationHash() != saved.conversationHash { throw DesktopError.storage }
        }
        return saved
    }

    private func access<T: Sendable>(_ key: String, _ work: @escaping @Sendable (URL) throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            Self.queue.async {
                do {
                    guard key.utf8.count == 64, key.allSatisfy({ $0.isHexDigit }) else { throw DesktopError.storage }
                    var directory = self.root
                    var parent = stat()
                    guard lstat(directory.path, &parent) == 0, parent.st_mode & S_IFMT == S_IFDIR,
                          parent.st_uid == getuid() else { throw DesktopError.storage }
                    for component in ["LLMRelayMenu", key] {
                        directory.appendPathComponent(component, isDirectory: true)
                        guard Darwin.mkdir(directory.path, 0o700) == 0 || errno == EEXIST else { throw DesktopError.storage }
                        var info = stat()
                        guard lstat(directory.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
                              info.st_uid == getuid(), info.st_mode & 0o077 == 0 else { throw DesktopError.storage }
                    }
                    // Serialize compare-and-replace across windows and app processes, only during local file access.
                    let lock = directory.appendingPathComponent("requests.lock")
                    let fd = Darwin.open(lock.path, O_RDWR | O_CREAT | O_EXLOCK | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC, 0o600)
                    guard fd >= 0 else { throw DesktopError.storage }
                    defer { Darwin.close(fd) }
                    var info = stat()
                    guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == getuid(),
                          info.st_nlink == 1, info.st_mode & 0o077 == 0 else { throw DesktopError.storage }
                    let value = try work(directory)
                    continuation.resume(returning: value)
                } catch let error as DesktopError {
                    continuation.resume(throwing: error)
                } catch {
                    continuation.resume(throwing: DesktopError.storage)
                }
            }
        }
    }
}

struct DesktopActivation: Equatable {
    let identity: DesktopIdentity
    let attentionID: String
    let episode: String
    let targetHash: String

    static func fingerprint(_ target: J) -> String? {
        guard target.destination != nil else { return nil }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        guard let data = try? encoder.encode(target) else { return nil }
        return SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    func resolve(_ client: NativeClient, in state: J) async throws -> J {
        guard client.identity == identity, state["incarnation"].text == identity.incarnation,
              !attentionID.isEmpty, attentionID.utf8.count <= 512, episode.utf8.count == 67,
              episode.range(of: "^v1:[a-f0-9]{64}$", options: .regularExpression) != nil else { throw DesktopError.stale }
        let path = desktopPath("/api/desktop-target", [
            "instance_key": identity.instanceKey, "attention_id": attentionID, "episode_key": episode
        ])
        let result = try await client.read(path)
        let target = result["target"]
        guard result["outcome"] == "current", result["attention_id"].text == attentionID,
              result.matches(state, "incarnation", "revision"), Self.fingerprint(target) == targetHash,
              state.offers(target, attentionID: attentionID),
              state.resolves(target) else { throw DesktopError.stale }
        return target
    }
}

private struct DesktopBinding: Equatable {
    let generation: UUID
    let freshness: UUID
    let revision: String
    let page: DesktopPage
    let project, task, session: String
    let target: J
}

struct DesktopConfirmation: Identifiable {
    let id = UUID()
    let title: String
    let detail: String
    fileprivate let binding: DesktopBinding
    fileprivate let action: Action

    fileprivate enum Action {
        case send(DesktopRequest, SavedMutation, ((J) -> Bool)?, ((J) -> Void)?)
        case recover(SavedMutation)
        case conversation(SavedMutation, ConversationRepair)
        case remove(SavedMutation)
        case discardDraft
    }
}

@MainActor
final class DesktopModel: ObservableObject {
    @Published var reviewNotes: [[String]: [ReviewNote]] = [:]
    @Published private(set) var state: J = .null {
        didSet { workspaceIndex = WorkspaceIndex(state) }
    }
    private(set) var workspaceIndex = WorkspaceIndex(.null)
    @Published private(set) var workspaceProjectID = ""
    @Published var workspaceSearchRequested = false
    @Published var creatingTicket = false

    var visibleProjectID: String {
        switch page {
        case .inbox, .board: return workspaceProjectID
        case .overview: return ""
        default: return projectID
        }
    }

    var workspaceTickets: [WorkspaceTicket] {
        workspaceProjectID.isEmpty ? workspaceIndex.tickets
            : workspaceIndex.tickets.filter { $0.project.id == workspaceProjectID }
    }

    @Published private(set) var busy = false
    @Published private(set) var refreshing = false
    @Published private(set) var page = DesktopPage.overview
    @Published private(set) var target: J = .null
    @Published private(set) var promotion: J = .null
    @Published private(set) var pending: SavedMutation?
    private(set) var separatedRequestID: UUID?
    @Published private(set) var confirmation: DesktopConfirmation?
    @Published private(set) var problem: DesktopError?
    @Published private(set) var message = ""
    @Published private(set) var storageAvailable = false
    @Published var ticketHasEdits = false {
        didSet { if !ticketHasEdits { clearTicketWarning() } }
    }
    @Published private(set) var editedForm: (id: UUID, name: String)?
    @Published var projectID = "" {
        didSet {
            guard projectID != oldValue else { return }
            clearTarget()
            if task["project_id"].text != projectID { taskID = "" }
            sessionID = ""
        }
    }
    @Published var taskID = "" {
        didSet {
            guard taskID != oldValue else { return }
            clearTarget()
            sessionID = ""
            if task["project_id"].present && projectID != task["project_id"].text { projectID = task["project_id"].text }
        }
    }
    @Published var sessionID = "" {
        didSet { if sessionID != oldValue { clearTarget() } }
    }

    var task: J { state.row("tasks", taskID) }
    var project: J { state.row("projects", projectID) }
    var hasDraft: Bool { ticketHasEdits || !promotion.isNull || editedForm != nil }
    var identity: DesktopIdentity? { client?.identity ?? draftIdentity }
    var readOnly: Bool { draftIdentity != nil || (problem != nil && !state.isNull) }
    private var draftIdentity: DesktopIdentity?
    private(set) var draftDetached = false
    var canRecover: Bool { !readOnly && pending != nil && pending?.identity == identity && pending?.recovery != .inspect }
    private var client: NativeClient?
    private let journal: DesktopJournal
    private var generation = UUID()
    private var freshness = UUID()
    private var refreshTask: Task<Void, Never>?
    private var mutationTask: Task<Void, Never>?
    private var refreshQueued = false
    private var activation: DesktopActivation?
    private var targetAttentionID: String?
    private var binding: DesktopBinding {
        DesktopBinding(generation: generation, freshness: freshness, revision: state["revision"].text, page: page,
                       project: projectID, task: taskID, session: sessionID, target: target)
    }

    init(journal: DesktopJournal = DesktopJournal()) { self.journal = journal }

    func trackEdits(_ id: UUID, name: String, dirty: Bool) {
        if dirty {
            editedForm = (id, name)
        } else if editedForm?.id == id && draftIdentity == nil {
            // A closed or hidden window can disappear while its draft is suspended.
            editedForm = nil
        }
    }

    func canDiscardEdits() -> Bool {
        guard let form = editedForm else { return true }
        guard !readOnly, !busy, confirmation == nil else { return false }
        let origin = binding
        let alert = NSAlert()
        alert.messageText = "Discard changes to this \(form.name)?"
        alert.informativeText = "These changes haven’t been saved. Keep editing to save them before leaving."
        alert.addButton(withTitle: "Keep editing")
        alert.addButton(withTitle: "Discard changes").hasDestructiveAction = true
        return alert.runModal() == .alertSecondButtonReturn && origin == binding && editedForm?.id == form.id
            && !readOnly && !busy && confirmation == nil
    }

    func connect(_ client: NativeClient, revision: String, force: Bool = false) {
        guard !draftDetached || !hasDraft else { return }
        if draftDetached || identity != client.identity {
            if hasDraft { suspend(changed: true); return }
            disconnect()
        }
        self.client = client
        if force || problem != nil || state.isNull || state["revision"].text != revision { refresh() }
    }

    func disconnect() { suspend() }

    func suspend(changed: Bool = false) {
        guard hasDraft else {
            invalidateConnection()
            clearState(nil)
            return
        }
        // Keep the draft's view and original identity mounted without a live client.
        draftIdentity = identity
        draftDetached = draftDetached || changed
        invalidateConnection()
        if editedForm == nil { page = .tickets }
        if draftDetached && editedForm == nil {
            clearTarget()
            state = .null
            projectID = ""
            taskID = ""
            sessionID = ""
        }
        problem = draftDetached ? .changed : .unavailable
    }

    private func invalidateConnection() {
        reviewNotes.removeAll()
        creatingTicket = false
        workspaceSearchRequested = false
        generation = UUID()
        refreshTask?.cancel()
        mutationTask?.cancel()
        refreshTask = nil
        mutationTask = nil
        client = nil
        refreshQueued = false
        refreshing = false
        busy = false
        activation = nil
        confirmation = nil
        pending = nil
        storageAvailable = false
        message = ""
    }

    func readFailed(_ error: DesktopError = .unavailable) {
        if case .changed = error {
            suspend(changed: true)
            problem = error
        } else if hasDraft {
            freshness = UUID()
            refreshTask?.cancel()
            activation = nil
            confirmation = nil
            problem = draftDetached ? .changed : error
        } else {
            clearState(error)
        }
    }

    private func clearState(_ error: DesktopError?) {
        draftIdentity = nil
        draftDetached = false
        confirmation = nil
        clearTarget()
        promotion = .null
        ticketHasEdits = false
        editedForm = nil
        page = .overview
        workspaceProjectID = ""
        creatingTicket = false
        workspaceSearchRequested = false
        state = .null
        projectID = ""
        taskID = ""
        sessionID = ""
        problem = error
    }

    private func clearTarget() {
        targetAttentionID = nil
        if !target.isNull { target = .null }
    }

    func refresh() {
        guard let client else { return }
        guard !busy, !refreshing else { refreshQueued = true; return }
        refreshQueued = false
        refreshing = true
        let generation = self.generation
        let activation = self.activation
        self.activation = nil
        refreshTask = Task {
            defer {
                if generation == self.generation {
                    self.refreshing = false
                    self.refreshTask = nil
                    if self.refreshQueued { self.refresh() }
                }
            }
            do {
                let snapshot = try await client.read("/api/state")
                guard self.generation == generation else { return }
                if !self.storageAvailable || self.pending != nil {
                    do {
                        let record = try await self.journal.load(client.identity.instanceKey)
                        guard self.generation == generation else { return }
                        self.pending = record
                        self.storageAvailable = true
                    } catch {
                        guard self.generation == generation else { return }
                        self.storageAvailable = false
                        self.showError(DesktopError.storage.localizedDescription)
                    }
                }
                guard !Task.isCancelled, !self.busy else { return }
                try self.apply(snapshot, selectInitial: activation == nil)
                if let activation {
                    let origin = self.binding
                    do {
                        let destination = try await activation.resolve(client, in: snapshot)
                        guard origin == self.binding, !self.busy, !Task.isCancelled else { return }
                        self.openAttention(destination, id: activation.attentionID)
                    } catch {
                        guard self.generation == generation, !Task.isCancelled else { return }
                        if case DesktopError.changed = error { throw error }
                        self.showError("This notification changed or could not be verified. No replacement was selected.")
                    }
                }
            } catch {
                guard self.generation == generation, !Task.isCancelled, !self.busy else { return }
                self.readFailed(error as? DesktopError ?? .unavailable)
            }
        }
    }

    private func apply(_ snapshot: J, selectInitial: Bool) throws {
        if let previous = Int64(state["revision"].text), let current = Int64(snapshot["revision"].text),
           current < previous { throw DesktopError.changed }
        if editedForm != nil && !projectID.isEmpty && snapshot.row("projects", projectID).isNull {
            throw DesktopError.changed
        }
        let first = state.isNull
        let changed = snapshot["revision"] != state["revision"]
        let session = state.row("active_sessions", sessionID)
        let staleTarget = !target.isNull && (!snapshot.offers(target, attentionID: targetAttentionID) || !snapshot.resolves(target))
        draftIdentity = nil
        problem = nil
        state = snapshot
        if first {
            page = .inbox
            if selectInitial && activation == nil && message.isEmpty {
                let tickets = workspaceIndex.tickets
                let initial = tickets.first { $0.lane == .attention } ?? tickets.first { $0.lane == .running } ?? tickets.first
                taskID = initial?.id ?? ""
                if taskID.isEmpty && state["projects"].items.count == 1 { projectID = state["projects"].items[0].id }
            }
        }
        if !workspaceProjectID.isEmpty && state.row("projects", workspaceProjectID).isNull {
            workspaceProjectID = ""
        }
        if !projectID.isEmpty && project.isNull { projectID = "" }
        if !taskID.isEmpty && task.isNull { taskID = "" }
        if !session.isNull {
            let current = state.row("active_sessions", sessionID)
            if current.isNull || !current.matches(session, "role_generation_id", "transcript_epoch") { sessionID = "" }
        } else if changed && !sessionID.isEmpty {
            sessionID = ""
        }
        if staleTarget {
            clearTarget()
            if !hasDraft {
                page = .inbox
                taskID = ""
                sessionID = ""
            }
            showError("The item you opened changed. Review the current list before continuing.")
        }
        if let confirmation, case .discardDraft = confirmation.action {
            self.confirmation = nil
        } else if let confirmation, confirmation.binding != binding {
            self.confirmation = nil
            showError(DesktopError.stale.localizedDescription)
        }
    }

    func read(_ path: String, body: J? = nil) async throws -> J {
        guard let client, !state.isNull, !readOnly else { throw DesktopError.unavailable }
        let origin = binding
        do {
            let value = try await client.read(path, body: body)
            guard origin == binding else { throw CancellationError() }
            return value
        } catch {
            guard origin == binding, !Task.isCancelled else { throw CancellationError() }
            if case DesktopError.changed = error { readFailed(.changed) }
            throw error
        }
    }

    // A separate window follows a saved result while the main window changes selection.
    func readChanges(_ target: ChangeTarget, index: Int64? = nil) async throws -> J {
        guard let client, target.isCurrent(self) else { throw DesktopError.stale }
        let origin = generation
        var request = target.request
        if let index { request["index"] = .int(index) }
        let result = try await client.read("/api/snapshot-diff", body: request)
        guard generation == origin, target.isCurrent(self) else { throw DesktopError.stale }
        return result
    }

    func activate(_ activation: DesktopActivation) {
        guard activation.identity == client?.identity, !busy, confirmation == nil else {
            showError("The notification could not be opened in this session. Review Needs attention.")
            return
        }
        self.activation = activation
        refresh()
    }

    func navigate(_ page: DesktopPage) {
        guard canLeave(page) else { return }
        if page != self.page || !target.isNull {
            guard canDiscardEdits() else { return }
        }
        if page != self.page { clearTicketWarning() }
        if page == .diagnostics && target["kind"] == "recovery_record" {
            guard state.offers(target, attentionID: targetAttentionID), state.resolves(target),
                  target["task_id"].text == taskID, target["project_id"].text == projectID else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
            self.page = page
            return
        }
        clearTarget()
        if (page == .inbox || page == .board) && !workspaceProjectID.isEmpty && projectID != workspaceProjectID {
            projectID = workspaceProjectID
        }
        self.page = page
    }

    // Browsing a ticket binds its actual project without narrowing an all-project list.
    func filterWorkspace(_ project: String) {
        let destination: DesktopPage = page == .board ? .board : .inbox
        guard canLeave(destination), !ticketHasEdits,
              project.isEmpty || !state.row("projects", project).isNull else { return }
        let selected = !task.isNull && (project.isEmpty || task["project_id"].text == project)
        guard select(destination, project: selected ? projectID : project, task: selected ? taskID : "", session: "") else { return }
        workspaceProjectID = project
    }

    func newTicket() {
        guard canLeave(.tickets), !ticketHasEdits, promotion.isNull else {
            showError("Finish your draft or discard the pending import in Tickets first.")
            return
        }
        let projects = state["projects"].items
        guard !projects.isEmpty else { navigate(.projects); return }
        let project = projects.count == 1 ? projects[0].id : visibleProjectID
        if select(.tickets, project: project, task: "", session: "") { creatingTicket = true }
    }

    func navigate(_ page: DesktopPage, target: J) {
        if page == .diagnostics && self.target["kind"] == "recovery_record" {
            guard target == self.target else { showError(DesktopError.stale.localizedDescription); return }
            navigate(page)
            return
        }
        guard state.offers(target, attentionID: nil), state.resolves(target), page == target.destination else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        select(page, project: target["project_id"].text, task: target["task_id"].text,
               session: target["session_id"].text, target: target)
    }

    private func openAttention(_ target: J, id: String) {
        guard let page = target.destination, state.offers(target, attentionID: id), state.resolves(target) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        select(page, project: target["project_id"].text, task: target["task_id"].text,
               session: target["session_id"].text, target: target, attentionID: id)
    }

    func openOverviewAttention(_ digest: String, revision: String) {
        guard state["revision"].text == revision,
              let item = state["attention"].items.first(where: { desktopDigest($0.id) == digest }) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        openAttention(item["target"], id: item.id)
    }

    func openOverview(_ page: DesktopPage, revision: String, project: String, task: String = "", session: String = "") {
        let active = state.row("active_sessions", session)
        guard !state.isNull, state["revision"].text == revision,
              project.isEmpty || !state.row("projects", project).isNull,
              task.isEmpty || state.row("tasks", task)["project_id"].text == project,
              session.isEmpty || (page == .sessions && (active.isNull || (active["status"] == "running"
                && (task.isEmpty || active["task_id"].text == task)))) else {
            showError("This selection is no longer available in the current snapshot. Refresh and choose it again.")
            return
        }
        guard select(page, project: project, task: task, session: session) else { return }
        if page == .board || (page == .inbox && !workspaceProjectID.isEmpty) { workspaceProjectID = project }
        if !session.isEmpty && active.isNull {
            showError("This running session has no workflow controls in the current state. Only inspect its recorded output.")
        }
    }

    private var ticketWarning: String {
        page == .providers
            ? "Return to your ticket and save or discard your edits first."
            : "Save or discard your ticket edits before opening another item."
    }

    private func clearTicketWarning() {
        if message == ticketWarning { message = "" }
    }

    private func canLeave(_ destination: DesktopPage) -> Bool {
        guard !busy, !readOnly, confirmation == nil, destination == .overview || !state.isNull else { return false }
        if ticketHasEdits && destination != page {
            if page == .tickets && destination == .providers && !project.isNull && target.isNull && pending == nil { return true }
            if page == .providers && destination == .tickets { return true }
            showError(ticketWarning)
            return false
        }
        return true
    }

    @discardableResult
    private func select(_ page: DesktopPage, project: String, task: String, session: String,
                        target: J = .null, attentionID: String? = nil) -> Bool {
        guard canLeave(page) else { return false }
        guard !ticketHasEdits else {
            showError(ticketWarning)
            return false
        }
        if page != self.page || projectID != project || self.target != target {
            guard canDiscardEdits() else { return false }
        }
        projectID = project
        taskID = task
        sessionID = session
        self.target = target
        targetAttentionID = attentionID
        self.page = page
        return true
    }

    func promote(_ draft: J) {
        guard !busy, !readOnly, confirmation == nil, !ticketHasEdits, promotion.isNull else {
            showError("Finish the current ticket draft or discard the pending import before promoting another conversation.")
            return
        }
        guard draft.validPromotion, draft["project_id"].text == projectID, !project.isNull else {
            showError("The selected messages do not match this project or conversation. Review the selection again.")
            return
        }
        if select(.tickets, project: projectID, task: "", session: "") { promotion = draft }
    }

    func clearPromotion() { if !readOnly { promotion = .null } }
    func showError(_ message: String) { self.message = message }

    func submit(_ path: String, body: J, confirm: String, detail: String, onSuccess: @escaping (J) -> Void) {
        submit(path, body: body, confirm: confirm, detail: detail, validate: nil, onSuccess: onSuccess)
    }

    func submit(_ path: String, body: J, confirm: String, detail: String,
                validate: ((J) -> Bool)? = nil, onSuccess: ((J) -> Void)? = nil) {
        stage(path, body: body, confirm: confirm, detail: detail, validate: validate, onSuccess: onSuccess)
    }

    func submitHistoryPane(_ body: J, generation: String, confirm: String, detail: String, onSuccess: @escaping (J) -> Void) {
        guard body["kind"] == "history_pane_open", body["session_id"].text == sessionID else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        stage("/api/operation", body: body, confirm: confirm, detail: detail, paneGeneration: generation, onSuccess: onSuccess)
    }

    private func stage(_ path: String, body: J, confirm: String, detail: String, paneGeneration: String? = nil,
                       validate: ((J) -> Bool)? = nil, onSuccess: ((J) -> Void)?) {
        guard let identity, !state.isNull, !readOnly, !busy, confirmation == nil else { return }
        guard storageAvailable else { showError(DesktopError.storage.localizedDescription); return }
        guard pending == nil else { showError(DesktopError.pending.localizedDescription); return }
        let request = DesktopRequest(path: path, body: body)
        do {
            try validateSelection(request)
            let saved = try SavedMutation(identity: identity, revision: binding.revision, projectID: projectID,
                                          taskID: taskID, request: request, title: confirm, detail: detail, snapshot: state,
                                          paneGeneration: paneGeneration)
            confirmation = DesktopConfirmation(title: confirm, detail: detail, binding: binding,
                                                action: .send(request, saved, validate, onSuccess))
        } catch {
            showError((error as? DesktopError ?? .invalid).localizedDescription)
        }
    }

    private func validateCheckpoint(_ request: DesktopRequest, in snapshot: J) throws {
        guard request.kind == "snapshot_freeze" else { return }
        guard let body = request.body, body.validCheckpointRequest else { throw DesktopError.invalid }
        let implementers = snapshot["active_sessions"].items.filter {
            $0["role"] == "implementer" && $0["attempt_id"].matchesIdentifier(body["attempt_id"])
        }
        guard let source = implementers.first(where: {
            (sessionID.isEmpty || $0.id == sessionID) && $0["role_generation_id"].matchesIdentifier(body["expected_generation_id"])
        }),
              taskID.isEmpty || source["task_id"].text == taskID
        else { throw DesktopError.stale }
        let owner = snapshot.row("tasks", source["task_id"].text)
        guard canFreezeCheckpoint(session: source, task: owner, state: snapshot),
              projectID.isEmpty || owner["project_id"].text == projectID else { throw DesktopError.stale }
    }

    private func validateSelection(_ request: DesktopRequest) throws {
        guard let body = request.body else { throw DesktopError.invalid }
        try validateCheckpoint(request, in: state)
        if request.isConversation {
            let op = body["operation"]
            guard !project.isNull, op["project_id"].isNull || op["project_id"].text == projectID,
                  op["action"] != "create_profile" || op["input"]["project_id"].text == projectID else {
                throw DesktopError.stale
            }
        }
        if body["kind"].oneOf("cmux_view", "role_resume", "cmux_set_keyboard_control", "cmux_discard_unknown") {
            let session = state.row("active_sessions", body["session_id"].text)
            guard !session.isNull else { throw DesktopError.stale }
            if body["kind"].oneOf("cmux_view", "role_resume") {
                guard session["transcript_epoch"] == body["expected_epoch"] else { throw DesktopError.stale }
            } else {
                let surface = session["cmux_surface"]
                guard surface["id"].present && surface["id"] == body["surface_route_id"] else { throw DesktopError.stale }
                if request.kind == "cmux_set_keyboard_control" {
                    guard surface["binding_revision"] == body["expected_binding_revision"],
                          surface["control_revision"] == body["expected_control_revision"] else { throw DesktopError.stale }
                }
            }
        }
        if request.kind == "decide_permission" {
            let permission = state.row("permission_requests", body["request_id"].text)
            guard permission["actionable"].flag, permission["revision"] == body["expected_revision"] else {
                throw DesktopError.stale
            }
        }
        if request.kind == "check_run",
           let owner = state["tasks"].items.first(where: { $0["active_attempt"]["id"] == body["attempt_id"] }),
           owner["active_attempt"]["candidate_hash"] != body["expected_candidate_hash"] {
            throw DesktopError.stale
        }
        let command = request.kind == "workflow" ? body["command"] : body
        if target["kind"] == "recovery_record" && command["kind"] == "resolve_recovery" {
            let record = state.row("recovery", target["recovery_id"].text)
            guard command.matches(target, "task_id", "attempt_id", "recovery_id"),
                  command["session_id"] == record["session_id"] else { throw DesktopError.stale }
        }
        if command["task_id"].present {
            let task = state.row("tasks", command["task_id"].text)
            if !task.isNull {
                let expected = command["expected_task_version"].number ?? command["expected_version"].number
                if let expected, task["version"].number != expected { throw DesktopError.stale }
                if command["kind"] == "approve_plan" || command["action"] == "authorize_implementation" {
                    let attempt = task["active_attempt"]
                    guard command["plan_hash"].present, attempt["id"] == command["attempt_id"],
                          attempt["plan_hash"] == command["plan_hash"] else { throw DesktopError.stale }
                }
            }
        }
    }

    func reviewRecovery() {
        guard let pending, canRecover, storageAvailable, !busy, confirmation == nil, !state.isNull else { return }
        let title: String, effect: String
        switch pending.recovery {
        case .conversation:
            if let id = pending.reconciliationID {
                title = "Check reconciliation status"
                effect = "Look up reconciliation \(id.uuidString). The original request stays saved. No input will be sent."
            } else {
                title = "Check request status"
                effect = "Look up the original conversation request. This does not send the message again."
            }
        case .provider:
            title = "Reconcile provider checks"
            effect = "Find the original batch or close the request if it never started. No new check will start."
        case .resend:
            title = "Resend saved request"
            effect = "This sends the exact original request with the same ID. If it never arrived, the service can carry it out now."
        case .inspect: return
        }
        confirmation = DesktopConfirmation(title: title, detail: effect + "\n\n" + pending.title + "\n" + pending.detail,
                                            binding: binding, action: .recover(pending))
    }

    private func conversationRepair(receipt: J, current: J) -> ConversationRepair? {
        guard page == .conversations, !busy, !readOnly, storageAvailable, canRecover, confirmation == nil,
              let pending, pending.projectID == projectID, !project.isNull,
              target.isNull || (target["kind"] == "conversation" && target["conversation_id"].text == current.id
                && target["generation"] == current["generation"] && target["project_id"].text == projectID &&
                (target["operation_id"].isNull || target["operation_id"].text == pending.operationID)) else { return nil }
        return pending.repair(receipt: receipt, current: current)
    }

    func conversationRepairTitle(receipt: J, current: J = .null) -> String? {
        conversationRepair(receipt: receipt, current: current)?.title
    }

    func reviewConversationRepair(receipt: J, current: J = .null) {
        guard let pending, let action = conversationRepair(receipt: receipt, current: current) else { return }
        var effect: String
        switch action {
        case .retrySetup:
            effect = "Check for a receipt again. Only if it is still missing, send this exact saved setup request with its original ID."
        case .reconcile:
            effect = "Verify process exit and release capacity. Keep the original request and any unknown delivery. No input will be sent."
            if let id = pending.reconciliationID {
                effect += "\nRetry reconciliation \(id.uuidString) only if its receipt is still missing."
            }
        case .separate:
            effect = "Keep the original request and its unknown receipt in private storage. This conversation stays history only. You can start separate work."
        }
        if !current.isNull {
            effect += "\nConversation \(current.id)\nGeneration \(current["generation"].text)\nSession \(current["session_id"].text)"
        }
        effect += "\n\n\(pending.title)\n\(pending.operationID)\n\(pending.detail)"
        confirmation = DesktopConfirmation(title: action.title, detail: effect, binding: binding,
                                            action: .conversation(pending, action))
    }

    func reviewRemoval() {
        guard let pending, !busy, !readOnly, confirmation == nil, !state.isNull else { return }
        if let id = pending.reconciliationID {
            confirmation = DesktopConfirmation(title: "Remove saved reconciliation",
                detail: "Only remove reconciliation \(id.uuidString) after inspecting its outcome. This cannot undo it. The original conversation request will remain pending.",
                binding: binding, action: .remove(pending))
            return
        }
        confirmation = DesktopConfirmation(title: "Remove saved request",
            detail: "Only remove this record after you have checked the outcome in the workspace. Removing it cannot undo or stop work. A new request could repeat the action.\n\n" + pending.title + "\n" + pending.detail,
            binding: binding, action: .remove(pending))
    }

    func cancelConfirmation() { confirmation = nil }

    func reviewDiscard() {
        guard readOnly, hasDraft, !busy, confirmation == nil else { return }
        confirmation = DesktopConfirmation(title: "Discard unsaved work",
            detail: "Discard all unsaved edits and any pending conversation import, then reload the workspace? This cannot be undone. Any saved request remains on disk.",
            binding: binding, action: .discardDraft)
    }

    func confirm() {
        guard let review = confirmation, !busy else { return }
        confirmation = nil
        if case .discardDraft = review.action {
            guard review.binding == binding, readOnly, hasDraft else { return }
            invalidateConnection()
            clearState(nil)
            return
        }
        guard let client, !readOnly else { return }
        guard review.binding == binding, !state.isNull else { showError(DesktopError.stale.localizedDescription); return }
        busy = true
        message = ""
        mutationTask = Task {
            defer {
                if self.generation == review.binding.generation {
                    self.busy = false
                    self.mutationTask = nil
                    self.refresh()
                }
            }
            do {
                switch review.action {
                case .discardDraft: return
                case .send(let request, let saved, let validate, let success):
                    let current: J
                    do {
                        current = try await client.read("/api/state")
                    } catch {
                        guard self.generation == review.binding.generation, !Task.isCancelled else { return }
                        if self.hasDraft {
                            self.readFailed(error as? DesktopError ?? .unavailable)
                        }
                        throw error
                    }
                    guard self.binding == review.binding, current["revision"].text == saved.revision,
                          self.target.isNull || (current.offers(self.target, attentionID: self.targetAttentionID)
                              && current.resolves(self.target)) else {
                        throw DesktopError.stale
                    }
                    try self.validateCheckpoint(request, in: current)
                    try Task.checkCancellation()
                    try await self.journal.save(saved)
                    try Task.checkCancellation()
                    self.pending = saved
                    guard self.binding == review.binding else {
                        try await self.release(saved)
                        throw DesktopError.stale
                    }
                    try await self.deliver(request, saved: saved, client: client, review: review,
                                           validate: validate, success: success)
                case .recover(let saved):
                    guard self.canRecover, saved.identity == client.identity, self.pending == saved, let request = saved.request,
                          try await self.journal.load(saved.identity.instanceKey) == saved,
                          self.binding == review.binding else { throw DesktopError.stale }
                    try Task.checkCancellation()
                    if saved.reconciliationID != nil {
                        try await self.checkReconciliation(saved, client: client, review: review)
                    } else {
                        try await self.deliver(request, saved: saved, client: client, review: review, validate: nil, success: nil)
                    }
                case .conversation(let saved, let action):
                    try await self.repairConversation(saved, action: action, client: client, review: review)
                case .remove(let saved):
                    guard self.pending == saved else { throw DesktopError.stale }
                    if saved.reconciliationID != nil {
                        try await self.clearReconciliation(saved)
                        self.message = "Removed the local reconciliation record. The original request remains pending."
                        return
                    }
                    try await self.release(saved)
                    self.message = "Removed the local record. This did not change the service or confirm delivery."
                }
            } catch {
                guard !Task.isCancelled, self.generation == review.binding.generation else { return }
                let problem = error as? DesktopError ?? .unavailable
                switch problem {
                case .storage, .pending: self.storageAvailable = false
                case .changed: self.readFailed(.changed)
                default: break
                }
                self.showError(problem.localizedDescription)
            }
        }
    }

    private func conversationDetail(_ process: ConversationProcess, saved: SavedMutation, client: NativeClient) async throws -> J {
        let response = try await client.read("/api/operation", body: ["kind": "conversation", "operation": [
            "action": "detail", "project_id": .string(saved.projectID),
            "conversation_id": .string(process.conversation), "after": 0
        ]])
        let detail = response["result"]
        guard process.matches(detail["conversation"]) else { throw DesktopError.stale }
        return detail
    }

    private func repairConversation(_ saved: SavedMutation, action: ConversationRepair,
                                    client: NativeClient, review: DesktopConfirmation) async throws {
        guard canRecover, storageAvailable, saved.identity == client.identity, saved == pending,
              page == .conversations, saved.projectID == projectID, let request = saved.request,
              try await journal.load(saved.identity.instanceKey) == saved else { throw DesktopError.stale }
        let snapshot = try await client.read("/api/state")
        guard binding == review.binding, snapshot["revision"].text == binding.revision,
              target.isNull || (snapshot.offers(target, attentionID: targetAttentionID) && snapshot.resolves(target))
        else { throw DesktopError.stale }
        try validateSelection(request)
        if saved.reconciliationID != nil {
            let child = try saved.reconciliation()
            let status = try await child.conversationReceipt(client)
            guard status.missingConversationReceipt else { throw DesktopError.uncertain }
        }
        let receipt = try await saved.conversationReceipt(client)
        let current: J
        switch action {
        case .retrySetup: current = .null
        case .separate(let process), .reconcile(let process):
            let detail = try await conversationDetail(process, saved: saved, client: client)
            current = detail["conversation"]
            if !target.isNull {
                guard target["turn_id"] == current["active_turn_id"], target["operation_id"] == detail["unresolved_operation_id"],
                      target["request_id"].isNull || detail["requests"].items.contains(where: {
                          $0["generation"] == target["generation"] && $0["request_id"] == target["request_id"]
                      }) else { throw DesktopError.stale }
            }
        }
        guard binding == review.binding, !readOnly, pending == saved,
              saved.repair(receipt: receipt, current: current) == action else { throw DesktopError.stale }
        try Task.checkCancellation()
        switch action {
        case .retrySetup:
            guard try await journal.load(saved.identity.instanceKey) == saved, binding == review.binding else { throw DesktopError.stale }
            try await deliver(request, saved: saved, client: client, review: review, validate: nil, success: nil)
        case .separate:
            try await journal.remove(saved, retaining: receipt)
            try Task.checkCancellation()
            separatedRequestID = saved.id
            pending = nil
            message = "Delivery remains unknown. The original request and receipt are saved in retained-\(saved.id.uuidString).json in this instance’s private request folder. Choose New conversation to start separate work."
        case .reconcile(let process):
            var parent = saved
            parent.process = process
            parent.reconciliationID = saved.reconciliationID ?? UUID()
            let child = try parent.reconciliation()
            guard let command = child.request else { throw DesktopError.storage }
            try await journal.save(parent, replacing: saved)
            try Task.checkCancellation()
            pending = parent
            guard binding == review.binding, !readOnly else { throw DesktopError.stale }
            let reply = try await client.send(command)
            try await checkReconciliation(parent, client: client, review: review, reply: reply)
        }
    }

    private func checkReconciliation(_ parent: SavedMutation, client: NativeClient,
                                     review: DesktopConfirmation, reply: J? = nil) async throws {
        guard let process = parent.process else { throw DesktopError.storage }
        let child = try parent.reconciliation()
        do {
            try await child.checkConversation(client, reply: reply)
        } catch DesktopError.refused(terminal: true) {
            guard binding == review.binding else { throw DesktopError.stale }
            try await clearReconciliation(parent)
            throw DesktopError.refused(terminal: true)
        }
        let detail = try await conversationDetail(process, saved: parent, client: client)
        guard binding == review.binding, detail["conversation"]["reservation_state"] == "released"
        else { throw DesktopError.uncertain }
        try await clearReconciliation(parent)
        message = "Process exit verified. Check the original request status or retain confirmed uncertainty before starting separate work."
    }

    private func clearReconciliation(_ saved: SavedMutation) async throws {
        guard pending == saved, saved.reconciliationID != nil else { throw DesktopError.stale }
        var parent = saved
        parent.reconciliationID = nil
        try await journal.save(parent, replacing: saved)
        try Task.checkCancellation()
        pending = parent
    }

    private func release(_ saved: SavedMutation) async throws {
        try await journal.remove(saved)
        try Task.checkCancellation()
        if pending == saved { pending = nil }
    }

    private func deliver(_ request: DesktopRequest, saved: SavedMutation, client: NativeClient,
                         review: DesktopConfirmation, validate: ((J) -> Bool)?, success: ((J) -> Void)?) async throws {
        let recovery: DesktopRecovery?
        if case .recover = review.action { recovery = saved.recovery } else { recovery = nil }
        let response: J
        do {
            switch recovery {
            case .inspect: throw DesktopError.uncertain
            case .conversation:
                try await saved.checkConversation(client)
                response = .null
            case .provider:
                guard var body = request.body else { throw DesktopError.storage }
                body["kind"] = "provider_validation_reconcile"
                response = try await client.send(DesktopRequest(path: request.path, body: body))
            case .resend:
                response = try await client.send(request)
            case nil:
                do {
                    response = try await client.send(request)
                } catch DesktopError.uncertain where request.isConversation {
                    // Only the exact failed/refused receipt can prove nondelivery after an ambiguous reply.
                    try await saved.checkConversation(client)
                    throw DesktopError.uncertain
                }
                if request.isConversation { try await saved.checkConversation(client, reply: response) }
            }
        } catch {
            try Task.checkCancellation()
            if case DesktopError.refused(let terminal) = error, terminal || (recovery == nil && !request.isConversation) {
                try await release(saved)
                throw error
            }
            if case DesktopError.changed = error { throw DesktopError.changed }
            throw DesktopError.uncertain
        }
        try Task.checkCancellation()
        let result = response["result"]
        guard review.binding == binding, saved.matchesReviewedResult(result),
              recovery != nil || matchesSnapshot(request, result: result),
              validate?(response) != false else { throw DesktopError.uncertain }
        try await release(saved)
        if response["result"]["outcome"] == "closed_without_start" {
            message = "The request was closed without starting any provider checks."
        } else if result["state"].oneOf("workspace_recovery_stale", "workspace_recovery_required") {
            message = "The reservation changed or still needs recovery. Review the latest record in Diagnostics."
        } else if request.kind == "add_project" && result["state"] == "created" {
            message = "Project added. Automatic start is off. Choose how to work in Manage projects."
        } else if request.kind == "trip" && result["state"] == "trip_inspected" {
            message = "Project checked. Review the setup steps."
        } else if request.kind == "trip" && result["state"] == "discovery_ready" {
            message = "Workspace prepared. Review the next step before starting an agent."
        } else if request.kind == "create_task" && result["state"] == "backlog" {
            message = "Draft saved as " + result["entity_id"].text + ". The ticket hasn’t been queued."
        } else {
            message = "The service recorded the request. Review the latest state for the result."
        }
        if review.binding == binding { success?(response) }
    }

    private func matchesSnapshot(_ request: DesktopRequest, result: J) -> Bool {
        guard let body = request.body else { return false }
        switch request.kind {
        case "add_project":
            return state.row("projects", result["entity_id"].text).isNull
        case "apply_transition":
            let proposal = state.row("controls", body["proposal_id"].text)
            return result["state"].text == "transitioned_" + proposal["payload"]["phase"].text
        case "provider_validation_cancel":
            let batch = state["provider_validation"].row("batches", body["batch_id"].text)
            return result.matches(batch, "operation_id")
        case "retry_workspace_reservation", "cancel_workspace_reservation":
            let path = result["detail"]["workspace_path"]
            let failed = result["state"].oneOf("workspace_recovery_stale", "workspace_recovery_required")
            return state["recovery"].items.contains {
                $0.matches(body, "attempt_id") && $0["detail"].matches(body, "workspace_id")
                    && ((failed && path.isNull) || $0["detail"]["worktree_path"] == path)
            }
        case "workflow" where body["command"]["kind"] == "verify_main_checkout":
            let task = state.row("tasks", body["command"]["task_id"].text)
            return result["detail"]["authorization"] == task["workflow"]["checkout_scope"]
        default: return true
        }
    }
}
