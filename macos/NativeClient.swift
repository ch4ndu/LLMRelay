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
    var present: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    fileprivate var nonnegative: Bool { (number ?? -1) >= 0 }
    func has(_ keys: String...) -> Bool { keys.allSatisfy { self[$0].present } }
    func oneOf(_ choices: String...) -> Bool { choices.contains(text) }
    func matches(_ other: J, _ keys: String...) -> Bool {
        keys.allSatisfy { fields[$0] != nil && fields[$0] == other.fields[$0] }
    }
    fileprivate func nullableStrings(_ keys: String...) -> Bool {
        keys.allSatisfy { fields[$0] != nil && (self[$0].isNull || self[$0].isString) }
    }
    func row(_ collection: String, _ id: String) -> J {
        self[collection].items.first { $0.id == id && !id.isEmpty } ?? .null
    }
}

// Keep the original strings for API requests, sorting and identity checks.
extension J {
    func follows(_ previous: J) -> Bool {
        guard let number, number > 0 else { return false }
        return previous.number == number - 1
    }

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
    case "workflow.task_plan_approval": return "approving the independently reviewed plan"
    case "workflow.task_implementation_authorization": return "allowing file changes for this task"
    case "workflow.checks_held": return "new checks are on hold. Open Queue preview on the board to change Run limits."
    case "scheduler.run_paused": return "automatic starts are paused"
    case "scheduler.start_limit": return "automatic start limit reached"
    case "scheduler.failure_limit": return "consecutive failure limit reached"
    case "scheduler.project_capacity_full": return "waiting for a free task slot in this project"
    case "workflow.task_access_stale", "scheduler.task_access_stale": return "full access changed. Revoke access and review the task."
    case "task_access_pause_requested": return "pausing after full access changed"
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
    case inbox, board, ledger, presets, overview, tickets, decisions, sessions, conversations, projects, providers, history, automation, diagnostics
}

enum BundledCLI {
    static let url = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/agentpane")

    static func quoted(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    static func databaseCommand(for root: String) -> String? {
        guard root.hasPrefix("/"), root.rangeOfCharacter(from: .controlCharacters) == nil,
              url.path.rangeOfCharacter(from: .controlCharacters) == nil else { return nil }
        return "\(quoted(url.path)) database --data-dir \(quoted(root))"
    }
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
        case .changed: return "The connected service changed. Refresh and check the selected workspace."
        case .stale: return "This item changed or is no longer available. Refresh and review the current item."
        case .unsupported: return "This service does not support the requested native action. Update the service when work is idle."
        case .invalid: return "The service returned an unexpected response. Refresh or check for a service update."
        case .unavailable: return "The service did not respond. Check its status and refresh."
        case .tooLarge: return "Too much data to display. Choose fewer items."
        case .storage: return "Can’t verify saved requests on this Mac. Keep the files and check storage before making changes."
        case .pending: return "Check the saved request before submitting another change."
        case .uncertain: return "We can’t confirm this action yet. Refresh and check the saved request before trying again."
        case .refused: return "The service refused this request. Refresh and review the current requirements before continuing."
        }
    }
}

struct DesktopRequest: Codable, Equatable {
    let path: String
    let body: J?

    var changesLessons: Bool { path == "/api/ledger/memory" || path == "/api/ledger/correction" }
    var scopedProject: String? {
        guard let body else { return nil }
        switch (path, kind) {
        case ("/api/command", "set_run_controls"): return body["project_id"].text
        case ("/api/knowledge/command", "mutate"), ("/api/command", "set_task_knowledge"),
             ("/api/command", "prepare_next_run_knowledge"):
            return body["request"]["project_id"].text
        default:
            return changesLessons || path == "/api/knowledge/command" ? body["project_id"].text : nil
        }
    }

    var kind: String { body?["kind"].text ?? "" }
    // Allow the bounded version, account and usage checks to finish in sequence.
    var commandTimeout: TimeInterval {
        if path == "/api/providers/agy/installation" || path == "/api/providers/agy/models" ||
            kind == "provider_validation_preview" ||
            path == "/api/compatibility/refresh" { return 40 }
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
    static let compatibilityLimit = 512 * 1024

    var isCompatibilityChange: Bool {
        guard let body, case .object(let fields) = body else { return false }
        switch path {
        case "/api/compatibility/refresh": return fields.isEmpty
        case "/api/compatibility/import":
            return fields.count == 1 && body["envelope"].present &&
                body["envelope"].text.utf8.count <= Self.compatibilityLimit
        case "/api/compatibility/settings":
            return body["automatic"].isBool && (fields.count == 1 || (fields.count == 2 && body["local_checks"].isBool))
        default: return false
        }
    }

    var isRead: Bool {
        guard let body else {
            if path == "/api/compatibility" { return true }
            let route = String(path.prefix { $0 != "?" })
            if ["/api/state", "/api/desktop-target", "/api/restart-preview", "/api/model-catalog",
                "/api/providers/agy/installation", "/api/providers/agy/models",
                "/api/diagnostics", "/api/diagnostics/runtime-bindings",
                "/api/history/search", "/api/history/source", "/api/history/usage", "/api/history/comparisons",
                "/api/history/comparisons/evidence"].contains(route) { return true }
            let parts = route.split(separator: "/")
            if parts.count == 4 && route.hasPrefix("/api/projects/") { return parts[3] == "role-preparations" }
            if parts.count == 4 && route.hasPrefix("/api/tasks/") {
                return ["role-preparations", "content", "guidance-reauthorization", "activity"].contains(String(parts[3]))
            }
            return parts.count == 7 && route.hasPrefix("/api/providers/agy/sessions/") && parts.last == "startup"
        }
        if path == "/api/task-reports/read" { return true }
        if ["/api/permission-coverage", "/api/delivery/preview", "/api/ledger/read", "/api/ledger/lessons",
            "/api/knowledge/read", "/api/knowledge/preview", "/api/snapshot-diff",
            "/api/accepted-patch", "/api/accepted-files", "/api/project-inspection"].contains(path) { return true }
        guard path == "/api/operation" else { return false }
        if isConversation {
            return body["operation"]["action"].oneOf("workspace_identity", "list", "profiles", "admissions",
                                                     "detail", "messages", "task_sources", "receipt")
        }
        return body["kind"].oneOf("legacy_preview", "snapshot_verify", "transcript", "history_page", "history_export_text",
                                  "history_pane_views", "provider_validation_preview", "provider_validation_inspect")
    }

    func validateMutation() throws {
        if isCompatibilityChange { return }
        guard let body, !kind.isEmpty || path == "/api/ledger/memory", !isRead, !body.containsCredentials,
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
            if kind == "set_run_controls" {
                guard body["project_id"].present, body["expected_version"].nonnegative,
                      body["reset"].isBool, let limits = QueueLimits(body),
                      limits.enabled || !(limits.paused || limits.holdChecks || body["reset"].flag)
                else { throw DesktopError.invalid }
            }
        case "/api/delivery/command":
            guard kind == "checkout_delivery", UUID(uuidString: operationID) != nil,
                  body["target"].has("project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash"),
                  body["target"]["index"].isNull, body["action"].oneOf("apply", "undo", "keep"),
                  body["preview"].text.utf8.count == 64 else { throw DesktopError.invalid }
        case "/api/ledger/memory":
            guard body.fields.count == 4, body["project_id"].present, UUID(uuidString: operationID) != nil,
                  body["revision"].nonnegative, body["change"].validMemoryChange else { throw DesktopError.invalid }
        case "/api/ledger/correction":
            guard kind == "ledger_correction", UUID(uuidString: operationID) != nil,
                  body.has("project_id", "entry_id", "text"), body["text"].text.utf8.count <= 1024
            else { throw DesktopError.invalid }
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
              body == nil || body?.fields.isEmpty == false || isCompatibilityChange else { throw DesktopError.invalid }
        let envelope: J = ["incarnation": .string(identity.incarnation), "path": .string(path),
                           "method": body == nil ? "GET" : "POST", "body": body ?? .null]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes, .sortedKeys]
        if let body, path == "/api/ledger/lessons" || path == "/api/ledger/memory" {
            guard try encoder.encode(body).count <= 32 * 1024 else { throw DesktopError.tooLarge }
            if path == "/api/ledger/lessons", !body.validLessonQuery { throw DesktopError.invalid }
        }
        let data = try encoder.encode(envelope)
        // Reserve space for the CLI's control envelope.
        guard data.count <= 1024 * 1024 - 4096 else { throw DesktopError.tooLarge }
        return data
    }
}

private extension J {
    var validCompatibilityStatus: Bool {
        let versions = self["conversation_versions"]
        return (fields["sequence"] == .null || self["sequence"].nonnegative)
            && ["updated_at", "expires_at", "last_checked_at"].allSatisfy {
                fields[$0] == .null || self[$0].timestampDate != nil
            }
            && self["automatic"].isBool && self["expired"].isBool && nullableStrings("problem")
            && versions.isArray && versions.items.allSatisfy(\.present)
    }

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

extension J {
    var lessonIdentity: J { ["entry_id": self["entry_id"], "fingerprint": self["fingerprint"]] }
}

private extension J {
    var lessonEntryID: Bool {
        text.utf8.count == 32 && text.allSatisfy { $0.isASCII && $0.isHexDigit }
    }

    var validLessonIdentity: Bool {
        fields.count == 2 && self["entry_id"].lessonEntryID && self["fingerprint"].isDigest
    }

    var validLessonSelection: Bool {
        (1...16).contains(items.count) && items.allSatisfy(\.validLessonIdentity)
            && Set(items.map { $0["entry_id"].text }).count == items.count
    }

    var validMemoryChange: Bool {
        switch self["action"].text {
        case "clear": return fields.count == 1
        case "set_enabled": return fields.count == 2 && self["enabled"].isBool
        case "stop": return fields.count == 2 && self["targets"].validLessonSelection
        case "verify": return fields.count == 2 && self["target"].validLessonIdentity
        default: return false
        }
    }

    var validLessonCursor: Bool {
        fields.count == 4 && has("at", "id") && self["revision"].nonnegative && self["sequence"].nonnegative
    }

    var validLessonQuery: Bool {
        let task = self["task_id"], entry = self["entry_id"], before = self["before"]
        guard self["project_id"].present, task.isNull || task.present, entry.isNull || entry.lessonEntryID,
              before.isNull || before.validLessonCursor else { return false }
        let parameters = Set(fields.keys).subtracting(["project_id", "view", "task_id"])
        switch fields["view"]?.text ?? "lessons" {
        case "settings": return task.isNull && parameters.isEmpty
        case "context": return task.present && parameters.isSubset(of: ["before"])
        case "compare": return task.isNull && parameters == ["entries"] && self["entries"].validLessonSelection
        case "explain": return task.present && entry.present && parameters == ["entry_id"]
        case "lessons", "recurring":
            if entry.present { return self["view"] != "recurring" && parameters == ["entry_id"] }
            return parameters.isSubset(of: ["query", "path", "before", "entry_id"])
                && (self["path"].isNull || self["path"].present)
                && (self["query"].isNull || self["query"].isString && self["query"].text.utf8.count <= 256)
        default: return false
        }
    }

    var lessonDetail: Bool {
        lessonIdentity.validLessonIdentity && has("task_id", "attempt_id", "role", "provider", "observation",
            "path", "check_id", "run_id", "snapshot_id", "accepted_at") && nullableStrings("check_name")
            && self["availability"].oneOf("available", "awaiting_delivery", "awaiting_proof")
    }

    var comparedLesson: Bool {
        lessonDetail && self["availability"] == "available" && self["exposure"].oneOf("none", "confirmed", "uncertain")
    }

    var lessonReceipt: Bool {
        guard has("id", "attempt_id", "session_id", "role_generation_id", "transcript_epoch", "role", "provider", "reserved_at"),
              fields["served_at"] == .null || self["served_at"].present,
              self["items"].isArray, (1...3).contains(self["items"].items.count) else { return false }
        return self["items"].items.allSatisfy { item in
            if item["availability"] == "unavailable" { return item.fields.count == 1 }
            return item.lessonDetail && item["revision"].isDigest
                && (item.fields["reason"] == .null || item["reason"].oneOf("path", "terms"))
        }
    }

    func matchesLessons(_ request: J) -> Bool {
        let controls = self["controls"], next = self["next"], rows = self["items"].items
        guard matches(request, "project_id"), fields["task_id"] == request["task_id"],
              controls["enabled"].isBool, controls["revision"].nonnegative, controls["sequence"].nonnegative,
              self["items"].isArray, fields["next"] != nil,
              next.isNull || (next.validLessonCursor && next.matches(controls, "revision", "sequence")),
              request["before"].isNull || request["before"].matches(controls, "revision", "sequence")
        else { return false }
        if request["entry_id"].present {
            guard next.isNull else { return false }
            if self["unavailable"].flag { return rows.isEmpty && self["match"].isNull }
            guard rows.count == 1, rows[0].lessonDetail, rows[0].matches(request, "entry_id") else { return false }
            if request["view"] == "explain" {
                return self["match"].oneOf("served", "selected_unconfirmed", "no_selection", "unknown")
            }
        }
        if request["view"] == "compare" {
            return next.isNull && rows.allSatisfy(\.comparedLesson)
                && rows.map(\.lessonIdentity) == request["entries"].items
        }
        guard rows.count <= 10 else { return false }
        switch request["view"].text {
        case "settings": return rows.isEmpty && next.isNull
        case "context": return rows.allSatisfy(\.lessonReceipt)
        case "recurring":
            guard self["window"] == 20 else { return false }
            return rows.allSatisfy { group in
                let sources = group["sources"].items
                guard (2...20).contains(sources.count), sources.first?["entry_id"] == group["entry_id"],
                      sources.allSatisfy(\.comparedLesson),
                      sources.contains(where: { $0.matchesLessonFilter(request) }) else { return false }
                let tasks = Set(sources.map { $0["task_id"].text })
                let support = Set(sources.filter { $0["exposure"] == "none" }.map { $0["task_id"].text })
                return tasks.count >= 2 && group["tasks"].number == Int64(tasks.count)
                    && group["support"].number == Int64(support.count)
            }
        default: return rows.allSatisfy { $0.lessonDetail && $0.matchesLessonFilter(request) }
        }
    }

    func matchesLessonFilter(_ request: J) -> Bool {
        (request["task_id"].isNull || matches(request, "task_id")) && (request["path"].isNull || matches(request, "path"))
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
            if request.path == "/api/compatibility" {
                throw status == 404 ? DesktopError.unsupported : DesktopError.invalid
            }
            if request.isCompatibilityChange && (status == 404 ||
                status == 422 && body["error"].text.contains("Check for an app update")) {
                throw DesktopError.unsupported
            }
            if request.isRead {
                if status == 404 || !body["protocol_error"].isNull { throw DesktopError.unsupported }
                if [408, 429, 502, 503, 504].contains(status) { throw DesktopError.unavailable }
                if request.path == "/api/ledger/lessons", status == 409 { throw DesktopError.stale }
                throw DesktopError.refused(terminal: false)
            }
            let id = body["operation_id"]
            let exact = id.present && id.text == request.operationID
            let preflight = [400, 401, 403, 413, 415, 422].contains(status) && body.fields["operation_id"] == nil
            if request.path == "/api/ledger/memory" {
                if status == 409, !body["protocol_error"].isNull, body.fields["operation_id"] == nil,
                   body.fields["outcome_unknown"] == nil {
                    throw DesktopError.unsupported
                }
                guard preflight || (status == 409 && exact) else { throw DesktopError.uncertain }
            }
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
    func matchesAcceptedFiles(_ value: J) -> Bool {
        guard let body, body.fields.count == 6,
              value.has("project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash", "index"),
              let index = value["index"].number, index >= 0,
              let count = value["entry_count"].number, count >= index,
              let bytes = value["total_bytes"].number, (0...104_857_600).contains(bytes),
              value["entries"].isArray else { return false }
        let entries = value["entries"].items
        guard entries.count <= count - index, entries.isEmpty == (count == 0) else { return false }
        return entries.allSatisfy { entry in
            guard !entry["path"].text.isEmpty, entry["mode"].nonnegative, entry["deleted"].isBool,
                  let size = entry["bytes"].number, (0...10_485_760).contains(size) else { return false }
            if entry["kind"] == "file" {
                return !entry["deleted"].flag && entry["data"].isString && entry["hash"].present &&
                    entry["symlink_target"].isNull
            }
            guard size == 0, entry["data"].isNull, entry["hash"].isNull else { return false }
            return entry["deleted"].flag
                ? entry["kind"] == "deleted" && entry["symlink_target"].isNull
                : entry["kind"] == "symlink" && !entry["symlink_target"].text.isEmpty
        }
    }

    func matchesAcceptedPatch(_ value: J) -> Bool {
        guard let body, body.fields.count == 4,
              value.has("task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "task_id", "attempt_id", "snapshot_id", "candidate_hash") else { return false }
        if value["kind"] == "blocked" {
            let files = value["files"]
            guard files.isArray, value["patch_base64"].isNull, value["sha256"].isNull else { return false }
            if files.items.isEmpty { return value["reason"].oneOf("no_changes", "too_large") }
            return value["reason"] == "unsupported_files" && files.items.allSatisfy {
                $0["path"].present && $0["reason"].oneOf("binary", "link", "permissions", "too_large", "unsafe_path")
            }
        }
        guard value["kind"] == "patch", (value["file_count"].number ?? 0) > 0,
              value["files"].isNull, value["reason"].isNull,
              let data = Data(base64Encoded: value["patch_base64"].text), !data.isEmpty else { return false }
        return value["sha256"].text == SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    func matchesDiff(_ value: J) -> Bool {
        guard let body, value.has("task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "task_id", "attempt_id", "snapshot_id", "candidate_hash"),
              value.fields["index"] == body["index"] else { return false }
        if let previous = body.fields["review_snapshot_id"] {
            guard previous.present, value["baseline"] == previous else { return false }
        }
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
        if route.hasPrefix("/api/projects/") {
            let parts = route.split(separator: "/")
            return parts.count == 4 && parts[3] == "role-preparations" && value.isArray
                && value.items.allSatisfy { $0.fields["task_id"] == .null && $0.fields["requested_revision"] == .null }
        }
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
        case "/api/compatibility": return value.validCompatibilityStatus
        case "/api/restart-preview":
            return value["decision_schema"] == 1 && value["snapshot"]["notice"].isString && value["sessions"].isArray
                && value["sessions"].items.allSatisfy {
                    $0["decision"].validDecision && $0["can_resume_now"].isBool && $0["could_resume_after_confirmed_shutdown"].isBool
                        && $0["classification"].oneOf("resumable", "fresh_only", "blocked", "uncertain", "awaiting_approval", "complete")
                }
        case "/api/delivery/preview":
            guard let body, value["target"] == body else { return false }
            if !value["pending"].isNull {
                guard value["pending"]["target"] == body, value["pending"]["state"] == "interrupted",
                      value["pending"]["preview"].text.utf8.count == 64,
                      UUID(uuidString: value["pending"]["operation_id"].text) != nil else { return false }
            }
            if value["state"] == "blocked" { return value["reason"].present }
            return value["state"].oneOf("ready", "applied", "interrupted") &&
                value["action"].oneOf("apply", "undo") && value["root"].present &&
                value["preview"].text.utf8.count == 64 && value["files"].isArray &&
                (1...256).contains(value["files"].items.count) &&
                value["files"].items.allSatisfy { $0.has("path") && $0["status"].oneOf("added", "modified", "deleted") }
        case "/api/ledger/lessons":
            guard let body else { return false }
            return value.matchesLessons(body)
        case "/api/ledger/read":
            guard let body, value.matches(body, "project_id", "task_id"),
                  value["entries"].isArray, value["entries"].items.count <= 24,
                  value["deliveries"].isArray, value["deliveries"].items.count <= 20,
                  value["next"].isNull || value["next"].nonnegative else { return false }
            return value["entries"].items.allSatisfy {
                $0.has("id", "kind", "created_at") && $0["sequence"].nonnegative &&
                    (body["entry_id"].isNull || body["entry_id"] == $0["id"]) &&
                    ($0["withheld"].flag || ($0["text"].present &&
                        (body["task_id"].isNull || $0["task_id"] == body["task_id"])))
            }
        case "/api/task-reports/read":
            guard let body else { return false }
            return value.matchesTaskReport(body)
        case "/api/snapshot-diff": return matchesDiff(value)
        case "/api/accepted-patch": return matchesAcceptedPatch(value)
        case "/api/accepted-files": return matchesAcceptedFiles(value)
        case "/api/project-inspection":
            guard let body, value.matches(body, "kind") else { return false }
            if body["kind"] == "test_suggestions" {
                return value.matches(body, "project_id", "base_revision") && value["suggestions"].isArray
                    && value["suggestions"].items.allSatisfy { $0.has("command", "source", "purpose") }
            }
            guard value.matches(body, "path") else { return false }
            if body["kind"] == "folder" || body["kind"] == "head" {
                if !value["problem"].isNull { return value["problem"].oneOf("no_commit", "unreadable", "submodules") }
                return value.has("identity", "commit") && value.nullableStrings("branch")
                    && (value["dirty"].isNull || value["dirty"].isBool)
            }
            guard value.matches(body, "project_id", "base_revision") else { return false }
            if body["kind"] == "note_file" { return value["available"].flag }
            guard body["kind"] == "guides" else { return false }
            if body["path"].isNull {
                return value["paths"].isArray && value["paths"].items.count <= 2048 &&
                    value["paths"].items.allSatisfy { $0.present } && value["truncated"].isBool
            }
            return value["content"].isString && value["content"].text.utf8.count <= 256 * 1024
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
        case "snapshot_verify":
            return value.matches(body, "snapshot_id") && value["verified"].isBool &&
                (value["live_drift"].isNull || value["live_drift"].isBool)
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
        if isCompatibilityChange {
            guard response.validCompatibilityStatus,
                  path != "/api/compatibility/settings" ||
                  (response["automatic"] == body["automatic"] &&
                   (body["local_checks"].isNull || response["local_checks"] == body["local_checks"]))
            else { throw DesktopError.uncertain }
            return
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
        case "/api/delivery/command":
            valid = result.matches(body, "operation_id", "target", "action", "preview") &&
                (result["state"] == "kept" || (body["action"] != "keep" &&
                    (result["state"] == "interrupted" || (body["action"] == "apply" ? result["state"] == "applied" : result["state"] == "undone"))))
        case "/api/ledger/memory":
            let change = body["change"]
            valid = response.fields.count == 1 && result.fields.count == 5 && result["state"] == "memory_saved"
                && result.matches(body, "operation_id", "project_id")
                && result["revision"].follows(body["revision"]) && result["enabled"].isBool
                && (change["action"] != "set_enabled" || result["enabled"] == change["enabled"])
        case "/api/ledger/correction":
            valid = result["state"] == "correction_saved" && result["id"].present &&
                result.matches(body, "operation_id", "project_id", "entry_id")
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
        case "authorize_task_access":
            return task && advanced && state == "ready" && detail["task_access"] == true &&
                detail["scope_hash"] == command["scope_hash"] && detail["grant_id"] == command["operation_id"]
        case "revoke_task_access":
            return task && advanced && state == "task_access_revoked" && detail["grant_id"] == command["grant_id"]
        case "control":
            guard task, advanced else { return false }
            switch command["action"].text {
            case "run_next": return state.oneOf("run_next_requested", "control_requested")
            case "continue": return state.oneOf("continued", "main_resume_failure_released", "control_requested")
            case "continue_manager": return state == "manager_stop_released"
            case "stop_manager": return state == "manager_stop_held"
            case "change_manager_interrupt": return state == "manager_change_interrupt_requested"
            case "change_manager_safe_boundary": return state == "manager_change_waiting_safe_boundary"
            case "cancel" where command["payload"]["queued_probe"].present:
                return state == "queued_probe_cancelled" && detail["admission_id"] == command["payload"]["queued_probe"]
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
        case "add_project", "register_project": return type == "project" && state == "created" && version == 1
        case "set_run_controls":
            let limits = detail["run_controls"]
            return type == "project" && entity == command["project_id"] && advanced && state == "run_controls_updated"
                && limits.matches(command, "enabled", "paused", "start_limit", "failure_limit", "concurrency_limit", "hold_checks")
                && limits["starts"].nonnegative && limits["consecutive_failures"].nonnegative
                && (!command["reset"].flag || (limits["starts"] == 0 && limits["consecutive_failures"] == 0))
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
        case "request_plan_changes":
            return task && advanced && state == "plan_changes_requested" &&
                detail.matches(command, "project_id", "attempt_id", "plan_hash", "feedback", "authorize_extra_review")
        case "progression":
            let effect = detail["effect"]
            guard task, advanced, detail["actor"] == "human_control", detail["decision"] == command,
                  state == effect["outcome"] else { return false }
            switch command["action"].text {
            case "grant", "until_approved", "revoke", "set_cap": return state == "capacity_updated"
            case "review", "repair", "waive": return state == command["action"]
            case "accept":
                return state.oneOf("accepted_with_exceptions", "accepted_without_independent_verification")
                    && effect["accepted_snapshot_id"].present && effect["live_drift"].isBool
            case "refresh": return state == "inspect_refreshed_main" && effect["snapshot_id"].present && effect["manifest_hash"].present
            case "retire": return state.oneOf("reservation_retired", "review_retired")
            case "replan":
                return state == "replan_created_pending_quiescence" && effect["intent_id"].present
                    && effect["child_attempt_id"].present && effect["child_attempt_id"] != command["attempt_id"]
            case "fresh_plan": return state == "queue_required_without_file_carryover"
            case "adopt": return state == "policy_adopted"
            default: return false
            }
        case "extend_review_budget": return task && advanced && state == "review_budget_extended"
        case "verify_main_checkout":
            if command.fields["role"] == nil && command["publish_functional"].flag {
                guard detail["local_writer_check"].flag, detail["probe_id"].present, detail["max_turns"] == 0,
                      detail["writer_admission"].has("id", "core_key", "version", "contract"),
                      detail["task_id"] == command["task_id"], detail["actor_settings"]["profile_revision_id"].present
                else { return false }
            }
            return task && state == "main_verification_requested" && version == command["expected_version"]
                && detail["actor"] == (command.fields["role"] ?? "single_agent") && !detail["authorization"].isNull
                && detail["publish_functional"].flag == command["publish_functional"].flag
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
        case "cancel_setup_preparation":
            return setup && state == "aborted" && version.follows(command["expected_project_version"])
                && command.has("project_id", "setup_operation_id", "discovery_attempt_id")
                && detail.matches(command, "project_id", "setup_operation_id", "discovery_attempt_id")
                && detail.nullableStrings("restored_setup_operation_id") && detail.has("readiness")
                && detail.nullableStrings("reason")
                && (detail["restored_setup_operation_id"].isNull ||
                    (detail["restored_setup_operation_id"].present && detail["restored_setup_operation_id"] != entity))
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
}

extension J {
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

    func matchesTripSetup(_ id: J, for project: J) -> Bool {
        guard id.boundedIdentifier else { return false }
        return id.matchesIdentifier(project["trip"]["setup_operation_id"]) ||
            id.matchesIdentifier(activeTripSetup(for: project)["setup_operation_id"])
    }

    func resolves(_ target: J) -> Bool {
        let kind = target["kind"].text
        if kind == "diagnostics" { return true }
        let project = row("projects", target["project_id"].text)
        if kind == "permission_request" {
            let request = row("permission_requests", target["request_id"].text)
            if !row("active_sessions", request["session_id"].text)["setup_operation_id"].isNull {
                return setupAgent(for: request) != nil && request["actionable"].flag &&
                    request["revision"] == target["request_revision"] &&
                    request.matches(target, "project_id", "task_id", "attempt_id", "session_id")
            }
        }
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
}

private extension J {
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
            case "add_project", "register_project", "relink_project", "update_project_settings", "upsert_check_suite", "remove_check_suite",
                 "set_queue_paused", "set_run_controls", "create_task", "update_task", "archive", "restore", "delete_draft_task", "make_ready",
                 "add_dependency", "remove_dependency", "record_integration", "set_role_settings", "activate_task_profile",
                 "normalize_legacy_task",
                 "approve_plan", "request_plan_changes", "progression", "extend_review_budget", "human_review", "replan_missing_checks", "add_task_comment",
                 "guidance", "edit_guidance", "cancel_guidance", "set_task_knowledge", "prepare_next_run_knowledge",
                 "reauthorize_attempt_guidance", "upsert_profile_set", "archive_profile_set", "upsert_task_recipe",
                 "upsert_single_agent_recipe", "archive_task_recipe", "create_draft_from_recipe", "upsert_recipe_schedule",
                 "pause_recipe_schedule", "resume_recipe_schedule", "archive_recipe_schedule": return .resend
            case "trip":
                return body["action"].oneOf("inspect_project", "adopt_installation", "begin_setup", "cancel_setup_preparation", "save_setup_draft",
                    "revise_setup_draft", "change_setup_manager", "authorize_setup_probes", "prepare_runtime_admission",
                    "authorize_runtime_admission", "publish_runtime_proof", "finalize_installation", "authorize_installation",
                    "apply_installation", "recover_installation", "migrate_attempt", "authorize_implementation",
                    "authorize_additional_explorer", "revoke_check_permission_rule") ? .resend : .inspect
            default: return .inspect
            }
        case "/api/delivery/command": return kind == "checkout_delivery" ? .resend : .inspect
        case "/api/ledger/memory": return .resend
        case "/api/ledger/correction": return kind == "ledger_correction" ? .resend : .inspect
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
    var ticketCommand: J? {
        guard let body else { return nil }
        if path == "/api/operation", kind == "workflow" {
            let command = body["command"]
            return command["kind"].oneOf("create_task", "set_task_workflow") ? command : nil
        }
        guard path == "/api/command", body["kind"].oneOf(
            "create_task", "make_ready", "set_queue_paused", "set_run_controls", "update_task", "set_role_settings",
            "activate_task_profile", "add_dependency", "remove_dependency", "record_integration",
            "archive", "restore", "delete_draft_task", "normalize_legacy_task"
        ) else { return nil }
        return body
    }

    // Ticket versions do not pin automatic pickup, repository bindings or
    // writer configuration. Keep only a digest of the reviewed choices.
    func ticketReview(in snapshot: J, projectID: String, taskID: String) -> Data? {
        guard let command = ticketCommand else { return nil }
        let project = snapshot.row("projects", projectID)
        let execution = snapshot["workflow_execution"].items.filter { $0["project_id"].text == projectID }
        guard project.has("repository_path", "repository_identity", "base_revision"),
              project["version"].nonnegative, project["queue_paused"].isBool,
              case .object = project["settings"], snapshot["check_suites"].isArray,
              snapshot["workflow_execution"].isArray, execution.count <= 1,
              command["project_id"].isNull || command["project_id"].text == projectID else { return nil }
        let trip = project["trip"]
        var pins: [J] = [project["id"], project["version"], project["queue_paused"], project["repository_path"],
                         project["repository_identity"], project["base_revision"], project["settings"],
                         trip["readiness"], trip["active_config_revision_id"], trip["configuration"],
                         execution.first ?? .null]
        let suites = snapshot["check_suites"].items.filter { $0["project_id"].text == projectID }
        pins.append(.array(suites))
        if command["kind"].oneOf("create_task", "set_queue_paused", "set_run_controls") {
            guard command["project_id"].text == projectID else { return nil }
            if command["selection"]["family"] == "single_agent" && execution.isEmpty { return nil }
            if command["kind"].oneOf("set_queue_paused", "set_run_controls") {
                guard command["expected_version"] == project["version"] else { return nil }
                if !project["run_controls"].isNull { pins.append(project["run_controls"]) }
                let queued = snapshot["tasks"].items.filter {
                    $0["project_id"].text == projectID && $0["lifecycle"] == "ready" && !$0["archived"].flag
                }
                pins.append(.array(queued))
            }
        } else {
            let ticket = snapshot.row("tasks", taskID)
            guard command["task_id"].text == taskID, ticket["project_id"].text == projectID,
                  ticket["version"].nonnegative, ticket["version"] == command["expected_version"] else { return nil }
            if (ticket["workflow"]["family"] == "single_agent" || command["selection"]["family"] == "single_agent")
                && execution.isEmpty { return nil }
            pins += [ticket["id"], ticket["version"], ticket["lifecycle"], ticket["archived"], ticket["workspace_mode"],
                     ticket["workflow"], ticket["role_overrides"], ticket["role_settings"], ticket["active_attempt"]["id"]]
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        guard let bytes = try? encoder.encode(pins) else { return nil }
        return Data(SHA256.hash(data: bytes))
    }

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

fileprivate enum FormJournalPhase: String, Codable {
    case preparing, refused, confirmed
}

struct SavedMutation: Codable, Equatable {
    let id: UUID
    let savedAt: Int64?
    fileprivate(set) var formID: UUID?
    fileprivate var formPhase: FormJournalPhase?
    let identity: DesktopIdentity
    fileprivate(set) var revision: String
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
    private let ticketReview: Data?
    private let paneGeneration: String?
    fileprivate var process: ConversationProcess?
    fileprivate(set) var reconciliationID: UUID?
    fileprivate var retainedReceipt: J?

    var recovery: DesktopRecovery {
        guard let request else { return .inspect }
        if request.ticketCommand != nil && ticketReview == nil { return .inspect }
        if request.kind == "create_draft_from_recipe" && draftVersion == nil { return .inspect }
        if request.kind == "upsert_recipe_schedule" && schedulePaused == nil { return .inspect }
        if request.preparesProjectRuntime && runtimeReview == nil { return .inspect }
        if request.kind == "history_pane_open" && paneGeneration == nil { return .inspect }
        return request.recovery
    }

    init(identity: DesktopIdentity, revision: String, projectID: String, taskID: String,
         request: DesktopRequest, title: String, detail: String, snapshot: J = .null, paneGeneration: String? = nil) throws {
        guard !request.isCompatibilityChange else { throw DesktopError.unsupported }
        try request.validateMutation()
        let payload = try request.encoded(for: identity)
        id = UUID()
        savedAt = Int64(Date().timeIntervalSince1970)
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
        ticketReview = request.ticketReview(in: snapshot, projectID: projectID, taskID: taskID)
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

    fileprivate func ticketRetryBlock(in snapshot: J) -> String? {
        guard let request, request.ticketCommand != nil else { return nil }
        guard let ticketReview else {
            return "We couldn’t verify the original task settings. Review the task before making a new request."
        }
        guard request.ticketReview(in: snapshot, projectID: projectID, taskID: taskID) == ticketReview else {
            return "Task, project or queue settings changed. Check the task before making a new request."
        }
        return nil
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

enum DesktopFormKind: String, Codable {
    case ticket, setup, checkSuite, review

    // Only editable values cross the persistence boundary. Rebuild service evidence,
    // conversation previews and all consent from the live workspace.
    fileprivate func accepts(_ fields: J) -> Bool {
        guard !fields.fields.isEmpty, !fields.containsCredentials else { return false }
        if self == .review { return ReviewDraft(fields) != nil }
        func profile(_ value: J) -> Bool {
            !value.fields.isEmpty && value.fields.allSatisfy {
                if self == .setup && ($0.key == "clearTier" || $0.key == "useBuiltIn") {
                    return $0.value.isBool
                }
                return ["provider", "model", "effort"].contains($0.key) && $0.value.isString
            }
        }
        for (key, value) in fields.fields {
            switch (self, key) {
            case (.ticket, "edit"), (.ticket, "role"), (.ticket, "title"), (.ticket, "description"),
                 (.ticket, "criteria"), (.ticket, "configuration"), (.ticket, "profile"),
                 (.ticket, "dependency"), (.ticket, "reference"), (.setup, "name"), (.setup, "guidance"),
                 (.setup, "documentation"), (.setup, "coverage"), (.setup, "cmux"), (.setup, "family"),
                 (.checkSuite, "name"), (.checkSuite, "executable"), (.checkSuite, "position"), (.checkSuite, "timeout"):
                guard value.isString else { return false }
            case (.ticket, "single"), (.ticket, "main"), (.ticket, "parallel"), (.checkSuite, "enabled"):
                guard value.isBool else { return false }
            case (.ticket, "priority"):
                guard value.number != nil else { return false }
            case (.ticket, "checks"), (.ticket, "regressionChecks"), (.checkSuite, "arguments"):
                guard value.isArray, value.items.allSatisfy(\.isString) else { return false }
            case (.ticket, "roles"), (.setup, "profiles"):
                guard case .object = value, value.fields.values.allSatisfy(profile) else { return false }
            case (.ticket, "teamPreset"):
                guard value.fields.count == 3, UUID(uuidString: value.id) != nil, value["name"].present,
                      (1...Int64(UInt32.max)).contains(value["revision"].number ?? 0) else { return false }
            case (.ticket, "ledgerReference"):
                guard value.fields.count == 3, value.has("project_id", "title", "id") else { return false }
            case (.setup, "manager"), (.ticket, "writerChoice"):
                guard profile(value) else { return false }
            case (.setup, "commands"), (.setup, "profileIDs"):
                guard case .object = value, value.fields.values.allSatisfy(\.isString) else { return false }
            case (.ticket, "source"):
                guard value.fields.count == 2, value["conversation_id"].present, value["messages"].isArray,
                      value["messages"].items.allSatisfy({ $0.fields.count == 2 && $0.has("message_id", "content_hash") })
                else { return false }
            default: return false
            }
        }
        return true
    }
}

// Keep only the validated creation outcome while local cleanup is pending.
fileprivate struct TicketCreation: Equatable {
    private enum Status: String {
        case created, backlog, ready
        case profilePending = "profile_pending"
        case baselineStale = "start_baseline_stale"
    }

    let id: String
    let missingRole: String?
    private let status: Status

    init?(saved: SavedMutation, request: DesktopRequest, result: J) throws {
        guard saved.formID != nil, let command = request.ticketCommand, command["kind"] == "create_task" else { return nil }
        guard saved.request == request, command["project_id"].present, command["project_id"].text == saved.projectID,
              result["operation_id"].matchesIdentifier(.string(saved.operationID)),
              request.commandMatches(command, result), result["entity_id"].boundedIdentifier,
              result["project_id"].isNull || result["project_id"] == command["project_id"],
              result["detail"]["project_id"].isNull || result["detail"]["project_id"] == command["project_id"],
              let status = Status(rawValue: result["state"].text) else { throw DesktopError.uncertain }
        id = result["entity_id"].text
        self.status = status
        let missing = result["detail"]["missing_role"].text
        missingRole = status == .profilePending && RunRole.tripOrder.contains(missing) ? missing : nil
    }

    var message: String {
        switch status {
        case .created, .backlog:
            return "Task saved in Drafts. Don’t create it again."
        case .ready:
            return "Task created and queued. With automatic starts, work may already be using credits. Don’t create it again."
        case .profilePending:
            if let missingRole {
                return "Draft saved in the project. Check \(desktopWords(missingRole).capitalized) access, then return to the task to queue it."
            }
            return "Draft saved in the project. Review task access before queueing. Don’t create it again."
        case .baselineStale:
            return "Draft saved in the project. Review the folder and saved commit before queueing. Don’t create it again."
        }
    }
}

struct DesktopForm: Codable, Equatable, Identifiable {
    struct Scope: Codable, Equatable {
        var identity: DesktopIdentity
        let kind: DesktopFormKind
        let projectID, repository, path, baseRevision: String
        let projectVersion: Int64
        let taskID: String
        let taskVersion: Int64?
        let setupID, setupRevision: String
        var reviewedResult: ReviewedResult?
    }

    struct Confirmation: Equatable {
        let id: UUID
        let scope: Scope
        fileprivate let creation: TicketCreation?
        var createdTicketID: String? { creation?.id }

        func matches(_ form: DesktopForm) -> Bool {
            id == form.id && scope == form.scope
        }
    }

    let id: UUID
    let scope: Scope
    fileprivate(set) var fields: J = .null
    fileprivate(set) var intent: UUID?
    fileprivate var stamp = UUID()

    fileprivate func matches(_ request: DesktopRequest) -> Bool {
        guard let body = request.body, request.recovery == .resend else { return false }
        let command = request.kind == "workflow" ? body["command"] : body
        let project = command["project_id"].text == scope.projectID
        switch scope.kind {
        case .ticket:
            if scope.taskID.isEmpty {
                return project && command["kind"] == "create_task" && command["conversation_source"] == fields["source"]
            }
            return command["task_id"].text == scope.taskID && command["expected_version"].number == scope.taskVersion
                && command["kind"].oneOf("update_task", "set_task_workflow", "set_role_settings", "add_dependency", "record_integration")
        case .setup:
            if command["kind"] == "set_project_workflow_default" {
                return project && command["expected_version"].nonnegative && command["family"] == fields["family"]
            }
            return command["kind"] == "trip" && command["expected_project_version"].number == scope.projectVersion
                && (command["project_id"].isNull || project)
                && ((command["action"] == "begin_setup" && project) || (command["action"].oneOf("save_setup_draft", "revise_setup_draft")
                    && !scope.setupID.isEmpty && command["setup_operation_id"].text == scope.setupID))
        case .checkSuite:
            return project && command["kind"] == "upsert_check_suite" && command["expected_version"].number == scope.projectVersion
        case .review:
            guard let draft = ReviewDraft(fields), !draft.text.isEmpty else { return false }
            return scope.reviewedResult?.matches(command, taskID: scope.taskID) == true &&
                command["feedback"].text.utf8.elementsEqual(draft.text.utf8)
        }
    }
}

enum DesktopFormStatus: Equatable {
    case unsaved, saving, saved, failed, stale, uncertain
}

private struct DesktopForms: Codable {
    var version = 1
    var records: [DesktopForm] = []
}

struct DesktopJournal: Sendable {
    private static let queue = DispatchQueue(label: "com.agentpane.desktop.recovery")
    private static let limit = 2 * 1024 * 1024
    private let root: URL

    init(root: URL = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")) {
        self.root = root
    }

    func evidenceLinks(for result: EvidenceResult, replacing previous: EvidenceLinks? = nil,
                       with next: EvidenceLinks? = nil) async throws -> EvidenceLinks {
        try await access(result.identity.instanceKey) { directory in
            let name = "evidence-\(result.id).json"
            let current: EvidenceLinks
            if let bytes = try self.readFile(directory, name: name) {
                current = try JSONDecoder().decode(EvidenceLinks.self, from: bytes)
                guard current.valid(for: result) else { throw DesktopError.storage }
            } else {
                current = EvidenceLinks(result: result.id)
            }
            guard let next else { return current }
            guard previous == current, next.valid(for: result) else { throw DesktopError.stale }
            try self.writeFile(next, directory: directory, name: name)
            return next
        }
    }

    func load(_ key: String) async throws -> SavedMutation? {
        try await access(key) { directory in
            let record = try self.current(directory, key: key)
            if let record, record.formPhase != nil {
                // A prior rename may have succeeded just before a failed sync.
                try self.sync(directory)
                try self.finishFormTransition(record, in: directory)
                return nil
            }
            return record
        }
    }

    func save(_ record: SavedMutation, replacing previous: SavedMutation? = nil, form: DesktopForm? = nil) async throws {
        try await access(record.identity.instanceKey) { directory in
            guard try self.current(directory, key: record.identity.instanceKey) == previous else { throw DesktopError.pending }
            guard record.formID == form?.id, record.formPhase == nil else { throw DesktopError.storage }
            if var marked = form {
                guard previous == nil, marked.intent == nil, marked.scope.identity == record.identity,
                      marked.scope.projectID == record.projectID,
                      let request = record.request, marked.matches(request),
                      try self.forms(in: directory).records.contains(marked) else { throw DesktopError.stale }
                // Only the final replacement publishes a sendable request. A
                // preparing record proves the sender never left this lock.
                var preparing = record
                preparing.formPhase = .preparing
                try self.write(preparing, directory: directory, name: "pending.json")
                marked.intent = record.id
                try self.replaceForm(in: directory, previous: form, next: marked)
            }
            if var parent = previous {
                parent.process = parent.process ?? record.process
                parent.reconciliationID = record.reconciliationID
                guard parent == record, parent.recovery == .conversation else { throw DesktopError.storage }
            }
            try self.write(record, directory: directory, name: "pending.json")
        }
    }

    private func write(_ record: SavedMutation, directory: URL, name: String) throws {
        try writeFile(record, directory: directory, name: name)
        guard try current(directory, key: record.identity.instanceKey, name: name) == record else { throw DesktopError.storage }
    }

    private func writeFile<Value: Encodable>(_ record: Value, directory: URL, name: String) throws {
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
              try readFile(directory, name: name) == bytes else { throw DesktopError.storage }
        try sync(directory)
    }

    enum Resolution { case confirmed, refused, unknown }

    private func finishFormTransition(_ record: SavedMutation, in directory: URL) throws {
        guard let phase = record.formPhase, let id = record.formID, let request = record.request,
              record.reconciliationID == nil, request.recovery == .resend else { throw DesktopError.storage }
        let linked = try forms(in: directory).records.first { $0.id == id }
        if var form = linked, form.intent == record.id {
            guard form.scope.identity == record.identity, form.scope.projectID == record.projectID,
                  form.matches(request) else { throw DesktopError.storage }
            form.intent = nil
            try replaceForm(in: directory, previous: linked, next: phase == .confirmed ? nil : form)
        } else {
            // The form write may already have finished before an interruption.
            guard (phase == .confirmed ? linked == nil : linked?.intent == nil) else { throw DesktopError.storage }
        }
        try unlinkPending(in: directory)
    }

    private func unlinkPending(in directory: URL) throws {
        guard Darwin.unlink(directory.appendingPathComponent("pending.json").path) == 0 else { throw DesktopError.storage }
        try sync(directory)
    }

    func remove(_ record: SavedMutation, retaining receipt: J? = nil, resolution: Resolution = .unknown) async throws {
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
            if let id = record.formID, resolution != .unknown {
                let linked = try self.forms(in: directory).records.first { $0.id == id }
                guard linked?.intent == record.id, linked?.scope.identity == record.identity,
                      let request = record.request, linked?.matches(request) == true else { throw DesktopError.storage }
                var resolved = record
                resolved.formPhase = resolution == .confirmed ? .confirmed : .refused
                try self.write(resolved, directory: directory, name: "pending.json")
                try self.finishFormTransition(resolved, in: directory)
            } else {
                // Explicit removal of an unknown request never unlocks its draft.
                try self.unlinkPending(in: directory)
            }
        }
    }

    private func sync(_ directory: URL) throws {
        let fd = Darwin.open(directory.path, O_DIRECTORY | O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        guard fsync(fd) == 0 else { throw DesktopError.storage }
    }

    private func readFile(_ directory: URL, name: String) throws -> Data? {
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
        return bytes
    }

    private func current(_ directory: URL, key: String, name: String = "pending.json") throws -> SavedMutation? {
        guard let bytes = try readFile(directory, name: name) else { return nil }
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

    func updateProgress(_ key: String, with entries: [RunProgress]) async throws -> [RunProgress] {
        try await access(key) { directory in
            let name = "run-progress.json"
            let saved = try self.readFile(directory, name: name).map {
                try JSONDecoder().decode([RunProgress].self, from: $0)
            } ?? []
            let updated = RunProgress.merge(entries, into: saved)
            if saved != updated { try self.writeFile(updated, directory: directory, name: name) }
            return updated
        }
    }

    private func forms(in directory: URL) throws -> DesktopForms {
        guard let bytes = try readFile(directory, name: "forms.json") else { return DesktopForms() }
        let file = try JSONDecoder().decode(DesktopForms.self, from: bytes)
        var ids = Set<UUID>()
        guard file.version == 1, file.records.count <= 100, file.records.allSatisfy({ form in
            let scope = form.scope
            return ids.insert(form.id).inserted && scope.identity.instanceKey == directory.lastPathComponent
                && !scope.identity.incarnation.isEmpty && !scope.projectID.isEmpty && !scope.repository.isEmpty
                && !scope.path.isEmpty && scope.projectVersion >= 0 && scope.kind.accepts(form.fields)
                && ((scope.kind == .review) == (scope.reviewedResult != nil))
        }) else { throw DesktopError.storage }
        return file
    }

    fileprivate func loadForms(_ key: String) async throws -> [DesktopForm] {
        try await access(key) { try self.forms(in: $0).records }
    }

    fileprivate func verifyForm(_ form: DesktopForm) throws {
        try Self.queue.sync {
            try locked(form.scope.identity.instanceKey) { directory in
                guard try forms(in: directory).records.contains(form) else { throw DesktopError.stale }
            }
        }
    }

    private func replaceForm(in directory: URL, previous: DesktopForm?, next: DesktopForm?,
                             writing: DesktopForm? = nil) throws {
        guard let form = next ?? previous ?? writing, form.scope.identity.instanceKey == directory.lastPathComponent,
              previous == nil || (previous?.id == form.id && previous?.scope == form.scope) else { throw DesktopError.storage }
        var file = try forms(in: directory)
        let current = file.records.first { $0.id == form.id }
        guard current == previous || (writing != nil && current == writing) else { throw DesktopError.stale }
        file.records.removeAll { $0.id == form.id }
        if let next {
            guard file.records.count < 100, next.scope.kind.accepts(next.fields) else { throw DesktopError.storage }
            if next.scope.kind == .review && file.records.contains(where: { $0.scope.sameReview(as: next.scope) }) {
                throw DesktopError.stale
            }
            file.records.insert(next, at: 0)
        }
        try writeFile(file, directory: directory, name: "forms.json")
    }

    // A new task can change projects before it has an operation or task ID.
    // Replace its draft atomically without leaving copies in each project.
    fileprivate func moveTaskDraft(_ previous: DesktopForm, to next: DesktopForm) throws {
        guard previous.id == next.id, previous.intent == nil, next.intent == nil,
              previous.scope.identity == next.scope.identity,
              previous.scope.kind == .ticket, next.scope.kind == .ticket,
              previous.scope.taskID.isEmpty, next.scope.taskID.isEmpty,
              previous.fields["edit"] == "create", next.fields["edit"] == "create",
              previous.fields["source"].isNull, next.fields["source"].isNull,
              next.fields["ledgerReference"].isNull, next.scope.kind.accepts(next.fields)
        else { throw DesktopError.stale }
        try moveForm(previous, to: next)
    }

    fileprivate func resumeReview(_ previous: DesktopForm, in scope: DesktopForm.Scope) throws -> DesktopForm {
        guard previous.intent == nil, previous.scope.sameReview(as: scope) else { throw DesktopError.stale }
        let next = DesktopForm(id: previous.id, scope: scope, fields: previous.fields)
        try moveForm(previous, to: next)
        return next
    }

    private func moveForm(_ previous: DesktopForm, to next: DesktopForm) throws {
        try Self.queue.sync {
            try locked(previous.scope.identity.instanceKey) { directory in
                var file = try forms(in: directory)
                guard let index = file.records.firstIndex(of: previous) else { throw DesktopError.stale }
                file.records[index] = next
                try writeFile(file, directory: directory, name: "forms.json")
            }
        }
    }

    fileprivate func saveForm(_ form: DesktopForm, previous: DesktopForm?,
                              completion: @escaping @MainActor @Sendable (Bool) -> Void) {
        Self.queue.async {
            let result = Result {
                try self.locked(form.scope.identity.instanceKey) {
                    try self.replaceForm(in: $0, previous: previous, next: form)
                }
            }
            DispatchQueue.main.async { completion((try? result.get()) != nil) }
        }
    }

    // Navigation and AppKit termination must wait for already queued writes.
    fileprivate func flushForm(_ form: DesktopForm, previous: DesktopForm?, writing: DesktopForm?, discard: Bool = false) throws {
        try Self.queue.sync {
            try locked(form.scope.identity.instanceKey) { directory in
                if discard {
                    guard try current(directory, key: form.scope.identity.instanceKey)?.formID != form.id else { throw DesktopError.pending }
                    if previous == nil && writing == nil { return }
                }
                try replaceForm(in: directory, previous: previous, next: discard ? nil : form, writing: writing)
            }
        }
    }

    func verifySavedRequest(_ key: String, expected: SavedMutation?) throws {
        try Self.queue.sync {
            try locked(key) { directory in
                guard try current(directory, key: key) == expected else { throw DesktopError.pending }
                _ = try forms(in: directory)
            }
        }
    }

    private func access<T: Sendable>(_ key: String, _ work: @escaping @Sendable (URL) throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            Self.queue.async {
                do {
                    continuation.resume(returning: try self.locked(key, work))
                } catch let error as DesktopError {
                    continuation.resume(throwing: error)
                } catch {
                    continuation.resume(throwing: DesktopError.storage)
                }
            }
        }
    }

    func menuDirectory(for key: String) throws -> URL {
        guard key.utf8.count == 64, key.allSatisfy({ $0.isHexDigit }) else { throw DesktopError.storage }
        var directory = self.root
        var parent = stat()
        guard lstat(directory.path, &parent) == 0, parent.st_mode & S_IFMT == S_IFDIR,
              parent.st_uid == getuid() else { throw DesktopError.storage }
        for component in ["AgentPane", "Menu", key] {
            directory.appendPathComponent(component, isDirectory: true)
            guard Darwin.mkdir(directory.path, 0o700) == 0 || errno == EEXIST else { throw DesktopError.storage }
            var info = stat()
            // The host shares AgentPane with Instances and Services. Menu and its journals are private.
            let forbidden: mode_t = component == "AgentPane" ? 0o022 : 0o077
            guard lstat(directory.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
                  info.st_uid == getuid(), info.st_mode & forbidden == 0 else { throw DesktopError.storage }
        }
        return directory
    }

    private func locked<T>(_ key: String, _ work: (URL) throws -> T) throws -> T {
        let directory = try menuDirectory(for: key)
        // Serialize compare-and-replace across windows and app processes, only during local file access.
        let lock = directory.appendingPathComponent("requests.lock")
        let fd = Darwin.open(lock.path, O_RDWR | O_CREAT | O_EXLOCK | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw DesktopError.storage }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == getuid(),
              info.st_nlink == 1, info.st_mode & 0o077 == 0 else { throw DesktopError.storage }
        return try work(directory)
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

struct DesktopBinding: Equatable {
    let generation: UUID
    let freshness: UUID
    var revision: String
    let page: DesktopPage
    let project, task, session: String
    let target: J
}

private struct SetupPermissionReview: Equatable {
    let request, session: J
    let project, ownerTask: String
    let preparation: ObjectIdentifier?
    let tab: Int?
}

struct DesktopConfirmation: Identifiable {
    var presentation: PreparationPresentation? = nil
    let id = UUID()
    let title: String
    let detail: String
    var technicalDetail: String = ""
    fileprivate var binding: DesktopBinding
    fileprivate var action: Action
    var writerControl: WriterControl?
    fileprivate var setupPermission: SetupPermissionReview?

    fileprivate mutating func rebindWriter(to revision: String) {
        guard writerControl != nil, case .send(let request, var saved, nil, let validate, let success) = action else { return }
        saved.revision = revision
        binding.revision = revision
        action = .send(request, saved, nil, validate, success)
    }

    var isDestructive: Bool {
        switch action {
        case .discardDraft, .remove: return true
        case .send(let request, _, _, _, _):
            return request.ticketCommand?["kind"] == "delete_draft_task"
                || ["cmux_discard_unknown", "force_stop_exact_process"].contains(request.kind)
                || (request.path == "/api/ledger/memory" && request.body?["change"]["action"] == "clear")
                || (request.kind == "checkout_delivery" && request.body?["action"] == "undo")
        case .recover, .conversation: return false
        }
    }

    var authorizesTaskAccess: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.kind == "authorize_task_access"
    }

    fileprivate enum Action {
        case send(DesktopRequest, SavedMutation, DesktopForm?, ((J) -> Bool)?, ((J) -> Void)?)
        case recover(SavedMutation)
        case conversation(SavedMutation, ConversationRepair)
        case remove(SavedMutation)
        case discardDraft
    }
}

enum DesktopProviderTab: String, CaseIterable {
    case overview = "Overview"
    case usage = "Usage"
}

struct TicketFilters {
    var taskTab = TaskTab.overview
    var settingsTab: String?
    var boardSearch = ""
    var globalSearch = ""
    var needsAttention = false
    var workflow = ""
    var highPriority = false
}

struct LessonDestination: Equatable, Identifiable {
    let id = UUID()
    let projectID: String
    let taskID: String?
    let source: J?
    let receiptRevision: String?
}

struct LessonDraftRequest: Equatable, Identifiable {
    let id = UUID()
    let projectID: String
    let sources: [J]
    let guide: Bool
}

private struct DesktopReturn {
    let filters: TicketFilters
    let identity: DesktopIdentity?
    let binding: DesktopBinding
    let workspaceProject, repository: String
    let attentionID: String?
    let session: J
    let providerTab: DesktopProviderTab
    let history: HistorySelection
    let diagnostics: DiagnosticsView.Section?
    let sessionTab: Int?
    let projectPanel: String
}

@MainActor
final class DesktopModel: ObservableObject {
    @Published private(set) var savedProgress: [RunProgress] = []
    @Published private(set) var progressUnavailable = false
    var watchQuestion: (identity: DesktopIdentity, project: String, task: String, text: String)?

    func saveProgress(_ updates: [RunProgress], manual: Bool = false) {
        guard let identity else { return }
        Task {
            do {
                let saved = try await self.journal.updateProgress(identity.instanceKey, with: updates)
                guard self.identity == identity else { return }
                if saved != self.savedProgress { self.savedProgress = saved }
                self.progressUnavailable = false
                if manual {
                    let confirmed = updates.allSatisfy { entry in saved.contains { $0.savedAt == entry.savedAt && $0.attemptID == entry.attemptID } }
                    self.showError(confirmed ? "Progress saved on this Mac." :
                        "A more recent note is saved. Check the saved progress before trying again.")
                }
            } catch {
                guard self.identity == identity else { return }
                self.progressUnavailable = true
                if manual { self.showError("Couldn’t save progress. Check storage on this Mac and copy your note before leaving.") }
            }
        }
    }

    let awayHistory = AwayHistory()
    @Published var preparation: TaskPreparation?
    @Published var queuedFolderChecks: [String: TaskPreparation] = [:]
    var preparingCreation: (origin: DesktopIdentity, project: String, task: String, selection: J, fullAccess: Bool)?
    @Published var folderReview: TicketFolderReview?
    @Published var pendingTeamRole: (project: String, role: String, configuration: J)?
    @Published private(set) var state: J = .null {
        didSet { workspaceIndex = WorkspaceIndex(state) }
    }
    private(set) var workspaceIndex = WorkspaceIndex(.null)
    @Published private(set) var workspaceProjectID = ""
    @Published var ticketFilters = TicketFilters()
    var managedDataDirectory: String?
    private let keyboardWarning = "Choose Finish typing in Watch before leaving this session."
    @Published var terminalOwner = "" {
        didSet {
            if terminalOwner.isEmpty && message == keyboardWarning { message = "" }
        }
    }
    @Published var ledgerCitation: LedgerCitation?
    @Published private(set) var lessonGeneration = UUID()
    private var latestLessonControls: J = .null
    @Published private(set) var lessonDestination: LessonDestination?
    @Published private(set) var lessonDraft: LessonDraftRequest?
    @Published var projectSetupPanel: String?
    var currentProjectPanel = "Setup"
    var recipeSetupReturn: [String: RecipeSetupReturn] = [:]
    @Published var sessionTab: Int?
    @Published var history = HistorySelection()
    var historySection: HistorySection? {
        get { history.section }
        set { history.section = newValue }
    }
    @Published var diagnosticSection: DiagnosticsView.Section?
    let providerInspections = ProviderInspections()
    var requestedDraftList: String?
    var taskSettingsDestination: (id: String, version: J, destination: TaskSettingsDestination)?
    struct FollowUpDraft {
        let identity: DesktopIdentity
        let projectID: String
        let request: String
        let criteria: [String]
        let regressionChecks: [String]?
    }
    private(set) var followUpDraft: FollowUpDraft?
    @Published var creatingTicket = false {
        didSet { if !creatingTicket { followUpDraft = nil } }
    }
    @Published var choosingTaskProject = false
    var composingTask: Bool {
        page == .tickets && (creatingTicket || choosingTaskProject || (ticketHasEdits && taskID.isEmpty))
    }
    @Published private(set) var addProjectRequest: UUID?
    private var returnAfterAdding = false
    @Published var providerTab = DesktopProviderTab.overview {
        didSet { if oldValue != providerTab { clearReceipt() } }
    }
    @Published private var returnRoutes: [DesktopReturn] = []
    var returnPage: DesktopPage? { returnRoutes.last?.binding.page }
    var watchingTask: Bool {
        guard page == .sessions, let previous = returnRoutes.last?.binding else { return false }
        return previous.page == .inbox && !taskID.isEmpty && previous.task == taskID && previous.project == projectID
    }

    var visibleProjectID: String {
        switch page {
        case .board: return workspaceProjectID
        case .overview: return ""
        default: return projectID
        }
    }

    var workspaceTickets: [WorkspaceTicket] {
        workspaceProjectID.isEmpty ? workspaceIndex.tickets : (workspaceIndex.byProject[workspaceProjectID] ?? [])
    }

    // History may reopen a read-only archived task without returning it to the board.
    var selectedTask: WorkspaceTicket? {
        guard !task.isNull, !project.isNull, task["project_id"].text == project.id else { return nil }
        if task["archived"].flag {
            let sessions = state["active_sessions"].items.filter {
                !task["active_attempt"].id.isEmpty && $0["task_id"].text == taskID &&
                    $0["attempt_id"] == task["active_attempt"]["id"] && $0["setup_operation_id"].isNull
            }
            return WorkspaceTicket(task: task, project: project, sessions: sessions, action: .null)
        }
        return workspaceIndex.byProject[projectID]?.first { $0.id == taskID }
    }

    @Published private(set) var busy = false
    @Published private(set) var refreshing = false
    @Published private(set) var showingRefresh = false
    @Published private(set) var page = DesktopPage.overview {
        didSet {
            if oldValue != page {
                clearLessonNavigation()
                clearReceipt()
                if oldValue == .sessions {
                    requestedWatch = nil
                    watchInvalidated = false
                    sessionTab = nil
                }
                if oldValue == .projects {
                    projectSetupPanel = nil
                    currentProjectPanel = "Setup"
                }
                if oldValue == .history { history = HistorySelection() }
                if oldValue == .diagnostics { diagnosticSection = nil }
                if oldValue == .tickets {
                    ticketFilters.settingsTab = nil
                    choosingTaskProject = false
                    requestedDraftList = nil
                    ledgerCitation = nil
                    editingTicketID = nil
                }
            }
        }
    }
    @Published private(set) var target: J = .null
    @Published private(set) var promotion: J = .null
    @Published private(set) var pending: SavedMutation?
    private struct DeferredResolution: Equatable {
        let saved: SavedMutation
        let outcome: DesktopJournal.Resolution
        let creation: TicketCreation?
    }
    private var deferredResolution: DeferredResolution?
    private(set) var separatedRequestID: UUID?
    @Published private(set) var confirmation: DesktopConfirmation?
    @Published private(set) var problem: DesktopError?
    @Published private(set) var message = "" { didSet { isReceipt = false } }
    private var isReceipt = false

    private func receipt(_ text: String) {
        message = text
        isReceipt = true
    }

    private func clearReceipt() {
        if isReceipt { message = "" }
    }

    @Published private(set) var storageAvailable = false
    @Published private(set) var formsAvailable = false
    @Published private(set) var confirmedForm: DesktopForm.Confirmation?
    @Published private var localForms: [DesktopForm] = []
    private var formsKey: String?
    private var originals: [UUID: DesktopForm] = [:]
    private var writing: [UUID: DesktopForm] = [:]
    private var saveTasks: [UUID: Task<Void, Never>] = [:]
    @Published private var dirtyForms = Set<UUID>()
    @Published private var failedForms = Set<UUID>()
    @Published private(set) var checkedRequest: UUID?
    @Published private(set) var checkedRevision = ""
    @Published var editingTicketID: UUID? {
        didSet {
            if let oldValue, editingTicketID != oldValue {
                localForms.removeAll { $0.id == oldValue && $0.fields.isNull && $0.intent == nil }
            }
        }
    }
    var ticketHasEdits: Bool { editingTicketID != nil }
    var canTypeInTicket: Bool {
        !busy || (page == .tickets && ticketHasEdits && preparation?.requestID != nil)
    }
    @Published private var editedForms: [UUID: String] = [:]
    var editedForm: (id: UUID, name: String)? {
        editedForms.first.map { ($0.key, $0.value) }
    }
    @Published var projectID = "" {
        didSet {
            guard projectID != oldValue else { return }
            if page == .history { history = HistorySelection() }
            clearLessonNavigation()
            ledgerCitation = nil
            if pending?.request?.scopedProject != nil { checkedRequest = nil }
            if let confirmation, confirmation.binding.project != projectID {
                switch confirmation.action {
                case .send(let request, _, _, _, _) where request.scopedProject != nil:
                    self.confirmation = nil
                case .recover(let saved) where saved.request?.scopedProject != nil:
                    self.confirmation = nil
                default: break
                }
            }
            clearReceipt()
            clearTarget()
            if task["project_id"].text != projectID { taskID = "" }
            sessionID = ""
        }
    }
    @Published var taskID = "" {
        didSet {
            guard taskID != oldValue else { return }
            if page == .history { history.selectTask(taskID) }
            if page == .tickets { ticketFilters.settingsTab = nil }
            clearLessonNavigation()
            clearReceipt()
            clearTarget()
            sessionID = ""
            if task["project_id"].present && projectID != task["project_id"].text { projectID = task["project_id"].text }
        }
    }
    @Published var requestedWatch: WatchBinding?
    @Published private(set) var watchInvalidated = false
    @Published var sessionID = "" {
        didSet {
            if sessionID != oldValue {
                requestedWatch = nil
                watchInvalidated = false
                clearReceipt()
                clearTarget()
            }
        }
    }

    var task: J { state.row("tasks", taskID) }
    var project: J { state.row("projects", projectID) }
    var hasDraft: Bool { ticketHasEdits || !promotion.isNull || editedForm != nil || !dirtyForms.isEmpty }
    var hasOpenWork: Bool { hasDraft }
    var identity: DesktopIdentity? { client?.identity ?? draftIdentity }
    var readOnly: Bool { draftIdentity != nil || (problem != nil && !state.isNull) }
    var reconnecting: Bool {
        guard case .unavailable? = problem else { return false }
        return client != nil && !state.isNull && !draftDetached
    }
    private var draftIdentity: DesktopIdentity?
    private(set) var draftDetached = false
    var canRecover: Bool {
        guard !readOnly, storageAvailable, let pending, pending.identity == client?.identity,
              pending.recovery != .inspect else { return false }
        if pending.recovery == .resend {
            return checkedRequest == pending.id && checkedRevision == binding.revision && resendBlock == nil
        }
        return true
    }

    var resendBlock: String? {
        if let pending, pending.request?.ticketCommand != nil {
            guard pending.projectID == projectID else { return "Select the original project to review this request." }
            if let block = pending.ticketRetryBlock(in: state) { return block }
        }
        guard let pending, pending.recovery == .resend, let request = pending.request else { return nil }
        if request.kind == "progression" {
            guard pending.projectID == projectID, pending.taskID == taskID, task["project_id"].text == projectID else {
                return "Select the original project and task to check this decision."
            }
            let decisions = task["active_attempt"]["progression"]["decisions"].items
            if decisions.contains(where: { $0["decision"]["operation_id"].text == pending.operationID }) {
                return "This decision is in History. Check the saved outcome before clearing the request."
            }
            guard let body = request.body, body["revision"] == task["active_attempt"]["progression"]["revision"] else {
                return "The evidence changed. Check History before choosing a new decision."
            }
        }
        if let scope = request.scopedProject {
            guard pending.projectID == projectID, scope == projectID, !project.isNull else {
                return "Select the original project to review this request."
            }
        }
        if let id = pending.formID {
            guard formsAvailable, let form = originals[id], form.intent == pending.id,
                  form.scope.identity == pending.identity, form.matches(request) else {
                return "We couldn’t verify the linked draft. Review it before removing the request."
            }
            let scope = form.scope
            guard scope.projectID == projectID else { return "Select the original project to review this request." }
            guard project["repository_identity"].text == scope.repository, project["repository_path"].text == scope.path,
                  project["base_revision"].text == scope.baseRevision else {
                return "The repository changed. Check the original project before making another request."
            }
            if scope.kind == .review,
               scope != DesktopForm.Scope.review(identity: pending.identity, project: project,
                                                task: state.row("tasks", scope.taskID)) {
                return "This result changed. Check the task history for your feedback before making another request."
            }
        }
        do { try validateCancellation(request, in: state) }
        catch { return "This preparation can no longer be cancelled here. Check the project’s current setup." }
        return nil
    }
    private var client: NativeClient?
    let journal: DesktopJournal
    private(set) var generation = UUID()
    private var freshness = UUID()
    private var refreshTask: Task<Void, Never>?
    private var mutationTask: Task<Void, Never>?
    private var refreshQueued = false
    private var awaitingServicePoll = false
    private var activation: DesktopActivation?
    private var targetAttentionID: String?
    var preparationRoute: DesktopBinding {
        var route = binding
        route.revision = ""
        return route
    }

    private var binding: DesktopBinding {
        DesktopBinding(generation: generation, freshness: freshness, revision: state["revision"].text, page: page,
                       project: projectID, task: taskID, session: sessionID, target: target)
    }

    init(journal: DesktopJournal = DesktopJournal()) { self.journal = journal }

    private func formScope(_ kind: DesktopFormKind, taskID: String) -> DesktopForm.Scope? {
        guard let identity, !readOnly, state["incarnation"].text == identity.incarnation,
              !project.isNull, let version = project["version"].number,
              project.has("repository_identity", "repository_path") else { return nil }
        let ticket = state.row("tasks", taskID)
        guard taskID.isEmpty || (kind == .ticket && ticket["project_id"].text == projectID && ticket["version"].nonnegative)
        else { return nil }
        let trip = project["trip"]
        let setupID = kind == .setup ? trip["setup_operation_id"].text : ""
        var revision = ""
        if kind == .setup {
            let matches = state["trip_setups"].items.filter {
                $0["project_id"].text == projectID && $0["setup_operation_id"].text == setupID
            }
            guard setupID.isEmpty || matches.count == 1 else { return nil }
            let setup = matches.first ?? .null
            let execution = state["workflow_execution"].items.first { $0["project_id"].text == projectID }
            let pins = [setup["state"], setup["proposal_hash"], setup["discovery_attempt_id"],
                        setup["agents_file"]["sha256"], trip["active_config_revision_id"], trip["setup_storage"],
                        trip["bundled_version"], trip["detected"]["observation_hash"], execution?["default_version"] ?? .null]
            guard let data = try? JSONEncoder().encode(pins) else { return nil }
            revision = desktopDigest(String(decoding: data, as: UTF8.self))
        }
        if kind == .ticket {
            // Queue policy advances the project version. A private task draft
            // depends on the project's settings, check suites and team instead.
            let suites = state["check_suites"].items.filter { $0["project_id"].text == projectID }
            let pins = [project["settings"], trip["active_config_revision_id"], trip["setup_operation_id"], J.array(suites)]
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            guard let data = try? encoder.encode(pins) else { return nil }
            revision = desktopDigest(String(decoding: data, as: UTF8.self))
        }
        return DesktopForm.Scope(identity: identity, kind: kind, projectID: projectID,
                                 repository: project["repository_identity"].text, path: project["repository_path"].text,
                                 baseRevision: project["base_revision"].text, projectVersion: kind == .ticket ? 0 : version,
                                 taskID: taskID, taskVersion: ticket["version"].number,
                                 setupID: setupID, setupRevision: revision)
    }

    var ticketDraftCounts: [String: Int] {
        var counts = [String: Int]()
        for form in localForms where form.scope.kind == .ticket && !form.fields.isNull &&
            form.scope.identity.instanceKey == identity?.instanceKey {
            counts[form.scope.projectID, default: 0] += 1
        }
        return counts
    }

    func forms(_ kind: DesktopFormKind) -> [DesktopForm] {
        localForms.filter {
            $0.scope.kind == kind && $0.scope.identity.instanceKey == identity?.instanceKey &&
                $0.scope.projectID == projectID && !$0.fields.isNull
        }
    }

    var reviewForms: [DesktopForm] {
        localForms.filter { $0.scope.kind == .review && $0.scope.identity.instanceKey == identity?.instanceKey }
    }

    private func editableReview(_ target: ChangeTarget, create: Bool) throws -> DesktopForm {
        guard target.isCurrent(self), let scope = target.reviewScope, reviewIssue(target) == nil,
              !busy, confirmation == nil, pending == nil else { throw DesktopError.stale }
        guard let existing = reviewForm(target) else {
            guard create else { throw DesktopError.stale }
            let form = DesktopForm(id: UUID(), scope: scope)
            localForms.insert(form, at: 0)
            return form
        }
        if existing.scope == scope { return existing }
        guard let index = localForms.firstIndex(of: existing) else { throw DesktopError.stale }
        let resumed = try journal.resumeReview(existing, in: scope)
        localForms[index] = resumed
        originals[resumed.id] = resumed
        return resumed
    }

    @discardableResult
    func updateReview(_ target: ChangeTarget, _ change: (inout ReviewDraft) -> Void) -> Bool {
        do {
            let form = try editableReview(target, create: true)
            var draft = ReviewDraft(form.fields) ?? ReviewDraft()
            change(&draft)
            if draft.feedback.isEmpty && draft.notes.isEmpty {
                try removeDraft(form)
            } else {
                saveForm(form, fields: draft.fields)
            }
            return true
        } catch {
            showError("Couldn’t update your feedback. Copy it and reopen the result before trying again.")
            return false
        }
    }

    func makeForm(_ kind: DesktopFormKind, taskID: String = "") -> DesktopForm? {
        if kind == .ticket, taskID.isEmpty, !state.canAddTask(to: projectID) {
            showError("Finish project setup before adding a task.")
            return nil
        }
        guard !busy, confirmation == nil, let scope = formScope(kind, taskID: taskID) else {
            showError(DesktopError.stale.localizedDescription)
            return nil
        }
        let form = DesktopForm(id: UUID(), scope: scope)
        localForms.insert(form, at: 0)
        return form
    }

    func formStatus(_ form: DesktopForm) -> DesktopFormStatus {
        guard let current = localForms.first(where: { $0.id == form.id && $0.scope == form.scope }) else { return .stale }
        if current.intent != nil || pending?.formID == form.id { return .uncertain }
        if failedForms.contains(form.id) { return .failed }
        if form.scope.kind == .review {
            guard let identity, let scope = DesktopForm.Scope.review(identity: identity,
                project: state.row("projects", form.scope.projectID), task: state.row("tasks", form.scope.taskID)),
                  form.scope.sameReview(as: scope) else { return .stale }
        } else if form.scope != formScope(form.scope.kind, taskID: form.scope.taskID) { return .stale }
        if dirtyForms.contains(form.id) { return .saving }
        return current.fields.isNull ? .unsaved : .saved
    }

    func canCopyTaskText(_ form: DesktopForm) -> Bool {
        guard form.scope.kind == .ticket, form.scope.taskID.isEmpty, form.intent == nil,
              form.fields["edit"] == "create", form.fields["source"].isNull,
              form.fields["ledgerReference"].isNull, form.scope.repository == project["repository_identity"].text,
              form.scope.path == project["repository_path"].text, formStatus(form) == .stale else { return false }
        return forms(.ticket).contains(form) && ["title", "description", "criteria"].contains { form.fields[$0].present }
    }

    func verifyTaskTextCopy(_ form: DesktopForm) -> Bool {
        guard !readOnly, !busy, confirmation == nil, pending == nil, formsAvailable,
              promotion.isNull, ledgerCitation == nil, flushForms(), canCopyTaskText(form) else { return false }
        do {
            try journal.verifyForm(form)
            return true
        } catch {
            return false
        }
    }

    func resumeForm(_ form: DesktopForm) -> J? {
        guard !busy, confirmation == nil, flushForms(), formStatus(form) == .saved,
              localForms.contains(form), form.scope.kind != .ticket || form.scope.taskID == taskID else {
            showError("This draft cannot be applied here. Review its saved text and the current project first.")
            return nil
        }
        do {
            try journal.verifyForm(form)
            return form.fields
        } catch {
            showError("This draft changed or could not be read. Reopen the workspace to check the saved copy.")
            return nil
        }
    }

    func moveTaskDraft(_ saved: DesktopForm, to id: String, fields: (DesktopForm) -> J) -> DesktopForm? {
        guard page == .tickets, taskID.isEmpty, target.isNull, !busy, !readOnly, confirmation == nil,
              pending == nil, identity == saved.scope.identity, flushForms(), let index = localForms.firstIndex(of: saved),
              originals[saved.id] == saved, state.canAddTask(to: id) else { return nil }
        let original = projectID
        projectID = id
        do {
            guard let scope = formScope(.ticket, taskID: "") else { throw DesktopError.stale }
            var next = DesktopForm(id: saved.id, scope: scope)
            next.fields = fields(next)
            try journal.moveTaskDraft(saved, to: next)
            localForms[index] = next
            originals[saved.id] = next
            ledgerCitation = nil
            return next
        } catch {
            projectID = original
            showError("Couldn’t move this draft. Check the original project’s local drafts.")
            return nil
        }
    }

    func saveForm(_ form: DesktopForm, fields: J) {
        guard let index = localForms.firstIndex(where: { $0.id == form.id && $0.scope == form.scope }),
              localForms[index].intent == nil, pending?.formID != form.id, form.scope.identity == identity,
              form.scope.projectID == projectID || form.scope.kind == .review, !draftDetached, confirmation == nil,
              !busy || (form.id == editingTicketID && canTypeInTicket) else {
            showError("These edits cannot replace the saved draft. Copy your changes before leaving.")
            return
        }
        guard fields != localForms[index].fields || failedForms.contains(form.id) else { return }
        let id = form.id
        localForms[index].fields = fields
        localForms[index].stamp = UUID()
        dirtyForms.insert(id)
        failedForms.remove(id)
        saveTasks[id]?.cancel()
        saveTasks[id] = Task { [weak self] in
            do { try await Task.sleep(nanoseconds: 400_000_000) } catch { return }
            self?.saveTasks[id] = nil
            self?.writeForm(id)
        }
    }

    private func writeForm(_ id: UUID) {
        guard dirtyForms.contains(id), writing[id] == nil, let next = localForms.first(where: { $0.id == id }) else { return }
        writing[id] = next
        journal.saveForm(next, previous: originals[id]) { [weak self] success in
            guard let self, self.writing[id] == next else { return }
            self.writing[id] = nil
            guard success else { self.failedForms.insert(id); return }
            self.originals[id] = next
            self.failedForms.remove(id)
            if self.localForms.contains(next) { self.dirtyForms.remove(id) }
            else if self.saveTasks[id] == nil { self.writeForm(id) }
        }
    }

    @discardableResult
    func flushForms() -> Bool {
        for id in Array(dirtyForms) {
            guard let form = localForms.first(where: { $0.id == id }) else { return false }
            do {
                try journal.flushForm(form, previous: originals[id], writing: writing[id])
                finishWrite(id, saved: form)
            } catch {
                failedForms.insert(id)
                showError("Couldn’t save the local draft. Keep this window open. Check storage and retry or copy your edits.")
                return false
            }
        }
        return true
    }

    private func finishWrite(_ id: UUID, saved: DesktopForm?) {
        saveTasks.removeValue(forKey: id)?.cancel()
        writing[id] = nil
        originals[id] = saved
        dirtyForms.remove(id)
        failedForms.remove(id)
    }

    private func removeDraft(_ form: DesktopForm) throws {
        try journal.flushForm(form, previous: originals[form.id], writing: writing[form.id], discard: true)
        finishWrite(form.id, saved: nil)
        localForms.removeAll { $0.id == form.id }
    }

    func discardForm(_ form: DesktopForm) -> Bool {
        guard !busy, confirmation == nil, pending?.formID != form.id,
              form.scope.projectID == projectID || form.scope.kind == .review,
              form.scope.identity.instanceKey == identity?.instanceKey,
              let current = localForms.first(where: { $0.id == form.id && $0.scope == form.scope }) else { return false }
        let origin = binding
        func stillEditing() -> Bool {
            var selection = binding
            // Terminal activity can advance the service revision while this
            // local-only confirmation is open. Keep the exact form and owner.
            if editingTicketID == current.id, current.intent == nil,
               current.scope == formScope(.ticket, taskID: taskID) {
                selection.revision = origin.revision
            }
            return selection == origin && !busy && confirmation == nil &&
                pending?.formID != form.id && localForms.contains(current)
        }
        let alert = NSAlert()
        alert.messageText = current.scope.kind == .review ? "Discard this feedback and its line comments?" : "Discard this local draft?"
        alert.informativeText = current.intent == nil ? "This permanently removes the local edits. Service data stays unchanged."
            : "The outcome is unknown. This permanently removes the local copy. It cannot undo work. Check the workspace before trying again."
        alert.addButton(withTitle: "Keep draft")
        alert.addButton(withTitle: "Discard draft").hasDestructiveAction = true
        guard alert.runModal() == .alertSecondButtonReturn else { return false }
        guard stillEditing() else {
            showError("This draft changed or another request is in progress. Your edits are still here. Review them and try again.")
            return false
        }
        do {
            try removeDraft(current)
            return true
        } catch {
            guard dirtyForms.contains(form.id) else {
                showError("Couldn’t remove this draft. Check storage and reopen the draft list.")
                return false
            }
            let unsaved = NSAlert()
            unsaved.messageText = "Couldn’t remove the saved copy"
            unsaved.informativeText = "Storage is unavailable or the copy changed. Discard only the open edits? A saved copy may still exist."
            unsaved.addButton(withTitle: "Keep editing")
            unsaved.addButton(withTitle: "Discard open edits").hasDestructiveAction = true
            guard unsaved.runModal() == .alertSecondButtonReturn, stillEditing() else { return false }
            finishWrite(form.id, saved: nil)
            localForms.removeAll { $0.id == form.id }
            formsAvailable = false
            refresh()
            return true
        }
    }

    func verifyWorkspaceSwitch(_ key: String, expected: SavedMutation?) -> Bool {
        guard !busy, confirmation == nil, !hasOpenWork, storageAvailable,
              deferredResolution == nil, pending == expected, client == nil else { return false }
        do {
            try journal.verifySavedRequest(key, expected: expected)
            return true
        } catch {
            showError((error as? DesktopError ?? .storage).localizedDescription)
            return false
        }
    }

    func trackEdits(_ id: UUID, name: String, dirty: Bool) {
        if dirty {
            editedForms[id] = name
        } else if editedForms[id] != nil && draftIdentity == nil {
            // A closed or hidden window can disappear while its draft is suspended.
            editedForms[id] = nil
        }
    }

    func canDiscardEdits() -> Bool {
        guard terminalOwner.isEmpty else {
            showError(keyboardWarning)
            return false
        }
        guard flushForms() else { return false }
        guard let form = editedForm else { return true }
        guard !readOnly, !busy, confirmation == nil else { return false }
        let origin = binding
        let edits = editedForms
        let alert = NSAlert()
        alert.messageText = edits.count == 1 ? "Discard changes to this \(form.name)?" : "Discard all open edits?"
        alert.informativeText = "These changes haven’t been saved. Keep editing to save them before leaving."
        alert.addButton(withTitle: "Keep editing")
        alert.addButton(withTitle: "Discard changes").hasDestructiveAction = true
        return alert.runModal() == .alertSecondButtonReturn && origin == binding && editedForms == edits
            && !readOnly && !busy && confirmation == nil
    }

    func connect(_ client: NativeClient, revision: String, force: Bool = false) {
        guard !draftDetached || !hasOpenWork else { return }
        if draftDetached || identity != client.identity {
            if hasOpenWork { suspend(changed: true); return }
            disconnect()
        }
        self.client = client
        awaitingServicePoll = false
        if force || problem != nil || state.isNull || state["revision"].text != revision {
            refresh(feedback: force || problem != nil || state.isNull)
        }
    }

    func disconnect() { suspend() }

    func suspend(changed: Bool = false) {
        flushForms()
        guard hasOpenWork else {
            invalidateConnection()
            clearState(nil)
            return
        }
        // Keep the draft's view and original identity mounted without a live client.
        draftIdentity = identity
        draftDetached = draftDetached || changed
        invalidateConnection()
        if editedForm == nil && (ticketHasEdits || !promotion.isNull) { page = .tickets }
        if draftDetached { clearTarget() }
        problem = draftDetached ? .changed : .unavailable
    }

    private func invalidateConnection() {
        clearLessonNavigation()
        ledgerCitation = nil
        preparation?.cancel()
        preparation = nil
        queuedFolderChecks.removeAll()
        preparingCreation = nil
        creatingTicket = false
        generation = UUID()
        refreshTask?.cancel()
        mutationTask?.cancel()
        refreshTask = nil
        mutationTask = nil
        client = nil
        refreshQueued = false
        awaitingServicePoll = false
        refreshing = false
        showingRefresh = false
        busy = false
        activation = nil
        checkedRequest = nil
        checkedRevision = ""
        formsAvailable = false
        confirmedForm = nil
        confirmation = nil
        pending = nil
        storageAvailable = false
        message = ""
    }

    // The background status/attention/workspace read timed out. A completion
    // from a concurrent request must not make the old service writable again.
    func pollInterrupted() {
        guard client != nil, !state.isNull else { return }
        awaitingServicePoll = true
        readFailed()
    }

    func readFailed(_ error: DesktopError = .unavailable) {
        showingRefresh = false
        checkedRequest = nil
        if case .changed = error {
            suspend(changed: true)
            problem = error
            return
        }
        if !hasOpenWork {
            guard case .unavailable = error, client != nil, !state.isNull else {
                clearState(error)
                return
            }
        }
        // Keep a submitted check bound to its exact receipt. Its journal entry
        // already prevents a second delivery. Invalidate every unsent review.
        if !busy || pending == nil || preparation?.requestID == nil { freshness = UUID() }
        refreshTask?.cancel()
        activation = nil
        if let confirmation, preparation?.requestID == confirmation.id { preparation?.requestID = nil }
        confirmation = nil
        problem = draftDetached ? .changed : error
        preparation?.pauseForRefresh()
        for run in queuedFolderChecks.values { run.pauseForRefresh() }
    }

    private func clearState(_ error: DesktopError?) {
        recipeSetupReturn = [:]
        folderReview = nil
        pendingTeamRole = nil
        ledgerCitation = nil
        requestedDraftList = nil
        taskSettingsDestination = nil
        draftIdentity = nil
        draftDetached = false
        confirmedForm = nil
        confirmation = nil
        clearTarget()
        promotion = .null
        editingTicketID = nil
        editedForms.removeAll()
        returnRoutes.removeAll()
        ticketFilters = TicketFilters()
        addProjectRequest = nil
        providerTab = .overview
        providerInspections.reset()
        if dirtyForms.isEmpty {
            localForms.removeAll()
            originals.removeAll()
            formsKey = nil
            formsAvailable = false
        }
        page = .overview
        workspaceProjectID = ""
        creatingTicket = false
        state = .null
        savedProgress = []
        progressUnavailable = false
        watchQuestion = nil
        projectID = ""
        taskID = ""
        sessionID = ""
        problem = error
    }

    private func clearTarget() {
        targetAttentionID = nil
        if !target.isNull { target = .null }
    }

    private func loadRequest(_ key: String) async throws -> SavedMutation? {
        let origin = generation
        let retry = deferredResolution
        let record = try await journal.load(key)
        guard origin == generation, !Task.isCancelled, !busy, let retry, deferredResolution == retry,
              retry.saved.identity.instanceKey == key else { return record }
        // A full disk can prevent even the first resolution write. Retry
        // only local cleanup, with the exact original journal comparison.
        if record == retry.saved {
            try await journal.remove(retry.saved, resolution: retry.outcome)
        }
        guard origin == generation, !Task.isCancelled, deferredResolution == retry else { throw CancellationError() }
        deferredResolution = nil
        formsAvailable = false
        if record != nil && record != retry.saved { return record }
        finishRelease(retry.saved, resolution: retry.outcome, creation: retry.creation, deferred: true)
        return nil
    }

    func loadOfflineRequest(for key: String) {
        guard client == nil else { return }
        let origin = generation
        Task {
            do {
                let record = try await loadRequest(key)
                guard origin == generation, client == nil else { return }
                pending = record
                storageAvailable = true
            } catch {
                guard origin == generation, client == nil else { return }
                storageAvailable = false
                showError(DesktopError.storage.localizedDescription)
            }
        }
    }

    private func loadLocalForms(_ key: String, generation: UUID) async {
        guard formsKey != key || !formsAvailable else { return }
        do {
            let records = try await journal.loadForms(key)
            guard self.generation == generation, !busy, !Task.isCancelled else { return }
            let loaded = Dictionary(uniqueKeysWithValues: records.map { ($0.id, $0) })
            let editing = localForms.filter { form in
                if dirtyForms.contains(form.id) || form.fields.isNull { return true }
                // Never adopt another window's write as the base of an open editor.
                return hasDraft && form.scope.projectID == projectID && loaded[form.id]?.stamp != form.stamp
            }
            let retained = Set(editing.map(\.id))
            localForms = editing + records.filter { !retained.contains($0.id) }
            originals = originals.filter { retained.contains($0.key) }
            for record in records where !retained.contains(record.id) { originals[record.id] = record }
            formsKey = key
            formsAvailable = true
        } catch {
            guard self.generation == generation else { return }
            formsAvailable = false
            showError("Couldn’t read local drafts. Check storage and refresh before creating a task.")
        }
    }

    func refresh() { refresh(feedback: true) }

    private func refresh(feedback: Bool) {
        guard let client, !awaitingServicePoll else { return }
        if feedback && !showingRefresh { showingRefresh = true }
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
                    if self.refreshQueued { self.refresh(feedback: false) }
                    else {
                        if self.showingRefresh { self.showingRefresh = false }
                        self.continuePreparation()
                    }
                }
            }
            do {
                let snapshot = try await client.read("/api/state")
                guard self.generation == generation else { return }
                if !self.storageAvailable || self.pending != nil {
                    do {
                        let record = try await self.loadRequest(client.identity.instanceKey)
                        guard self.generation == generation, !self.busy else { return }
                        if self.pending != record { self.checkedRequest = nil }
                        if self.pending?.formID != record?.formID { self.formsAvailable = false }
                        self.pending = record
                        self.storageAvailable = true
                    } catch {
                        guard self.generation == generation else { return }
                        self.storageAvailable = false
                        self.showError(DesktopError.storage.localizedDescription)
                    }
                }
                if self.storageAvailable {
                    await self.loadLocalForms(client.identity.instanceKey, generation: generation)
                }
                guard self.generation == generation, !Task.isCancelled, !self.busy else { return }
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
                        self.showError("This alert changed or couldn’t be verified. Open Needs you to review current items.")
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
        if hasDraft && !projectID.isEmpty && snapshot.row("projects", projectID).isNull {
            throw DesktopError.changed
        }
        let first = state.isNull
        let changed = snapshot["revision"] != state["revision"]
        let session = state.row("active_sessions", sessionID)
        let staleTarget = !target.isNull && (!snapshot.offers(target, attentionID: targetAttentionID) || !snapshot.resolves(target))
        // Preserve the open sheet and its scroll position only when a newer
        // snapshot leaves the exact access decision unchanged.
        var retainedReview: DesktopConfirmation?
        if changed, !staleTarget, var review = confirmation, matchesWriter(review, in: snapshot) {
            review.rebindWriter(to: snapshot["revision"].text)
            retainedReview = review
        } else if changed, !staleTarget, var review = confirmation, canRefreshAccessReview(review, in: snapshot) {
            review.binding.revision = snapshot["revision"].text
            retainedReview = review
        }
        if reconnecting { freshness = UUID() }
        draftIdentity = nil
        problem = nil
        state = snapshot
        if first || reconnecting || changed {
            let updates = RunProgress.live(in: snapshot)
            if first || reconnecting || RunProgress.merge(updates, into: savedProgress) != savedProgress {
                saveProgress(updates)
            }
        }
        if first {
            if page != .diagnostics { page = .board }
            if selectInitial && activation == nil && message.isEmpty {
                if let key = identity?.instanceKey, let saved = UserDefaults.standard.string(forKey: "workspaceProject." + key),
                   let match = state["projects"].items.first(where: { projectFingerprint($0) == saved }) {
                    workspaceProjectID = match.id
                    projectID = match.id
                }
            }
        }
        if !workspaceProjectID.isEmpty && state.row("projects", workspaceProjectID).isNull {
            workspaceProjectID = ""
        }
        if !projectID.isEmpty && project.isNull { projectID = "" }
        if !taskID.isEmpty && task.isNull && (target.isNull || staleTarget) {
            taskID = ""
            if !hasDraft && terminalOwner.isEmpty && (page == .tickets || page == .inbox) {
                page = .board
                workspaceProjectID = projectID
            }
        }
        if changed { returnRoutes.removeAll { !isCurrentRoute($0) } }
        // Keep an explicit Watch pinned. Clearing its session would select
        // every running agent under the current task.
        if !sessionID.isEmpty {
            let current = state.row("active_sessions", sessionID)
            let pinned = page == .sessions && (requestedWatch != nil || sessionTab == 0 || watchInvalidated)
            if pinned {
                if current.isNull || current["status"] != "running" || current["process_identity"] != session["process_identity"] ||
                    !current.matches(session, "role_generation_id", "transcript_epoch") {
                    watchInvalidated = true
                }
            } else if session.isNull ? changed : !current.matches(session, "role_generation_id", "transcript_epoch") {
                sessionID = ""
            }
        }
        if staleTarget {
            // Keep the receipt in view only for the same request in the same live session.
            let request = snapshot.row("permission_requests", target["request_id"].text)
            let owner = snapshot.setupAgent(for: request)
            let answered = page == .sessions && target["kind"] == "permission_request" &&
                !sessionID.isEmpty && sessionID == target["session_id"].text &&
                projectID == (owner?.project.id ?? target["project_id"].text) &&
                taskID == (owner?.ownerTaskID ?? target["task_id"].text) &&
                request.matches(target, "project_id", "task_id", "session_id", "attempt_id") &&
                request["actionable"] == false
            // Completing the exact review removes its attention item. Keep the
            // ticket open for the verified receipt, never for a different run.
            let accepted = page == .decisions && target["kind"] == "attempt" &&
                target["project_id"].text == projectID && target["task_id"].text == taskID &&
                target["attempt_id"] == task["active_attempt"]["id"] && target["candidate_hash"].present &&
                target["candidate_hash"] == task["active_attempt"]["candidate_hash"] && DecisionContext(self).acceptedResult
            clearTarget()
            if !answered && !accepted {
                if !hasDraft && terminalOwner.isEmpty {
                    page = .board
                    taskID = ""
                    sessionID = ""
                }
                showError("The item you opened changed. Review the current list before continuing.")
            }
        }
        if let retainedReview, retainedReview.id == confirmation?.id, retainedReview.binding == binding {
            confirmation = retainedReview
        } else if let confirmation, case .discardDraft = confirmation.action {
            self.confirmation = nil
        } else if let confirmation, confirmation.binding != binding {
            self.confirmation = nil
            if let run = preparation, run.requestID == confirmation.id {
                if confirmation.writerControl != nil {
                    run.block("The test, agent or permission changed. Review the current test in Project setup.")
                    return
                }
                // An obsolete sheet was never accepted or submitted. Recompute
                // the next step against the new snapshot, including its consent.
                run.requestID = nil
            } else {
                showError(DesktopError.stale.localizedDescription)
            }
        }
    }

    func read(_ path: String, body: J? = nil) async throws -> J {
        guard let client, !state.isNull, !readOnly else { throw DesktopError.unavailable }
        let origin = binding
        let instance = generation
        // A CLI inspection reads this installation, independent of incoming
        // session output. Keep all selection and instance guards in force.
        let inspectingCLI = (path == "/api/operation" && body?["kind"] == "provider_validation_preview") ||
            (path == "/api/providers/agy/installation" && body == nil)
        let scoped = ["/api/ledger/lessons", "/api/ledger/read", "/api/knowledge/read", "/api/knowledge/preview"].contains(path)
        let selection = lessonGeneration
        func stillCurrent() -> Bool {
            var current = binding
            if inspectingCLI { current.revision = origin.revision }
            return current == origin && generation == instance && !readOnly &&
                (!scoped || selection == lessonGeneration) && !Task.isCancelled
        }
        if scoped, project.isNull || body?["project_id"].text != projectID { throw DesktopError.stale }
        do {
            let value = try await client.read(path, body: body)
            guard stillCurrent() else { throw CancellationError() }
            if path == "/api/ledger/lessons" {
                let controls = value["controls"]
                for key in ["revision", "sequence"] {
                    guard let current = controls[key].number, current >= (latestLessonControls[key].number ?? 0)
                    else { throw DesktopError.stale }
                }
                latestLessonControls = controls
            }
            return value
        } catch {
            guard stillCurrent() else { throw CancellationError() }
            if case DesktopError.changed = error { readFailed(.changed) }
            throw error
        }
    }

    private func clearLessonNavigation() {
        latestLessonControls = .null
        lessonGeneration = UUID()
        lessonDestination = nil
        lessonDraft = nil
    }

    func openLessons(projectID: String, taskID: String? = nil, source: J? = nil, receiptRevision: String? = nil) {
        guard self.projectID == projectID, !project.isNull,
              taskID.map({ state.row("tasks", $0)["project_id"].text == projectID }) ?? true,
              source?.lessonIdentity.validLessonIdentity ?? true,
              receiptRevision.map({ source != nil && J.string($0).isDigest }) ?? true
        else { showError(DesktopError.stale.localizedDescription); return }
        if page == .ledger, !canDiscardEdits() { return }
        guard select(.ledger, project: projectID, task: self.taskID, session: "") else { return }
        lessonDestination = LessonDestination(projectID: projectID, taskID: taskID,
                                              source: source?.lessonIdentity, receiptRevision: receiptRevision)
    }

    func takeLessonDestination(projectID: String) -> LessonDestination? {
        guard page == .ledger, self.projectID == projectID, lessonDestination?.projectID == projectID else { return nil }
        defer { lessonDestination = nil }
        return lessonDestination
    }

    func openLessonTask(projectID: String, taskID: String, tab: TaskTab = .overview) {
        guard self.projectID == projectID, !project.isNull, state.row("tasks", taskID)["project_id"].text == projectID
        else { showError(DesktopError.stale.localizedDescription); return }
        if page == .inbox, self.taskID == taskID, ticketFilters.taskTab != tab, !canDiscardEdits() { return }
        guard select(.inbox, project: projectID, task: taskID, session: "") else { return }
        ticketFilters.taskTab = tab
    }

    func openLessonDraft(projectID: String, sources: [J], guide: Bool) {
        let identities = sources.map(\.lessonIdentity)
        guard self.projectID == projectID, !project.isNull, page == .ledger || page == .inbox,
              J.array(identities).validLessonSelection, !guide || identities.count >= 2
        else { showError(DesktopError.stale.localizedDescription); return }
        guard select(.automation, project: projectID, task: taskID, session: "") else { return }
        lessonDraft = LessonDraftRequest(projectID: projectID, sources: identities, guide: guide)
    }

    func cancelLessonDraft(_ request: LessonDraftRequest) {
        if lessonDraft == request { lessonDraft = nil }
    }

    func consumeLessonDraft(_ request: LessonDraftRequest) async throws -> [J] {
        guard page == .automation, projectID == request.projectID, lessonDraft == request else { throw DesktopError.stale }
        let response = try await read("/api/ledger/lessons", body: [
            "project_id": .string(request.projectID), "view": "compare", "entries": .array(request.sources)
        ])
        guard lessonDraft == request else { throw CancellationError() }
        let sources = response["items"].items
        if request.guide {
            let support = Set(sources.filter { $0["exposure"] == "none" }.map { $0["task_id"].text })
            guard support.count >= 2 else { throw DesktopError.stale }
        }
        lessonDraft = nil
        return sources
    }

    func submitMemory(projectID: String, revision: J, change: J, confirm: String, detail: String,
                      onSuccess: ((J) -> Void)? = nil) {
        guard revision.nonnegative, revision == latestLessonControls["revision"], self.projectID == projectID else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        let body: J = ["project_id": .string(projectID), "operation_id": .string(UUID().uuidString),
                       "revision": revision, "change": change]
        let heading = "\(project["display_name"].text) · \(project["repository_path"].text)"
        submit("/api/ledger/memory", body: body, confirm: confirm, detail: "\(heading)\n\n\(detail)", onSuccess: onSuccess)
    }

    func acceptedPatch(_ target: ChangeTarget) async throws -> J {
        try await readSavedChange(target, path: "/api/accepted-patch", body: target.request)
    }

    func acceptedFiles(_ target: ChangeTarget, index: Int64) async throws -> J {
        var request = target.request
        request["project_id"] = .string(target.key[2])
        request["index"] = .int(index)
        return try await readSavedChange(target, path: "/api/accepted-files", body: request)
    }

    // These service-wide requests can be reconciled by reading the current status.
    // They never launch agents or persist imported files in the project request journal.
    func compatibility(_ request: DesktopRequest) async throws -> J {
        guard request.isCompatibilityChange || (request.path == "/api/compatibility" && request.isRead),
              let client, !state.isNull, !readOnly else { throw DesktopError.unavailable }
        let origin = generation
        do {
            let value = try await client.send(request)
            guard generation == origin else { throw CancellationError() }
            return value
        } catch {
            guard generation == origin, !Task.isCancelled else { throw CancellationError() }
            if case DesktopError.changed = error { readFailed(.changed) }
            throw error
        }
    }

    func readChanges(_ target: ChangeTarget, index: Int64? = nil, previous: String? = nil) async throws -> J {
        var request = target.request
        if let index { request["index"] = .int(index) }
        if let previous { request["review_snapshot_id"] = .string(previous) }
        return try await readSavedChange(target, path: "/api/snapshot-diff", body: request)
    }

    // Progression inspection is tied to the selected revision and can only read the full comparison.
    private func readSavedChange(_ target: ChangeTarget, path: String, body: J) async throws -> J {
        if target.progressionOnly {
            guard path == "/api/snapshot-diff", body.fields["review_snapshot_id"] == nil else { throw DesktopError.invalid }
        }
        guard let client, target.isCurrent(self) else { throw DesktopError.stale }
        let origin = generation
        do {
            let result = try await client.read(path, body: body)
            guard generation == origin, target.isCurrent(self) else { throw DesktopError.stale }
            return result
        } catch DesktopError.changed {
            if generation == origin, !Task.isCancelled { readFailed(.changed) }
            throw DesktopError.changed
        }
    }

    func activate(_ activation: DesktopActivation) {
        guard activation.identity == client?.identity, !busy, confirmation == nil else {
            showError("Couldn’t open this alert. Choose Needs you to review current items.")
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
            rememberReturn(to: page)
            self.page = page
            return
        }
        rememberReturn(to: page)
        if page == .providers { providerTab = .overview }
        clearTarget()
        if page == .board && projectID != workspaceProjectID {
            projectID = workspaceProjectID
        }
        self.page = page
    }

    private func rememberReturn(to destination: DesktopPage, changingTask: Bool = false) {
        guard destination != page || changingTask else { return }
        defer {
            addProjectRequest = nil
            creatingTicket = false
        }
        // A private draft is restored through Local drafts. No route can safely
        // recreate its editor from just a project ID and a missing task.
        guard page != .tickets || !taskID.isEmpty, page != .projects || addProjectRequest == nil else { return }
        if returnRoutes.count >= 64 { returnRoutes.removeFirst() }
        let route = DesktopReturn(filters: ticketFilters, identity: identity, binding: binding, workspaceProject: workspaceProjectID,
                                  repository: project["repository_identity"].text, attentionID: targetAttentionID,
                                  session: state.row("active_sessions", sessionID), providerTab: providerTab,
                                  history: history, diagnostics: diagnosticSection, sessionTab: sessionTab,
                                  projectPanel: currentProjectPanel)
        returnRoutes.append(route)
    }

    private func isCurrentRoute(_ route: DesktopReturn) -> Bool {
        let prior = route.binding
        let oldProject = state.row("projects", prior.project)
        let oldTask = state.row("tasks", prior.task)
        let session = state.row("active_sessions", prior.session)
        guard route.identity == identity,
              prior.project.isEmpty || (!oldProject.isNull && oldProject["repository_identity"].text == route.repository),
              route.workspaceProject.isEmpty || !state.row("projects", route.workspaceProject).isNull,
              prior.task.isEmpty || (!oldTask.isNull && oldTask["project_id"].text == prior.project)
                || (!prior.target.isNull && state.resolves(prior.target)),
              prior.session.isEmpty || (!session.isNull && session.matches(route.session, "role_generation_id", "transcript_epoch"))
                || (route.session.isNull && prior.revision == binding.revision),
              prior.target.isNull || (state.offers(prior.target, attentionID: route.attentionID) && state.resolves(prior.target))
        else { return false }
        return true
    }

    func goBack() {
        guard let route = returnRoutes.last(where: { isCurrentRoute($0) }) else {
            if page != .board, canLeave(.board), canDiscardEdits() {
                returnRoutes.removeAll()
                workspaceProjectID = projectID
                taskID = ""
                sessionID = ""
                clearTarget()
                page = .board
            }
            return
        }
        let prior = route.binding
        guard canLeave(prior.page), canDiscardEdits() else { return }
        returnRoutes.removeAll { !isCurrentRoute($0) }
        guard returnRoutes.last?.binding == prior else { return }
        returnRoutes.removeLast()
        addProjectRequest = nil
        creatingTicket = false
        clearTicketWarning()
        workspaceProjectID = route.workspaceProject
        projectID = prior.project
        taskID = prior.task
        sessionID = prior.session
        target = prior.target
        targetAttentionID = route.attentionID
        page = prior.page
        ticketFilters = route.filters
        providerTab = route.providerTab
        history = route.history
        diagnosticSection = route.diagnostics
        sessionTab = route.sessionTab
        if page == .projects { projectSetupPanel = route.projectPanel }
    }

    func openProviders(_ tab: DesktopProviderTab) {
        if page == .providers {
            guard tab != providerTab, canLeave(.providers), canDiscardEdits() else { return }
        } else {
            navigate(.providers)
            guard page == .providers else { return }
        }
        providerTab = tab
    }

    func addProject() {
        guard !state.isNull, addProjectRequest == nil, canLeave(.projects) else { return }
        returnAfterAdding = page != .projects
        if page == .projects {
            guard canDiscardEdits() else { return }
        } else {
            navigate(.projects)
            guard page == .projects else { return }
        }
        addProjectRequest = UUID()
    }

    func finishAddingProject(_ request: UUID, created: Bool) {
        guard page == .projects, request == addProjectRequest else { return }
        addProjectRequest = nil
        if !created && returnAfterAdding { goBack() }
    }

    private func projectFingerprint(_ project: J) -> String {
        desktopDigest([project.id, project["repository_identity"].text, project["repository_path"].text].joined(separator: "\u{0}"))
    }

    private func rememberProject(_ id: String) {
        guard let identity, !readOnly else { return }
        let key = "workspaceProject." + identity.instanceKey
        if id.isEmpty { UserDefaults.standard.removeObject(forKey: key) }
        else if !state.row("projects", id).isNull {
            UserDefaults.standard.set(projectFingerprint(state.row("projects", id)), forKey: key)
        }
    }

    func filterWorkspace(_ project: String, needsAttention: Bool = false) {
        guard project.isEmpty || !state.row("projects", project).isNull,
              select(.board, project: project, task: "", session: "") else { return }
        if workspaceProjectID != project { ticketFilters = TicketFilters() }
        ticketFilters.needsAttention = project.isEmpty && needsAttention
        workspaceProjectID = project
        rememberProject(project)
    }

    var newTicketBlock: String? {
        if !terminalOwner.isEmpty { return keyboardWarning }
        if state.isNull || readOnly { return "Connect to the service first." }
        if state["projects"].items.isEmpty { return "Add a project first." }
        if !formsAvailable { return "Check local draft storage and refresh." }
        if ticketHasEdits || composingTask { return "Finish the open task first." }
        if addProjectRequest != nil { return "Finish adding the project first." }
        if !promotion.isNull && promotion["project_id"].text != visibleProjectID {
            return "Return to the original project to finish or discard the chat import."
        }
        if pending?.formID != nil { return "Check the saved request first." }
        if busy || confirmation != nil { return "Finish the current action first." }
        if !canCreateHere { return "Finish project setup first." }
        return nil
    }

    var canCreateHere: Bool {
        if visibleProjectID.isEmpty { return !state.taskProjects.isEmpty }
        return state.canAddTask(to: visibleProjectID)
    }

    var backLabel: String {
        guard let route = returnRoutes.last(where: { isCurrentRoute($0) }) else { return "Back to board" }
        let prior = route.binding
        if prior.page == .board && route.workspaceProject.isEmpty {
            return route.filters.needsAttention ? "Back to Needs you" : "Back to All projects"
        }
        return "Back to " + prior.page.label
    }

    // Carry only editable text into a new task. The editor resolves the
    // current project defaults and never inherits the old task's access.
    @discardableResult
    func newFollowUpDraft(projectID: String, taskID: String, request: String, criteria: [String],
                          regressionChecks: [String]? = nil) -> Bool {
        if let reason = newTicketBlock { showError(reason); return false }
        guard let identity, self.projectID == projectID, self.taskID == taskID, !taskID.isEmpty,
              task["project_id"].text == projectID, state.canAddTask(to: projectID),
              !request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            showError("Reopen the original task and check this project’s setup.")
            return false
        }
        guard !hasDraft, pending == nil, !forms(.ticket).contains(where: {
            $0.scope.taskID.isEmpty && formStatus($0) == .uncertain
        }) else {
            showError("Finish your current edits or check the last saved request before creating another draft.")
            return false
        }
        guard select(.tickets, project: projectID, task: "", session: "") else { return false }
        followUpDraft = FollowUpDraft(identity: identity, projectID: projectID, request: request, criteria: criteria,
                                      regressionChecks: regressionChecks)
        creatingTicket = true
        return true
    }

    func newTicket() {
        if let reason = newTicketBlock {
            showError(reason)
            return
        }
        if !promotion.isNull {
            select(.tickets, project: visibleProjectID, task: "", session: "")
            return
        }
        if select(.tickets, project: visibleProjectID, task: "", session: "") { creatingTicket = true }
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
        let owner = target["kind"] == "permission_request" ?
            state.setupAgent(for: state.row("permission_requests", target["request_id"].text)) : nil
        select(page, project: owner?.project.id ?? target["project_id"].text, task: owner?.ownerTaskID ?? target["task_id"].text,
               session: target["session_id"].text, target: target)
    }

    func openAttention(_ target: J, id: String) {
        guard let page = target.destination, state.offers(target, attentionID: id), state.resolves(target) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        // Starting from a notification should show the complete task before
        // a decision. The action inside the task still opens the exact review.
        if self.page != .inbox || taskID != target["task_id"].text, page == .decisions,
           let action = state["attention"].items.first(where: { $0.id == id })?["action"]["kind"].text,
           ["review_plan", "review_result"].contains(action) {
            openOverview(.inbox, revision: state["revision"].text,
                         project: target["project_id"].text, task: target["task_id"].text)
            return
        }
        let owner = target["kind"] == "permission_request" ?
            state.setupAgent(for: state.row("permission_requests", target["request_id"].text)) : nil
        select(page, project: owner?.project.id ?? target["project_id"].text, task: owner?.ownerTaskID ?? target["task_id"].text,
               session: target["session_id"].text, target: target, attentionID: id)
    }

    // A card selects the row on the board before leaving, so Back restores that card.
    func openBoardTicket(_ ticket: WorkspaceTicket, revision: String) {
        guard page == .board, state["revision"].text == revision,
              workspaceTickets.contains(where: { $0.id == ticket.id && $0.task == ticket.task }),
              select(.board, project: ticket.project.id, task: ticket.id, session: "") else {
            showError("This task changed. Refresh the board and choose it again.")
            return
        }
        openOverview(.inbox, revision: revision, project: ticket.project.id, task: ticket.id)
    }

    func openOverview(_ page: DesktopPage, revision: String, project: String, task: String = "", session: String = "") {
        let active = state.row("active_sessions", session)
        let matchesTask = !task.isEmpty && active["task_id"].text == task
        let agent = SessionScope(self).agent(active)
        let matchesSetup = agent.isSetup && agent.live && (project.isEmpty || agent.project.id == project) &&
            (task.isEmpty || agent.ownerTaskID == task)
        let matchesSession = active.isNull || (active["status"] == "running" &&
            (agent.isSetup ? matchesSetup : matchesTask || (project.isEmpty && task.isEmpty)))
        guard !state.isNull, state["revision"].text == revision,
              project.isEmpty || !state.row("projects", project).isNull,
              task.isEmpty || (!project.isEmpty && state.row("tasks", task)["project_id"].text == project),
              session.isEmpty || (page == .sessions && matchesSession) else {
            showError("This selection changed. Refresh and choose it again.")
            return
        }
        if page == .inbox, self.page == .inbox, self.taskID == task,
           ticketFilters.taskTab == .context, !canDiscardEdits() { return }
        guard select(page, project: project, task: task, session: session) else { return }
        if page == .board {
            if workspaceProjectID != project { ticketFilters = TicketFilters() }
            workspaceProjectID = project
        }
        if page == .inbox { ticketFilters.taskTab = .overview }
        if [.board, .projects].contains(page) && !project.isEmpty { rememberProject(project) }
        if !session.isEmpty && active.isNull {
            showError("This session is read-only here. You can view its recorded output.")
        }
    }

    private var ticketWarning: String {
        "Save or discard this task draft before opening another item."
    }

    private func clearTicketWarning() {
        if message == ticketWarning { message = "" }
    }

    // Leaving requires a durable copy, even if a project change has made
    // the saved draft ineligible for submission.
    func canCloseTicket(_ form: DesktopForm) -> Bool {
        guard form.id == editingTicketID, form.scope.kind == .ticket,
              form.scope.identity == identity, localForms.contains(form) else {
            showError("This draft changed. Copy your edits before leaving.")
            return false
        }
        if form.fields.isNull && form.intent == nil { return true }
        do {
            try journal.verifyForm(form)
            return true
        } catch {
            showError("Couldn’t verify the saved draft. Copy your edits before leaving.")
            return false
        }
    }

    private func canLeave(_ destination: DesktopPage) -> Bool {
        guard terminalOwner.isEmpty else {
            showError(keyboardWarning)
            return false
        }
        guard !busy, !readOnly, confirmation == nil, destination == .overview || destination == .diagnostics || !state.isNull,
              flushForms() else { return false }
        if let editingTicketID, page == .tickets, destination != page {
            guard let form = localForms.first(where: { $0.id == editingTicketID }) else {
                showError("This draft is unavailable. Copy your changes before leaving.")
                return false
            }
            return canCloseTicket(form)
        }
        return true
    }

    @discardableResult
    private func select(_ page: DesktopPage, project: String, task: String, session: String,
                        target: J = .null, attentionID: String? = nil) -> Bool {
        guard canLeave(page) else { return false }
        guard !ticketHasEdits || page != self.page else {
            showError(ticketWarning)
            return false
        }
        if page != self.page || projectID != project || self.target != target || taskID != task || sessionID != session {
            guard canDiscardEdits() else { return false }
        }
        let changingTask = (page == .inbox || page == .history) && self.page == page && taskID != task
        rememberReturn(to: page, changingTask: changingTask)
        if page == .providers { providerTab = .overview }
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
            showError("Finish the current task draft or discard the pending import before promoting another conversation.")
            return
        }
        guard draft.validPromotion, draft["project_id"].text == projectID, !project.isNull else {
            showError("The selected messages do not match this project or conversation. Review the selection again.")
            return
        }
        guard state.canAddTask(to: projectID) else {
            showError("Finish project setup before creating a task from a conversation.")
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
                technicalDetail: String = "", feedbackFor target: ChangeTarget? = nil,
                validate: ((J) -> Bool)? = nil, onSuccess: ((J) -> Void)? = nil) {
        var form: DesktopForm?
        if let target {
            guard flushForms(), let current = try? editableReview(target, create: false),
                  current.scope.projectID == projectID, current.scope.taskID == taskID,
                  current == originals[current.id], formStatus(current) == .saved,
                  current.matches(DesktopRequest(path: path, body: body)) else {
                showError("Check your saved feedback and reopen the result before sending.")
                return
            }
            form = current
        }
        stage(path, body: body, confirm: confirm, detail: detail, technicalDetail: technicalDetail,
              form: form, validate: validate, onSuccess: onSuccess)
    }

    func submitForm(_ form: DesktopForm, path: String, body: J, confirm: String, detail: String,
                    saveForAccessReview: Bool = false,
                    validate: ((J) -> Bool)? = nil, onSuccess: ((J) -> Void)? = nil) {
        if form.scope.kind == .ticket && form.scope.taskID.isEmpty,
           forms(.ticket).contains(where: { $0.scope.taskID.isEmpty && $0.intent != nil }) {
            showError("A previous task may already exist. Check the board, then resolve the saved request or discard its local draft.")
            return
        }
        if body["command"]["kind"] == "set_project_workflow_default" {
            let rows = state["workflow_execution"].items.filter { $0["project_id"].text == projectID }
            guard rows.count == 1, rows[0]["default_version"] == body["command"]["expected_version"] else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
        }
        guard flushForms(), formsAvailable, formStatus(form) == .saved,
              let current = originals[form.id], current.scope == form.scope,
              (current.scope.kind == .ticket ? (page == .tickets && taskID == current.scope.taskID) : page == .projects),
              current.matches(DesktopRequest(path: path, body: body)) else {
            showError("Check the saved draft, its project and any previous request before submitting.")
            return
        }
        // Save the draft on the user's click. Only the service's saved task
        // can supply the scope for the subsequent, separate access decision.
        if saveForAccessReview {
            guard current.scope.kind == .ticket, current.scope.taskID.isEmpty,
                  let draft = DesktopRequest(path: path, body: body).ticketCommand,
                  draft["kind"] == "create_task",
                  path == "/api/command" ? draft["ready"] == false : draft["ready"].isNull else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
        }
        stage(path, body: body, confirm: confirm, detail: detail, form: current, validate: validate,
              approvedStep: saveForAccessReview, onSuccess: onSuccess)
    }

    func submitHistoryPane(_ body: J, generation: String, confirm: String, detail: String, onSuccess: @escaping (J) -> Void) {
        guard body["kind"] == "history_pane_open", body["session_id"].text == sessionID else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        stage("/api/operation", body: body, confirm: confirm, detail: detail, paneGeneration: generation, onSuccess: onSuccess)
    }

    func submitPreparation(_ step: PreparationCommand, for run: TaskPreparation) {
        guard preparation === run, run.current(self), pending == nil, !busy, confirmation == nil,
              !readOnly, storageAvailable, run.permits(step) else {
            run.block("This check no longer matches your task. Review the task before continuing.")
            return
        }
        let review = step.grant.flatMap { run.approved($0) ? nil : $0 }
        let owner = state.row("projects", run.projectID)
        let project = owner["display_name"].text + "\n" + owner["repository_path"].text
        let detail = (review?.reviewDetail ?? step.title) + "\n" + project
        // A later step may reuse consent, but its saved request still needs the full review.
        let recoveryDetail = step.grant.map { $0.recoveryDetail + "\n" + project }
        var body = step.body
        let id = J.string(UUID().uuidString)
        if body["kind"] == "workflow" { body["command"]["operation_id"] = id }
        else { body["operation_id"] = id }
        stage(step.path, body: body, confirm: review?.title ?? step.title, detail: detail, presentation: review?.presentation,
              recoveryDetail: recoveryDetail, validate: step.validate, preparationRun: run,
              approvedStep: review == nil, writerControl: step.writerControl,
              onSuccess: { [weak self, weak run] response in
                  guard let self, let run, self.preparation === run else { return }
                  run.record(step, response: response)
              })
        if !busy && confirmation == nil { run.block(message.isEmpty ? "Couldn’t save the request." : message) }
    }

    private func stage(_ path: String, body: J, confirm: String, detail: String, technicalDetail: String = "",
                       presentation: PreparationPresentation? = nil, recoveryDetail: String? = nil,
                       paneGeneration: String? = nil,
                       form: DesktopForm? = nil, validate: ((J) -> Bool)? = nil,
                       preparationRun: TaskPreparation? = nil, approvedStep: Bool = false, writerControl: WriterControl? = nil,
                       onSuccess: ((J) -> Void)?) {
        guard let identity, !state.isNull, !readOnly, !busy, confirmation == nil else { return }
        guard storageAvailable else { showError(DesktopError.storage.localizedDescription); return }
        guard pending == nil else { showError(DesktopError.pending.localizedDescription); return }
        let request = DesktopRequest(path: path, body: body)
        if path == "/api/operation", request.kind == "role_resume" || request.kind == "restart_resume" {
            let ids = request.kind == "role_resume" ? [body["session_id"]] : body["session_ids"].items
            for id in ids {
                let session = state.row("active_sessions", id.text)
                let owner = state.row("tasks", session["task_id"].text)
                if let issue = owner.reviewerResumeLimit(for: session) {
                    showError(issue)
                    return
                }
            }
        }
        do {
            try validateSelection(request)
            var saved = try SavedMutation(identity: identity, revision: binding.revision,
                                          projectID: preparationRun?.projectID ?? projectID,
                                          taskID: preparationRun?.taskID ?? taskID, request: request, title: confirm,
                                          detail: recoveryDetail ?? detail, snapshot: state,
                                          paneGeneration: paneGeneration)
            saved.formID = form?.id
            var review = DesktopConfirmation(presentation: presentation, title: confirm, detail: detail, technicalDetail: technicalDetail, binding: binding,
                                             action: .send(request, saved, form, validate, onSuccess), writerControl: writerControl)
            review.setupPermission = setupPermissionReview(request, in: state)
            preparationRun?.requestID = review.id
            if approvedStep && (form != nil || (preparationRun != nil && preparationRun === preparation)) {
                performReview(review)
            } else {
                confirmation = review
            }
        } catch {
            showError((error as? DesktopError ?? .invalid).localizedDescription)
        }
    }

    private func validateCheckpoint(_ request: DesktopRequest, in snapshot: J) throws {
        let switching = request.kind == "switch_role_request"
        guard switching || request.kind == "snapshot_freeze" else { return }
        guard let body = request.body, switching || body.validCheckpointRequest else { throw DesktopError.invalid }
        let generation = body[switching ? "old_generation_id" : "expected_generation_id"]
        let implementers = snapshot["active_sessions"].items.filter {
            $0["role"] == "implementer" && $0["attempt_id"].matchesIdentifier(body["attempt_id"])
        }
        guard let source = implementers.first(where: {
            (sessionID.isEmpty || $0.id == sessionID) && $0["role_generation_id"].matchesIdentifier(generation)
        }),
              taskID.isEmpty || source["task_id"].text == taskID
        else { throw DesktopError.stale }
        let owner = snapshot.row("tasks", source["task_id"].text)
        guard canFreezeCheckpoint(session: source, task: owner, state: snapshot),
              projectID.isEmpty || owner["project_id"].text == projectID else { throw DesktopError.stale }
        if switching {
            let setting = owner.setting("implementer")
            guard page == .sessions, source.id == sessionID, owner.id == taskID, owner["project_id"].text == projectID,
                  source["lane_id"] == "default", owner["workspace_mode"] == "isolated_worktree",
                  !owner["task_access"]["state"].oneOf("active", "blocked"),
                  body["role"] == "implementer", body["expected_task_version"] == owner["version"],
                  body["settings_revision"] == setting["revision"], setting["config"]["provider"] != source["provider"],
                  let checkpoint = ImplementerHandoff.checkpoint(task: owner, session: source),
                  body["snapshot_id"] == checkpoint["id"], body["handoff"]["checkpoint"] == checkpoint["id"],
                  body["handoff"]["manifest_hash"] == checkpoint["manifest_hash"],
                  body["handoff"]["summary"].present else { throw DesktopError.stale }
        }
    }

    func canCancelPreparation(_ setup: J) -> Bool {
        let matches = state["trip_setups"].items.filter {
            $0["project_id"].text == projectID && $0["setup_operation_id"] == project["trip"]["setup_operation_id"]
        }
        return !readOnly && !project.isNull && matches == [setup] && setup["state"] == "discovery"
            && setup.has("setup_operation_id", "discovery_attempt_id") && setup["can_cancel_preparation"] == true
    }

    private func validateCancellation(_ request: DesktopRequest, in snapshot: J) throws {
        if let body = request.body, request.kind == "control", body["payload"]["queued_probe"].present {
            guard request.path == "/api/command", let run = preparation,
                  var expected = run.queuedCancellation(self, in: snapshot) else { throw DesktopError.stale }
            expected["operation_id"] = body["operation_id"]
            guard body == expected else { throw DesktopError.stale }
            return
        }
        guard let body = request.body, request.kind == "trip", body["action"] == "cancel_setup_preparation" else { return }
        let setups = snapshot["trip_setups"].items.filter { $0.matches(body, "project_id", "setup_operation_id") }
        guard request.path == "/api/command", body["project_id"].text == projectID, setups.count == 1,
              snapshot.row("projects", projectID) == project, project["version"] == body["expected_project_version"],
              canCancelPreparation(setups[0]), setups[0].matches(body, "discovery_attempt_id") else { throw DesktopError.stale }
    }

    // The service revision covers all projects. Keep the original journal
    // record and all selection checks, including the specific grant or scope.
    private func matchesWriter(_ review: DesktopConfirmation, in snapshot: J) -> Bool {
        guard let control = review.writerControl, let run = preparation, run.requestID == review.id,
              run.current(self), run.selected(self), !reconnecting, pending == nil,
              review.binding == binding, case .send(let request, let saved, nil, _, _) = review.action,
              saved.identity == identity, saved.taskID == run.taskID, saved.projectID == run.projectID,
              saved.revision == binding.revision, snapshot["incarnation"].text == saved.identity.incarnation,
              let old = Int64(binding.revision), let latest = Int64(snapshot["revision"].text), latest >= old,
              request.path == "/api/command", let body = request.body else { return false }
        var expected = control.body
        expected["operation_id"] = body["operation_id"]
        return body == expected && control.matches(run.scope(in: snapshot))
    }

    private func canRefreshAccessReview(_ review: DesktopConfirmation, in snapshot: J) -> Bool {
        guard review.binding == binding, case .send(let request, let saved, nil, _, _) = review.action,
              request.path == "/api/command", let body = request.body,
              body["kind"].oneOf("authorize_task_access", "revoke_task_access", "control"),
              saved.identity == identity, snapshot["incarnation"].text == saved.identity.incarnation,
              let previous = Int64(binding.revision), let latest = Int64(snapshot["revision"].text), latest >= previous,
              saved.projectID == projectID, saved.taskID == taskID, !taskID.isEmpty,
              body["task_id"].text == taskID, body["expected_version"] == task["version"] else { return false }
        let current = snapshot.row("tasks", taskID)
        let owner = snapshot.row("projects", projectID)
        let access = current["task_access"]
        guard current["project_id"].text == projectID, !current["archived"].flag,
              current["version"] == task["version"], current["title"] == task["title"],
              current["lifecycle"] == task["lifecycle"], current["active_attempt"]["id"] == task["active_attempt"]["id"],
              access == task["task_access"], owner["display_name"] == project["display_name"],
              owner["repository_identity"] == project["repository_identity"] else { return false }
        if request.kind == "authorize_task_access" {
            return preparation?.requestID == review.id && preparation?.fullAccess == true &&
                current == task && owner == project && access["state"] == "available" &&
                body["scope_hash"] == access["scope_hash"] &&
                TicketQueueState(task: current, project: owner, decisions: snapshot["decisions"].items).canQueue
        }
        guard access["state"].oneOf("active", "blocked"), access["grant_id"].present else { return false }
        if request.kind == "revoke_task_access" { return body["grant_id"] == access["grant_id"] }
        let context = DecisionContext(self, page: page)
        return body["action"] == "pause_now" && body["payload"] == .object([:]) && context.live &&
            context.allows("pause_now") && snapshot["decisions"].items.contains(context.decision)
    }

    private func validateTaskAccess(_ request: DesktopRequest, in snapshot: J) throws {
        guard let body = request.body, body["kind"].oneOf("authorize_task_access", "revoke_task_access") else { return }
        let current = snapshot.row("tasks", taskID)
        let access = current["task_access"]
        guard request.path == "/api/command", body["task_id"].text == taskID,
              current["project_id"].text == projectID, current["version"] == body["expected_version"],
              access == task["task_access"], !current["archived"].flag else { throw DesktopError.stale }
        if request.kind == "authorize_task_access" {
            guard current["lifecycle"] == "backlog", current["active_attempt"].isNull,
                  current["workspace_mode"] == "isolated_worktree", access["state"] == "available",
                  body["scope_hash"].isDigest, body["scope_hash"] == access["scope_hash"] else { throw DesktopError.stale }
        } else {
            guard access["state"].oneOf("active", "blocked"), body["grant_id"].present,
                  body["grant_id"] == access["grant_id"] else { throw DesktopError.stale }
        }
    }

    private func setupPermissionReview(_ request: DesktopRequest, in snapshot: J) -> SetupPermissionReview? {
        guard request.kind == "decide_permission", let body = request.body else { return nil }
        let row = snapshot.row("permission_requests", body["request_id"].text)
        guard let agent = snapshot.setupAgent(for: row) else { return nil }
        return SetupPermissionReview(request: row, session: agent.session, project: agent.project.id,
                                     ownerTask: agent.ownerTaskID,
                                     preparation: page == .sessions ? nil : preparation.map(ObjectIdentifier.init),
                                     tab: sessionTab)
    }

    private func validateSetupDecision(_ request: DesktopRequest, in snapshot: J) throws {
        guard request.kind == "decide_permission", let body = request.body else { return }
        let original = state.row("permission_requests", body["request_id"].text)
        let session = state.row("active_sessions", original["session_id"].text)
        let latest = snapshot.row("permission_requests", original.id)
        guard !session["setup_operation_id"].isNull ||
                !snapshot.row("active_sessions", latest["session_id"].text)["setup_operation_id"].isNull else { return }
        guard snapshot["incarnation"] == state["incarnation"], snapshot["revision"] == state["revision"],
              original == latest, latest["revision"] == body["expected_revision"],
              let owner = snapshot.setupAgent(for: latest), owner.session == session,
              owner.project.id == state.setupAgent(for: original)?.project.id,
              owner.ownerTaskID == state.setupAgent(for: original)?.ownerTaskID,
              snapshot.setupRequest(for: session) == latest,
              SessionScope(self).setupDecision(original, decision: body["decision"].text)
        else { throw DesktopError.stale }
    }

    private func validateSelection(_ request: DesktopRequest) throws {
        try validateSetupDecision(request, in: state)
        guard let body = request.body else { throw DesktopError.invalid }
        try validateCancellation(request, in: state)
        try validateCheckpoint(request, in: state)
        try validateTaskAccess(request, in: state)
        if request.path == "/api/delivery/command" {
            let context = DecisionContext(self, page: page)
            guard context.current, context.acceptedResult, !context.main,
                  let target = ChangeTarget(context), target.deliveryRequest == body["target"],
                  target.isCurrent(self) else { throw DesktopError.stale }
        }
        if let scope = request.scopedProject {
            guard !project.isNull, scope == projectID else { throw DesktopError.stale }
        }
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
        if request.kind == "progression" {
            let task = state.row("tasks", taskID)
            let attempt = task["active_attempt"], view = attempt["progression"]
            guard page == .decisions, task["project_id"].text == projectID, body["task_id"].text == taskID,
                  attempt["id"] == body["attempt_id"], view.matches(body, "task_id", "attempt_id", "expected_version", "revision"),
                  view["actions"].items.contains(where: { $0.matches(body, "action", "gate") })
            else { throw DesktopError.stale }
        }
        if request.kind == "request_plan_changes" {
            let task = state.row("tasks", taskID)
            guard !task.isNull, body["task_id"].text == taskID, body["project_id"].text == projectID,
                  task["project_id"] == body["project_id"], task["active_attempt"]["phase"] == "awaiting_plan_approval",
                  body["feedback"].present, body["feedback"].text.utf8.count <= 4096,
                  body["authorize_extra_review"].isBool else { throw DesktopError.stale }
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
                if command["kind"].oneOf("approve_plan", "request_plan_changes") || command["action"] == "authorize_implementation" {
                    let attempt = task["active_attempt"]
                    guard command["plan_hash"].present, attempt["id"] == command["attempt_id"],
                          attempt["plan_hash"] == command["plan_hash"] else { throw DesktopError.stale }
                }
            }
        }
    }

    // General commands have no read-only receipt endpoint. A snapshot can
    // establish the latest workspace state, never delivery or nondelivery.
    func checkRequestStatus() {
        guard let saved = pending, !busy, !readOnly, storageAvailable, let client,
              confirmation == nil, !state.isNull else { return }
        if saved.identity == client.identity && saved.recovery == .conversation {
            reviewRecovery()
            return
        }
        checkedRequest = nil
        let origin = binding
        busy = true
        mutationTask = Task {
            defer {
                if generation == origin.generation {
                    busy = false
                    mutationTask = nil
                    if refreshQueued { refresh(feedback: false) }
                }
            }
            do {
                let snapshot = try await client.read("/api/state")
                guard try await journal.load(client.identity.instanceKey) == saved,
                      binding == origin, pending == saved, !Task.isCancelled else { throw DesktopError.stale }
                try apply(snapshot, selectInitial: false)
                checkedRequest = saved.id
                checkedRevision = snapshot["revision"].text
                if let request = saved.request, request.kind == "progression", let command = request.body,
                   let receipt = snapshot.row("tasks", saved.taskID)["active_attempt"]["progression"]["decisions"].items.first(where: {
                       $0["decision"] == command && $0["actor"] == "human_control"
                   }) {
                    message = "Decision recorded · " + desktopWords(receipt["effect"]["outcome"].text) + ". Check History. Nothing was resent."
                } else {
                    message = "Workspace checked. Delivery is still unknown. Inspect the affected item before deciding. Nothing was resent."
                }
            } catch {
                guard generation == origin.generation, !Task.isCancelled else { return }
                if case DesktopError.changed = error { readFailed(.changed) }
                showError("Couldn’t check this request. Refresh and try again. Nothing was resent.")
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
            effect = "Delivery is still unknown. This sends the original request with the same ID. If it never arrived, the service can carry it out now. Do not send a new request for the same change."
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
        guard let pending, !busy, !readOnly, storageAvailable, confirmation == nil, !state.isNull else { return }
        if let id = pending.reconciliationID {
            confirmation = DesktopConfirmation(title: "Remove saved reconciliation",
                detail: "Only remove reconciliation \(id.uuidString) after inspecting its outcome. This cannot undo it. The original conversation request will remain pending.",
                binding: binding, action: .remove(pending))
            return
        }
        let draft = pending.formID == nil ? "" : " The linked draft stays locked because its outcome is unknown."
        confirmation = DesktopConfirmation(title: "Remove saved request",
            detail: "Check the affected item first. Removing this local record cannot stop work or undo changes. A new request could repeat the action." + draft + "\n\n" + pending.title + "\n" + pending.detail,
            binding: binding, action: .remove(pending))
    }

    func cancelConfirmation() {
        if let review = confirmation, preparation?.requestID == review.id {
            stopPreparation()
        }
        confirmation = nil
    }

    func reviewDiscard() {
        guard readOnly, hasOpenWork, !busy, confirmation == nil else { return }
        confirmation = DesktopConfirmation(title: "Discard unsaved work",
            detail: "Discard unsaved edits and any pending import, then reload the workspace? This cannot be undone. Saved requests and local drafts remain on disk.",
            binding: binding, action: .discardDraft)
    }

    func confirm() {
        guard let review = confirmation, !busy else { return }
        confirmation = nil
        performReview(review)
    }

    private func citationAvailable(in form: DesktopForm) async throws -> Bool {
        let citation = form.fields["ledgerReference"]
        guard !citation.isNull else { return true }
        guard citation["project_id"].text == form.scope.projectID else { return false }
        let ledger = try await read("/api/ledger/read", body: [
            "project_id": citation["project_id"], "task_id": .null, "entry_id": citation["id"]
        ])
        guard let entry = ledger["entries"].items.first else { return false }
        return entry["withheld"] != true && entry["citation_unavailable"] != true && entry["superseded_by"].isNull
    }

    private func performReview(_ review: DesktopConfirmation) {
        if let run = preparation, run.requestID == review.id, !run.current(self) {
            run.block("The selected task changed. Review it before continuing.")
            return
        }
        if case .discardDraft = review.action {
            guard review.binding == binding, readOnly, hasOpenWork else { return }
            for id in Array(dirtyForms) { finishWrite(id, saved: nil) }
            invalidateConnection()
            clearState(nil)
            return
        }
        guard let client, !readOnly else { return }
        guard review.binding == binding, !state.isNull else { showError(DesktopError.stale.localizedDescription); return }
        busy = true
        message = ""
        mutationTask = Task {
            var review = review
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
                case .send(let request, var saved, let form, let validate, let success):
                    let current: J
                    do {
                        if let control = review.writerControl {
                            guard self.matchesWriter(review, in: self.state), let run = self.preparation else {
                                throw DesktopError.stale
                            }
                            let local = try await inspectWriterProbe(control.writer, model: self, fullAccess: run.fullAccess, main: run.main)
                            guard local.issue == nil, local.installationKey == control.inspection.installationKey,
                                  local.version == control.inspection.version else {
                                guard self.matchesWriter(review, in: self.state) else { throw DesktopError.stale }
                                run.block(local.issue ?? "The installed agent changed. Cancel the test and review a fresh test.",
                                          probe: WriterProbeTarget(run.scope(in: self.state)))
                                return
                            }
                        }
                        current = try await client.read("/api/state")
                    } catch {
                        guard self.generation == review.binding.generation, !Task.isCancelled else { return }
                        if case DesktopError.unavailable = error, let run = self.preparation, run.requestID == review.id {
                            // Only the preflight read was attempted. A new review
                            // must be derived from the next verified snapshot.
                            run.requestID = nil
                            self.pollInterrupted()
                            return
                        }
                        if self.hasDraft {
                            self.readFailed(error as? DesktopError ?? .unavailable)
                        }
                        throw error
                    }
                    if self.reconnecting, let run = self.preparation, run.requestID == review.id {
                        if review.writerControl != nil {
                            run.block("The connection changed. Refresh and review the agent test in Project setup.")
                        } else {
                            run.requestID = nil
                        }
                        return
                    }
                    guard self.binding == review.binding,
                          self.target.isNull || (current.offers(self.target, attentionID: self.targetAttentionID)
                              && current.resolves(self.target)) else {
                        throw DesktopError.stale
                    }
                    if review.writerControl != nil {
                        guard self.matchesWriter(review, in: current) else { throw DesktopError.stale }
                        try self.apply(current, selectInitial: false)
                        review.rebindWriter(to: current["revision"].text)
                        saved.revision = review.binding.revision
                        guard self.matchesWriter(review, in: self.state) else { throw DesktopError.stale }
                    }
                    let sameRevision = current["revision"].text == saved.revision && self.binding.revision == saved.revision
                    if !sameRevision && !self.canRefreshAccessReview(review, in: current) {
                        // Recording a scheduler decision can advance the revision during a CLI check.
                        // Nothing was journaled or sent. Let the deferred refresh plan a new step
                        // using only grants from successful commands.
                        guard let run = self.preparation, run.requestID == review.id,
                              form == nil, self.pending == nil, saved.identity == client.identity,
                              saved.revision == self.binding.revision,
                              let previous = Int64(saved.revision), let latest = Int64(current["revision"].text),
                              latest > previous else { throw DesktopError.stale }
                        run.requestID = nil
                        return
                    }
                    guard review.setupPermission == self.setupPermissionReview(request, in: current) else {
                        throw DesktopError.stale
                    }
                    try self.validateSetupDecision(request, in: current)
                    try self.validateCheckpoint(request, in: current)
                    try self.validateCancellation(request, in: current)
                    try self.validateTaskAccess(request, in: current)
                    if let form {
                        guard try await self.citationAvailable(in: form) else {
                            self.showError("This ledger entry is no longer available to cite. Choose Remove reference in the task draft and save again.")
                            return
                        }
                        guard self.originals[form.id] == form, self.formStatus(form) == .saved,
                              current.row("projects", self.projectID) == self.project,
                              current.row("tasks", form.scope.taskID) == self.state.row("tasks", form.scope.taskID) else {
                            throw DesktopError.stale
                        }
                    }
                    try Task.checkCancellation()
                    do {
                        try await self.journal.save(saved, form: form)
                    } catch {
                        if form != nil, self.generation == review.binding.generation {
                            self.formsAvailable = false
                            self.storageAvailable = false
                        }
                        throw error
                    }
                    try Task.checkCancellation()
                    if review.writerControl != nil || review.setupPermission != nil {
                        do {
                            guard self.binding == review.binding,
                                  review.writerControl == nil || self.matchesWriter(review, in: self.state),
                                  review.setupPermission == self.setupPermissionReview(request, in: self.state)
                            else { throw DesktopError.stale }
                            try self.validateSetupDecision(request, in: self.state)
                        } catch {
                            self.pending = saved
                            try await self.release(saved, resolution: .refused)
                            throw error
                        }
                    }
                    self.pending = saved
                    self.checkedRequest = nil
                    if let id = saved.formID, let index = self.localForms.firstIndex(where: { $0.id == id }) {
                        self.localForms[index].intent = saved.id
                        self.originals[id] = self.localForms[index]
                    }
                    guard self.binding == review.binding else {
                        try await self.release(saved, resolution: .refused)
                        if self.reconnecting, let run = self.preparation, run.requestID == review.id {
                            run.requestID = nil
                            return
                        }
                        throw DesktopError.stale
                    }
                    try await self.deliver(request, saved: saved, client: client, review: review,
                                           validate: validate, success: success)
                case .recover(let saved):
                    guard self.canRecover, saved.identity == client.identity, self.pending == saved, let request = saved.request,
                          try await self.journal.load(saved.identity.instanceKey) == saved,
                          self.binding == review.binding else { throw DesktopError.stale }
                    try Task.checkCancellation()
                    if saved.recovery == .resend {
                        let current = try await client.read("/api/state")
                        guard self.binding == review.binding, current["revision"].text == self.checkedRevision,
                              self.canRecover, saved.ticketRetryBlock(in: current) == nil, !Task.isCancelled else {
                            self.checkedRequest = nil
                            throw DesktopError.stale
                        }
                        try self.validateCancellation(request, in: current)
                        if let id = saved.formID {
                            guard let form = self.originals[id], form.intent == saved.id else { throw DesktopError.stale }
                            guard try await self.citationAvailable(in: form) else {
                                self.checkedRequest = nil
                                self.showError("This ledger entry is no longer available to cite. Nothing was resent. The original request may have created the task. Check the board before creating a replacement.")
                                return
                            }
                            guard self.binding == review.binding, self.pending == saved, self.canRecover,
                                  self.originals[id] == form, !Task.isCancelled else { throw DesktopError.stale }
                            try self.journal.verifyForm(form)
                        }
                        self.checkedRequest = nil
                    }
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
                if let run = self.preparation, run.requestID == review.id {
                    if self.pending != nil {
                        run.block("Delivery paused. Check the saved request and the current test in History. Don’t send it again.")
                    } else if review.writerControl != nil, case .stale = problem {
                        run.block("The project, agent or permission changed. Review the current test in Project setup.")
                    } else {
                        run.block(problem.localizedDescription)
                    }
                } else if review.setupPermission != nil && self.pending != nil {
                    self.showError("Delivery paused. Check the saved request and Needs you. Don’t send the decision again.")
                } else {
                    self.showError(problem.localizedDescription)
                }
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

    private func release(_ saved: SavedMutation, resolution: DesktopJournal.Resolution = .unknown,
                         creation: TicketCreation? = nil, onReleased: () -> Void = {}) async throws {
        if saved.formID != nil && resolution != .unknown {
            deferredResolution = DeferredResolution(saved: saved, outcome: resolution, creation: creation)
        }
        do {
            try await journal.remove(saved, resolution: resolution)
        } catch {
            if pending == saved && saved.formID != nil {
                formsAvailable = false
                storageAvailable = false
                throw DesktopError.storage
            }
            throw error
        }
        try Task.checkCancellation()
        if deferredResolution?.saved == saved { deferredResolution = nil }
        finishRelease(saved, resolution: resolution, creation: creation, onReleased: onReleased)
    }

    private func finishRelease(_ saved: SavedMutation, resolution: DesktopJournal.Resolution,
                               creation: TicketCreation?, deferred: Bool = false, onReleased: () -> Void = {}) {
        let origin = generation
        var confirmed: DesktopForm.Confirmation?
        var recoveryMessage: String?
        if let id = saved.formID, let request = saved.request, let index = localForms.firstIndex(where: {
            $0.id == id && $0.intent == saved.id && $0.scope.identity == saved.identity
                && $0.scope.projectID == saved.projectID && $0.matches(request)
        }) {
            switch resolution {
            case .confirmed:
                let form = localForms.remove(at: index)
                finishWrite(id, saved: nil)
                confirmed = DesktopForm.Confirmation(id: id, scope: form.scope, creation: creation)
                if deferred { recoveryMessage = creation?.message ?? "Changes saved. Don’t submit them again." }
            case .refused:
                localForms[index].intent = nil
                originals[id] = localForms[index]
                if deferred { recoveryMessage = "Save refused. Your local draft was kept. Review it before trying again." }
            case .unknown: break
            }
        }
        checkedRequest = nil
        if pending == saved { pending = nil }
        // Let the ordinary save route use its result before an editor can
        // close. Deferred cleanup has only the previously confirmed outcome.
        onReleased()
        guard generation == origin, !draftDetached, identity == saved.identity else { return }
        if let missing = creation?.missingRole {
            let revision = state.row("projects", saved.projectID)["trip"]["active_config_revision_id"]
            pendingTeamRole = (saved.projectID, missing, revision)
        }
        if let recoveryMessage { message = recoveryMessage }
        if let confirmed { confirmedForm = confirmed }
    }

    private func deliver(_ request: DesktopRequest, saved: SavedMutation, client: NativeClient,
                         review: DesktopConfirmation, validate: ((J) -> Bool)?, success: ((J) -> Void)?) async throws {
        defer {
            // A lost reply can also mean the withdrawal committed.
            if request.changesLessons, saved.identity == identity, saved.projectID == projectID {
                clearLessonNavigation()
                if ledgerCitation?.projectID == projectID { ledgerCitation = nil }
            }
        }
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
            if case DesktopError.unsupported = error, request.path == "/api/ledger/memory", recovery == nil {
                try await release(saved, resolution: .refused)
                throw error
            }
            if case DesktopError.refused(let terminal) = error, terminal || (recovery == nil && !request.isConversation) {
                try await release(saved, resolution: .refused)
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
        let creation = try TicketCreation(saved: saved, request: request, result: result)
        if let creation {
            let existing = state.row("tasks", creation.id)
            guard existing.isNull || (recovery == .resend && existing["project_id"].text == saved.projectID)
            else { throw DesktopError.uncertain }
        }
        // A knowledge hold records the request without starting rework. Keep the feedback editable.
        let heldReview = result["state"] == "knowledge_hold" && saved.formID.flatMap { originals[$0] }?.scope.kind == .review
        try await release(saved, resolution: heldReview ? .refused : .confirmed, creation: creation) {
            if response["result"]["outcome"] == "closed_without_start" {
                receipt("The request was closed without starting any provider checks.")
            } else if result["state"].oneOf("workspace_recovery_stale", "workspace_recovery_required") {
                message = "The reservation changed or still needs recovery. Review the latest record in Diagnostics."
            } else if request.kind == "trip" && result["state"] == "aborted" {
                receipt("Preparation cancelled. Your project folder was kept.")
            } else if request.kind == "revoke_task_access" {
                receipt(task["lifecycle"] == "ready"
                    ? "Full access revoked. This task is back in Drafts."
                    : "Full access revoked. Check the task’s status before continuing.")
            }
            if review.binding == binding { success?(response) }
            if request.kind == "create_task" && result["state"] == "backlog" && preparingCreation == nil {
                receipt("Task saved in Drafts. It hasn’t been queued.")
            }
        }
    }

    private func matchesSnapshot(_ request: DesktopRequest, result: J) -> Bool {
        guard let body = request.body else { return false }
        switch request.kind {
        case "add_project", "register_project":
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
            if result["detail"]["local_writer_check"].flag {
                let profile = task["workflow"]["selected_profile_revision"]
                let settings = result["detail"]["actor_settings"]
                guard task["workflow"]["family"] == "single_agent", profile["id"] == settings["profile_revision_id"],
                      settings.matches(profile, "provider", "model", "effort") else { return false }
            }
            return result["detail"]["authorization"] == task["workflow"]["checkout_scope"]
        default: return true
        }
    }
}

private extension J {
    var validReportEntry: Bool {
        let digest = self["sha256"].text.utf8
        return fields.count == 13 && has("id", "attempt_id", "result_id", "provider", "role", "path", "name")
            && self["created_at"].timestampDate != nil && ReportFormat(rawValue: self["format"].text) != nil
            && digest.count == 64 && digest.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
            && self["revision"].isString && self["superseded"].isBool && self["saved"].isBool
    }

    func matchesTaskReport(_ request: J) -> Bool {
        guard request.has("project_id", "task_id"), matches(request, "kind", "project_id", "task_id") else { return false }
        switch request["kind"] {
        case "list":
            let scoped = request.fields["attempt_id"] != nil || request.fields["result_id"] != nil
            guard !scoped || request.has("attempt_id", "result_id") else { return false }
            guard fields.count == 5, case .array(let documents) = self["documents"],
                  nullableStrings("next_cursor"), self["next_cursor"].isNull ||
                    self["next_cursor"].text == documents.last?.id
            else { return false }
            return Set(documents.map(\.id)).count == documents.count && documents.allSatisfy {
                $0.validReportEntry && $0["saved"].flag && $0["id"] != request["cursor"]
                    && (!scoped || $0.matches(request, "attempt_id", "result_id"))
            }
        case "document":
            guard request.has("attempt_id", "document_id", "sha256") else { return false }
        case "reference":
            guard request.has("attempt_id", "source_id", "reference"),
                  ReportSource.Kind(rawValue: request["source_kind"].text) != nil else { return false }
        default: return false
        }
        if let reason = fields["unavailable"] {
            return fields.count == 4 && ReportUnavailable(rawValue: reason.text) != nil
        }
        let document = self["document"]
        guard fields.count == 5, document.validReportEntry, document.matches(request, "attempt_id"),
              case .string(let content) = self["content"], content.utf8.count <= 256 * 1024,
              desktopDigest(content) == document["sha256"].text else { return false }
        if request["kind"] == "document" {
            return document["saved"].flag && document["id"] == request["document_id"] && document.matches(request, "sha256")
        }
        return (document["saved"].flag || !document["superseded"].flag) &&
            (request["source_kind"] != "report" || document["result_id"] == request["source_id"])
    }
}
