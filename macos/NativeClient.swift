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
    var isString: Bool { if case .string = self { return true }; return false }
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

    func startRequest(for taskID: String) -> J {
        self["start_requests"].items.first { $0["task_id"].text == taskID } ?? .null
    }
}

extension J {
    func revisesSetup(_ source: J) -> Bool {
        let detail = self["detail"], predecessor = detail["supersedes_setup_operation_id"]
        return source.present && detail["revised_setup_operation_id"] == source && predecessor.present &&
            self["entity_id"].present && self["entity_id"] != source && self["entity_id"] != predecessor
    }

    func matchesSetupRevision(_ source: J, projectID: String, in snapshot: J, replay: Bool = false) -> Bool {
        guard revisesSetup(source), !projectID.isEmpty else { return false }
        let rows = snapshot["trip_setups"].items.filter { $0["project_id"].text == projectID }
        let detail = self["detail"]
        // On journal replay the new draft may already have replaced the reviewed one.
        let saved = rows.filter { $0["setup_operation_id"] == self["entity_id"] }
        if let draft = saved.first {
            return replay && saved.count == 1 && draft.matches(detail, "supersedes_setup_operation_id", "proposal_hash")
        }
        let originals = rows.filter { $0["setup_operation_id"] == source }
        guard originals.count == 1, let original = originals.first else { return false }
        let predecessor = detail["supersedes_setup_operation_id"]
        if original["state"] == "activated" { return predecessor == source }
        let active = rows.filter { $0["state"] == "activated" }
        let prior = original["supersedes_setup_operation_id"]
        if active.isEmpty {
            let trip = snapshot.row("projects", projectID)["trip"]
            if trip.fields["active_config_revision_id"] == .null { return predecessor == source }
            if trip["active_config_revision_id"].present && !prior.present { return false }
            return predecessor == (prior.present ? prior : source)
        }
        return predecessor == prior && active.filter { $0["setup_operation_id"] == prior }.count == 1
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
    case "workflow.task_access_stale", "scheduler.task_access_stale": return "the task permission changed. Revoke it and review the task."
    case "task_access_pause_requested": return "pausing after the task permission changed"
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
    case inbox, board, chat, ledger, presets, overview, tickets, decisions, sessions, projects, providers, history, automation, diagnostics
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

@MainActor
final class EvidencePages: ObservableObject {
    @Published private(set) var rows = [J]()
    @Published private(set) var remaining: Int64?
    @Published private(set) var loading = false
    @Published private(set) var failed = false
    private var cursor = J.null
    private var source = J.null
    private var origin: DesktopIdentity?
    private var request: Task<Void, Never>?
    private var token = UUID()

    func reset() {
        request?.cancel()
        token = UUID()
        loading = false
        failed = false
        remaining = nil
        cursor = .null
        rows = []
        source = .null
        origin = nil
    }

    func current(_ model: DesktopModel) -> Bool {
        origin == model.identity && source["revision"] == model.state["revision"]
            && source["project_id"].text == model.projectID &&
            (source["kind"] == "verification" || (source["task_id"] == model.task["id"]
                && source["attempt_id"] == model.task["active_attempt"]["id"]))
    }

    func stale(_ model: DesktopModel) -> Bool {
        origin != nil && !current(model)
    }

    func merged(with initial: [J], model: DesktopModel) -> [J] {
        guard current(model) else { return initial }
        return Self.merge(initial, rows)
    }

    static func merge(_ initial: [J], _ page: [J]) -> [J] {
        var seen = Set(initial.map(\.id))
        return initial + page.filter { seen.insert($0.id).inserted }
    }

    func pageQuery(_ scope: J, snapshot: J) -> J {
        source = scope
        if scope["kind"] == "active", remaining == nil {
            let attempt = scope["attempt_id"]
            let boundary = snapshot["guidance_counts"][attempt.text]["active_cursor"]
            if boundary.present {
                rows = snapshot["guidance"].items.filter { $0["attempt_id"] == attempt && $0.activeGuidance }
                cursor = boundary
            }
        }
        var query = scope
        query["cursor"] = cursor
        return query
    }

    func append(_ reply: J, for query: J) throws {
        let request = DesktopRequest(path: "/api/history/evidence", body: query)
        let loaded = rows + reply["rows"].items
        guard query.matches(source, "kind", "project_id", "task_id", "attempt_id", "revision"),
              query["cursor"] == cursor, request.readMatches(reply),
              let left = reply["remaining"].number, let total = reply["total"].number,
              total >= left, total - left == Int64(loaded.count),
              Set(loaded.map(\.id)).count == loaded.count else { throw DesktopError.invalid }
        rows = loaded
        cursor = reply["next_cursor"]
        remaining = left
    }

    func more(_ kind: String, model: DesktopModel) {
        if !current(model) || source["kind"].text != kind { reset() }
        guard !loading, remaining != 0 else { return }
        origin = model.identity
        let project = kind == "verification"
        let scope: J = ["kind": .string(kind), "project_id": .string(model.projectID), "revision": model.state["revision"],
                        "task_id": project ? .null : model.task["id"], "attempt_id": project ? .null : model.task["active_attempt"]["id"]]
        let query = pageQuery(scope, snapshot: model.state)
        let id = UUID()
        token = id
        loading = true
        failed = false
        request = Task { [weak self] in
            guard let self else { return }
            defer { if token == id { loading = false } }
            do {
                let reply = try await model.read("/api/history/evidence", body: query)
                guard token == id, current(model), !Task.isCancelled else { return }
                try append(reply, for: query)
            } catch {
                if token == id && current(model) { failed = true }
            }
        }
    }
}

struct DesktopIdentity: Codable, Equatable {
    let instanceKey: String
    let incarnation: String
}

// Only present the local restoration instruction from a confirmed refusal.
// Keep all journal and retry decisions tied to the operation receipt.
private func explainMissingExecutable(_ reason: J) throws {
    let text = reason.text
    guard text.hasPrefix("Restore the configured executable "),
          text.utf8.count <= 512, text.rangeOfCharacter(from: .controlCharacters) == nil,
          !sensitivePermissionText(text) else { return }
    throw DesktopError.localCheckRefused(text, terminal: true)
}

enum DesktopError: LocalizedError {
    case changed, stale, unsupported, invalid, unavailable, tooLarge, storage, olderJournal, pending, uncertain
    case refused(terminal: Bool)
    case localCheckRefused(String, terminal: Bool)
    case ideaRefused(String, terminal: Bool)
    case startRefused(String, terminal: Bool)
    case chatRefused(String, terminal: Bool)

    var errorDescription: String? {
        switch self {
        case .changed: return "The connected service changed. Refresh and check the selected workspace."
        case .stale: return "This item changed or is no longer available. Refresh and review the current item."
        case .unsupported: return "This service does not support the requested native action. Update the service when work is idle."
        case .invalid: return "The service returned an unexpected response. Refresh or check for a service update."
        case .unavailable: return "The service did not respond. Check its status and refresh."
        case .tooLarge: return "Too much data to display. Choose fewer items."
        case .storage: return "Can’t verify saved requests on this Mac. Keep the files and check storage before making changes."
        case .olderJournal: return "This version can’t open the saved drafts or requests. Keep the folder and use a compatible app to check them. Nothing was resent."
        case .pending: return "Check the saved request before submitting another change."
        case .uncertain: return "We can’t confirm this action yet. Refresh and check the saved request before trying again."
        case .refused: return "The service refused this request. Refresh and review the current requirements before continuing."
        case .localCheckRefused(let reason, _), .startRefused(let reason, _), .ideaRefused(let reason, _),
             .chatRefused(let reason, _): return reason
        }
    }
}

enum TaskStartAction: String {
    case start = "start_task"
    case withdraw = "withdraw_start"
}

struct DesktopRequest: Codable, Equatable {
    let path: String
    let body: J?

    fileprivate var writerActivation: J? {
        guard path == "/api/operation", kind == "workflow", let command = body?["command"],
              command["kind"] == "activate_profile_admission" else { return nil }
        return command
    }

    var localCheck: Bool {
        guard let body else { return false }
        if path == "/api/command" && kind == "trip" {
            return body["action"].oneOf("check_setup_locally", "check_runtime_locally")
        }
        return path == "/api/operation" && kind == "workflow" && body["command"]["kind"] == "activate_first_use"
    }

    var changesLessons: Bool { path == "/api/ledger/memory" || path == "/api/ledger/correction" }
    var scopedProject: String? {
        guard let body else { return nil }
        switch (path, kind) {
        case ("/api/command", "set_run_controls"), ("/api/command", "set_delivery_repository"), ("/api/command", "set_starting_branch"): return body["project_id"].text
        case ("/api/knowledge/command", "mutate"), ("/api/command", "set_task_knowledge"),
             ("/api/command", "prepare_next_run_knowledge"):
            return body["request"]["project_id"].text
        default:
            return changesLessons || path == "/api/knowledge/command" ? body["project_id"].text : nil
        }
    }

    var kind: String { body?["kind"].text ?? "" }
    var isPermissionDecision: Bool { path == "/api/command" && kind == "decide_permission" }
    var planCommand: J? {
        guard path == "/api/operation", kind == "workflow", let command = body?["command"],
              command["kind"].oneOf("save_chat_plan", "approve_chat_plan", "create_chat_drafts") else { return nil }
        return command
    }

    fileprivate var decidesPlan: Bool {
        planCommand?["kind"].oneOf("approve_chat_plan", "create_chat_drafts") == true
    }

    fileprivate func decisionPin(_ status: J) -> Data? {
        let review = status["review"], plan = review["plan"]
        guard decidesPlan, let command = planCommand, review["head"] == command["head"],
              let version = command["head"]["version"].number,
              status.matchesPlanRead(["thread": command["thread"], "lookup": ["kind": "review", "version": .int(version)]])
        else { return nil }
        if command["kind"] == "approve_chat_plan" { return Self.reviewDigest([command, plan]) }

        // On receipt readback, links first created by this version were shown as new.
        var mapping = [J]()
        for item in plan.selectedPlanItems {
            let link = status.planItem(item["id"])["link"]
            var previous: J = .null
            if !link.isNull {
                guard let origin = link["origin_version"].number, origin <= version else { return nil }
                if origin < version { previous = link["idea_id"] }
            }
            mapping.append(["item_id": item["id"], "idea_id": previous])
        }
        return Self.reviewDigest([command, plan, .array(mapping)])
    }

    static func samePlan(_ a: J, _ b: J) -> Bool {
        guard let digest = reviewDigest([a]) else { return false }
        return reviewDigest([b]) == digest
    }

    func matchesPlanReceipt(_ result: J) -> Bool {
        guard let command = body?["command"], result.fields.count == 6, commandMatches(command, result) else { return false }
        if command["kind"] == "delete_idea" { return result["detail"] == [:] }
        if command["kind"] == "save_ideas" {
            return result["detail"].fields.count == 1 && result["detail"]["ideas"].items.first?.fields.count == 2
        }
        return true
    }
    fileprivate var setsRepository: Bool { path == "/api/command" && kind == "set_delivery_repository" }
    fileprivate var setsStartingBranch: Bool { path == "/api/command" && kind == "set_starting_branch" }

    fileprivate var creationCommand: J? {
        if let command = ticketCommand, command["kind"] == "create_task" { return command }
        if let command = ideaCommand, command["kind"].oneOf("convert_idea", "convert_chat_idea") { return command }
        return nil
    }

    fileprivate var branchChoice: J? {
        if setsStartingBranch { return body?["branch"] }
        return creationCommand?.fields["starting_branch"]
    }
    fileprivate var stopsExactProcess: Bool {
        path == "/api/command" && body?["kind"].oneOf("retry_graceful_stop", "force_stop_exact_process") == true
    }
    var startAction: TaskStartAction? {
        path == "/api/command" ? TaskStartAction(rawValue: kind) : nil
    }

    fileprivate var queuesTask: Bool {
        path == "/api/command" && (kind == "make_ready" || (kind == "create_task" && body?["ready"].flag == true))
    }

    fileprivate var draftIntake: Bool {
        path == "/api/command" && body?["kind"].oneOf("create_draft_from_recipe", "upsert_recipe_schedule",
                                                    "resume_recipe_schedule") == true
    }
    // Allow the bounded version, account and usage checks to finish in sequence.
    var commandTimeout: TimeInterval {
        if path == "/api/workspace/cleanup-preview" { return 120 }
        // Confirmation rechecks the files before removing the reviewed copies.
        if cleansWorkspace { return 300 }
        if isDelivery { return body?["action"] == "cancel" ? 30 : 1200 }
        if isTargetReview { return body?["decision"]["action"] == "stop" ? 30 : 1200 }
        if path == "/api/delivery/preview", body?["live"] == true { return 600 }
        // A cold preview also verifies the installed packages and runs local
        // policy checks. Mixed team reviews inspect each CLI in sequence.
        if kind == "provider_validation_preview" {
            let tools = Set((body?["selections"].items ?? []).map { $0["provider"].text })
            return tools.count > 1 ? 150 : 90
        }
        if localCheck || path == "/api/providers/agy/installation" || path == "/api/providers/agy/models" ||
            path == "/api/compatibility/refresh" { return 40 }
        return 15
    }
    var operationID: String {
        guard let body else { return "" }
        switch (path, kind) {
        case ("/api/operation", "workflow"): return body["command"]["operation_id"].text
        case ("/api/knowledge/command", "mutate"), ("/api/command", "prepare_next_run_knowledge"):
            return body["request"]["operation_id"].text
        default: return body["operation_id"].text
        }
    }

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
        if path == "/api/history/restarts" { return body.restartHistoryScope != nil }
        if path == "/api/restart/receipt" {
            return body.validRestartSelection && body.validRestartCursor &&
                Set(body.fields.keys).isSubset(of: ["operation_id", "session_ids", "reviews", "cursor"])
        }
        if path == "/api/history/evidence" {
            guard body.fields.count == 6, body["project_id"].boundedIdentifier,
                  body["revision"].present, body.fields["cursor"] != nil,
                  body["cursor"].isNull || (body["cursor"].present && body["cursor"].text.utf8.count <= 8192)
            else { return false }
            if body["kind"] == "verification" {
                return body.fields["task_id"] == J.null && body.fields["attempt_id"] == J.null
            }
            return body["kind"].oneOf("active", "completed") && body["task_id"].boundedIdentifier
                && body["attempt_id"].boundedIdentifier
        }
        if path == "/api/chat/read" { return body.validChatRead }
        if path == "/api/chat-plan/status" { return body.validPlanQuery }
        if path == Self.chatCloseReceiptPath { return kind == "close" && body.validChatCommand }
        if path == "/api/delivery/repositories" { return body.fields.count == 1 && body["project_id"].deliveryIdentifier }
        if path == "/api/delivery/preview" { return body.validDeliveryQuery }
        if path == "/api/delivery/target" { return body.validTargetReviewQuery }
        if path == "/api/workspace/cleanup-preview" {
            return body.fields.count == 2 && body["task_id"].boundedIdentifier && (body["expected_version"].number ?? 0) > 0
        }
        if path == "/api/workspace/preview" { return body.validWorkspaceQuery }
        if path == "/api/workspace/rounds" { return body.validRoundsQuery }
        if path == "/api/workspace/branches" { return body.fields.count == 1 && body["project_id"].boundedIdentifier }
        if path == Self.chatReviewPath { return body.validChatReviewQuery }
        if path == "/api/chat/limits" {
            return body.fields.count == 4 && body.chatLimitsValid && (body["expected_version"].number ?? -1) >= 0
        }
        if path == "/api/task-reports/read" { return true }
        if path == BoardBaseline.path { return body.validBoardQuery }
        if ["/api/permission-coverage", "/api/ledger/read", "/api/ledger/lessons",
            "/api/knowledge/read", "/api/knowledge/preview", "/api/snapshot-diff",
            "/api/accepted-patch", "/api/accepted-files", "/api/project-inspection"].contains(path) { return true }
        guard path == "/api/operation" else { return false }
        return body["kind"].oneOf("legacy_preview", "snapshot_verify", "transcript", "history_page", "history_export_text",
                                  "history_pane_views", "provider_validation_preview", "provider_validation_inspect")
    }

    func validateMutation() throws {
        if isCompatibilityChange { return }
        guard let body, !kind.isEmpty || path == "/api/ledger/memory", !isRead, !body.containsCredentials,
              kind != "checkout_delivery", kind != "record_integration", kind != "pull_request" || isDelivery,
              kind != "set_delivery_repository" || setsRepository,
              kind != "target_review" || isTargetReview,
              !body["command"]["kind"].oneOf("checkout_delivery", "pull_request", "set_delivery_repository", "record_integration", "target_review"),
              (!operationID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && operationID.utf8.count <= 128)
                || (path == "/api/operation" && body["kind"].oneOf("provider_validation_cancel", "snapshot_freeze"))
        else { throw DesktopError.unsupported }
        let input = kind == "workflow" ? body["command"] : body
        guard input["selection"].fields["starting_branch"] == nil, input["selection"].fields["allow_commit_hooks"] == nil,
              body.fields["edits"] == nil || approvesWorkspace, body["command"].fields["edits"] == nil,
              body.fields["allow_input"] == nil || isDelivery, body["command"].fields["allow_input"] == nil,
              body.fields["allow_commit_hooks"] == nil || approvesWorkspace,
              body["command"].fields["allow_commit_hooks"] == nil,
              !body["kind"].oneOf("set_capacity", "set_provider_capacity") || setsCapacity,
              !body["command"]["kind"].oneOf("set_capacity", "set_provider_capacity"),
              kind != "cleanup_workspace" || cleansWorkspace, body["command"]["kind"] != "cleanup_workspace",
              kind != "resume_review_commit" || resumesReviewCommit,
              body["command"]["kind"] != "resume_review_commit",
              body.fields["starting_branch"] == nil || (path == "/api/command" && (kind == "create_task" || approvesWorkspace)),
              body["command"].fields["starting_branch"] == nil || (kind == "workflow" && creationCommand != nil),
              kind != "set_starting_branch" || setsStartingBranch,
              body["command"]["kind"] != "set_starting_branch" else { throw DesktopError.invalid }
        if let command = creationCommand, let branch = command.fields["starting_branch"] {
            guard branch.validStartingBranch, command["operation_id"].boundedIdentifier else { throw DesktopError.invalid }
            if command["kind"] == "create_task" {
                guard command["project_id"].boundedIdentifier, command["title"].present,
                      command["priority"].number != nil, command.hasValidDraftContent
                else { throw DesktopError.invalid }
                if kind == "workflow" {
                    guard body.fields.count == 2, command.fields.count == 9, let selection = command.fields["selection"],
                          selection.validIdeaSelection, selection["workspace_mode"] != "main_checkout"
                    else { throw DesktopError.invalid }
                } else {
                    guard command.fields.count == 10, command["ready"].isBool, case .object(let roles) = command["role_overrides"],
                          roles["starting_branch"] == nil, roles.values.allSatisfy({ $0.fields["starting_branch"] == nil })
                    else { throw DesktopError.invalid }
                }
            }
        }
        if kind == "snapshot_freeze" {
            guard path == "/api/operation", body.validCheckpointRequest else { throw DesktopError.invalid }
            return
        }
        switch path {
        case "/api/chat/command":
            guard body.validChatCommand else { throw DesktopError.invalid }
        case "/api/command":
            if authorizesTaskAccess {
                guard body["task_id"].boundedIdentifier, body["operation_id"].boundedIdentifier,
                      body["expected_version"].nonnegative, body["scope_hash"].isDigest else { throw DesktopError.invalid }
                if kind == "authorize_task_access_choices" {
                    guard body.fields.count == 7, body["starting_commit"].present,
                          let choices = TaskChoices(body["choices"]), choices.needsReview, choices.allowed(single: false)
                    else { throw DesktopError.invalid }
                } else if body.fields.count != 5 { throw DesktopError.invalid }
                return
            }
            if isPermissionDecision {
                let rule = body["decision"] == "always_approve"
                guard body.fields.count == (rule ? 7 : 6), body["operation_id"].boundedIdentifier,
                      body["request_id"].boundedIdentifier, body["expected_revision"].nonnegative,
                      body["expected_revision"].number != Int64.max, body["reason"].isString,
                      rule ? body["lifetime"].oneOf("session", "project") : body["decision"].oneOf("approve_once", "deny")
                else { throw DesktopError.invalid }
                return
            }
            if setsRepository {
                guard body.fields.count == 5, body["operation_id"].deliveryUUID, body["project_id"].deliveryIdentifier,
                      let version = body["expected_version"].number, version >= 0, version < Int64.max,
                      body["repository"].validRepository else { throw DesktopError.invalid }
                return
            }
            if setsStartingBranch {
                guard body.fields.count == 5, body["operation_id"].boundedIdentifier, body["project_id"].boundedIdentifier,
                      let version = body["expected_version"].number, version >= 0, version < Int64.max,
                      body["branch"].validStartingBranch else { throw DesktopError.invalid }
                return
            }
            if approvesWorkspace {
                let hooks = body.fields["allow_commit_hooks"]
                guard hooks == nil || (hooks == true && body["starting_branch"].validStartingBranch),
                      body.fields.count == (body.fields["starting_branch"] == nil ? 7 : 8) +
                        (hooks == nil ? 0 : 1) + (body.fields["edits"] == nil ? 0 : 1),
                      body["operation_id"].boundedIdentifier, body["task_id"].boundedIdentifier,
                      body["review_key"].validWorkspaceKey, body.workspaceQuery.validWorkspaceQuery else { throw DesktopError.invalid }
                return
            }
            if setsCapacity {
                guard body.validCapacityCommand else { throw DesktopError.invalid }
                return
            }
            if cleansWorkspace {
                guard body.validCleanupCommand else { throw DesktopError.invalid }
                return
            }
            if resumesReviewCommit {
                guard body.validReviewCommitCommand else { throw DesktopError.invalid }
                return
            }
            guard !body["kind"].oneOf("authorize_recipe_schedule_execution", "save_ideas", "delete_idea", "convert_idea",
                                      "save_chat_plan", "approve_chat_plan", "create_chat_drafts", "convert_chat_idea",
                                      "open", "close", "pause", "resume", "delete_recording", "limits",
                                      "attach", "input", "message", "resize", "detach")
            else { throw DesktopError.unsupported }
            if endsTask || redirectsDependency {
                guard body.fields.count == 6, body["operation_id"].boundedIdentifier, body["task_id"].boundedIdentifier,
                      let version = body["expected_version"].number, version > 0, version < Int64.max else {
                    throw DesktopError.invalid
                }
                if redirectsDependency {
                    guard body["from_task_id"].boundedIdentifier, body["to_task_id"].boundedIdentifier,
                          Set([body["task_id"].text, body["from_task_id"].text, body["to_task_id"].text]).count == 3
                    else { throw DesktopError.invalid }
                } else {
                    guard body["review_key"].present, body["review_key"].text.utf8.count <= 256,
                          kind == "end_task" ? EndChoice(rawValue: body["choice"].text) != nil : body["end_id"].boundedIdentifier
                    else { throw DesktopError.invalid }
                }
            }
            if kind == "create_draft_from_recipe" {
                guard body.fields.count == 6, body.has("project_id", "recipe_id", "recipe_revision_id"),
                      (body["expected_recipe_version"].number ?? 0) > 0 else { throw DesktopError.invalid }
            }
            if kind == "upsert_recipe_schedule" {
                guard body.fields.count == 9, body["cadence"].oneOf("daily", "weekly"),
                      body.has("name", "project_id", "recipe_revision_id", "anchor_utc"),
                      body.fields["schedule_id"] != nil, body.fields["expected_version"] != nil,
                      (body["schedule_id"].isNull && body["expected_version"].isNull) ||
                        (body["schedule_id"].boundedIdentifier && (body["expected_version"].number ?? 0) > 0)
                else { throw DesktopError.invalid }
            }
            if kind == "resume_recipe_schedule" {
                guard body.fields.count == 5, body.has("schedule_id", "project_id"), (body["expected_version"].number ?? 0) > 0
                else { throw DesktopError.invalid }
            }
            if startAction != nil {
                guard body.fields.count == 4, body["operation_id"].boundedIdentifier,
                      body["task_id"].boundedIdentifier, let version = body["expected_version"].number,
                      version > 0, version < Int64.max else { throw DesktopError.invalid }
            }
            if localCheck {
                if body["action"] == "check_setup_locally" {
                    guard body.fields.count == 5, body["setup_operation_id"].present, body["proposal_hash"].isDigest
                    else { throw DesktopError.invalid }
                } else {
                    let scoped = body.fields["task_id"] != nil
                    guard body.fields.count == (scoped ? 8 : 6), body["project_id"].present,
                          body["expected_version"].nonnegative, setupRoles.contains(body["role"].text),
                          scoped == (body.fields["settings_revision"] != nil),
                          !scoped || (body["task_id"].present && (body["settings_revision"].number ?? 0) > 0)
                    else { throw DesktopError.invalid }
                }
            }
            if kind == "replace_reviewer" {
                guard ReviewReplacement.validCommand(body) else { throw DesktopError.invalid }
            } else if kind == "progression", body["action"] == "replace_reviewer" {
                throw DesktopError.unsupported
            }
            if kind == "set_run_controls" {
                guard body["project_id"].present, body["expected_version"].nonnegative,
                      body["reset"].isBool, let limits = QueueLimits(body),
                      limits.enabled || !(limits.paused || limits.holdChecks || body["reset"].flag)
                else { throw DesktopError.invalid }
            }
        case "/api/delivery/command":
            guard isTargetReview ? body.validTargetReviewCommand : body.validDeliveryCommand else { throw DesktopError.invalid }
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
            guard !body["command"]["kind"].oneOf("replace_reviewer", "start_task", "withdraw_start",
                                                "end_task", "retry_end_task", "redirect_dependency", "approve_workspace_setup",
                                                "open", "close", "pause", "resume", "delete_recording", "limits",
                                                "attach", "input", "message", "resize", "detach",
                                                "authorize_recipe_schedule_execution", "resume_recipe_schedule",
                                                "upsert_recipe_schedule", "create_draft_from_recipe")
            else { throw DesktopError.unsupported }
            if body["command"]["kind"].oneOf("save_ideas", "convert_idea", "convert_chat_idea", "delete_idea") && !validIdeaCommand {
                throw DesktopError.invalid
            }
            if body["command"]["kind"].oneOf("save_chat_plan", "approve_chat_plan", "create_chat_drafts") {
                guard body.fields.count == 2, planCommand?.validPlanCommand == true else { throw DesktopError.invalid }
            }
            if let command = writerActivation {
                guard body.fields.count == 2, command.fields.count == 6,
                      command.has("project_id", "operation_id", "admission_id", "probe_task_id", "attempt_id")
                else { throw DesktopError.invalid }
            }
            if localCheck {
                let command = body["command"]
                guard body.fields.count == 2, command.fields.count == 4,
                      command.has("project_id", "admission_id", "operation_id") else { throw DesktopError.invalid }
            }
            switch kind {
            case "restart_resume":
                guard body.fields.count == 4, body.validRestartSelection else { throw DesktopError.invalid }
            case "role_resume", "cmux_view":
                guard body.has("session_id", "expected_epoch") else { throw DesktopError.stale }
            case "check_run":
                guard body.has("attempt_id", "check_id", "expected_candidate_hash"),
                      body["suite_name"].isNull else { throw DesktopError.stale }
                if body.fields["prior_run_id"] != nil || body.fields["selected_revision"] != nil {
                    guard body["prior_run_id"].isString, body["prior_run_id"].boundedIdentifier,
                          (body["selected_revision"].number ?? 0) > 0,
                          body["expected_candidate_hash"].isDigest else { throw DesktopError.stale }
                }
            case "switch_role_request":
                guard body["operation_id"].boundedIdentifier else { throw DesktopError.invalid }
            case "workflow", "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume",
                 "cmux_set_keyboard_control", "cmux_discard_unknown", "legacy_import",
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
        if let body, ["/api/ledger/lessons", "/api/ledger/memory", BoardBaseline.path].contains(path) {
            guard try encoder.encode(body).count <= 32 * 1024 else { throw DesktopError.tooLarge }
            if path == "/api/ledger/lessons", !body.validLessonQuery { throw DesktopError.invalid }
        }
        let data = try encoder.encode(envelope)
        // Reserve space for the CLI's control envelope.
        guard data.count <= 1024 * 1024 - 4096 else { throw DesktopError.tooLarge }
        return data
    }
}

extension DesktopRequest {
    fileprivate var isRestartRead: Bool { path == "/api/history/restarts" || path == "/api/restart/receipt" }
    var isRestartResume: Bool { path == "/api/operation" && kind == "restart_resume" }

    // Pin once when staging confirmation. A later snapshot can only verify that same selection.
    func reviewedRestart(in snapshot: J, original: J? = nil) throws -> DesktopRequest {
        guard isRestartResume, var command = body, let ids = command["session_ids"].restartIDs, !ids.isEmpty,
              !snapshot["decisions"].items.contains(where: { $0["subject"]["recovery_id"] == "database-restore-hold" })
        else { throw DesktopError.stale }
        let candidates = Dictionary(grouping: snapshot["restart_candidates"].items) { $0["session_id"].text }
        let sessions = Dictionary(grouping: snapshot["active_sessions"].items, by: \.id)
        let tasks = Dictionary(grouping: snapshot["tasks"].items, by: \.id)
        let previous = Dictionary(grouping: original?["active_sessions"].items ?? [], by: \.id)
        let actions = Dictionary(grouping: snapshot["continuation_actions"].items.filter {
            $0["operation"] == "restart_resume" && $0["kind"] == "exact_resume" &&
                $0["owner"] == "human" && $0["enabled"].flag
        }) { $0["binding"]["session_id"].text }
        let reviews = try ids.map { id -> J in
            guard let rows = candidates[id], rows.count == 1, let row = rows.first,
                  row["historical"] == false, row["review_digest"].validWorkspaceKey
            else { throw DesktopError.invalid }
            guard let linked = sessions[id], linked.count == 1, let session = linked.first,
                  let owners = tasks[row["task_id"].text], owners.count == 1, let task = owners.first
            else { throw DesktopError.stale }
            let project = snapshot.row("projects", task["project_id"].text)
            let attempt = task["active_attempt"]
            guard let matches = actions[id], matches.count == 1, let binding = matches.first?["binding"],
                  row["session_id"].sameRestartText(.string(id)), session["id"].sameRestartText(.string(id)),
                  binding["session_id"].sameRestartText(.string(id)), row.has("task_id", "attempt_id"),
                  row["state"].oneOf("parked", "failed") || (ids.count == 1 && row["state"] == "queued_capacity"),
                  row.isOpenRestart(for: task, session: session),
                  session.has("transcript_epoch", "role_generation_id"), session["resume_count"].nonnegative,
                  session["status"] == "exited", session["generation_status"] == "exited",
                  session.fields["validation_cell"] == .null, session["failure_stop_fenced"] == false,
                  session["has_newer_generation"] == 0 || session["has_newer_generation"] == false,
                  session["provider_failure_holds"] == [],
                  task.reviewerResumeLimit(for: session) == nil, project["id"].present,
                  project["version"].nonnegative, task["version"].nonnegative, attempt["selected_checks_revision"].nonnegative,
                  binding.matches(row, "session_id", "task_id", "attempt_id"),
                  binding.matches(session, "role_generation_id"), binding["project_id"] == project["id"],
                  binding["candidate_state"] == row["state"], binding["expected_task_version"] == task["version"],
                  binding["expected_project_version"] == project["version"],
                  binding["settings_revision"] == session["config_revision"], session["config_revision"].nonnegative,
                  binding["selected_checks_revision"] == attempt["selected_checks_revision"],
                  binding["plan_hash"] == attempt["plan_hash"], binding["candidate_hash"] == attempt["candidate_hash"]
            else { throw DesktopError.stale }
            if original != nil {
                guard let prior = previous[id]?.first, session.matches(prior, "transcript_epoch", "role_generation_id", "resume_count")
                else { throw DesktopError.stale }
            }
            return ["session_id": .string(id), "review_digest": row["review_digest"]]
        }
        if let pinned = command.fields["reviews"] {
            guard pinned == .array(reviews) else { throw DesktopError.stale }
        } else {
            guard original == nil else { throw DesktopError.stale }
            command["reviews"] = .array(reviews)
        }
        let request = DesktopRequest(path: path, body: command)
        try request.validateMutation()
        return request
    }
}

private extension J {
    var restartID: Bool { present && text.utf8.count <= 512 && !text.utf8.contains(0) }

    func sameRestartText(_ other: J) -> Bool {
        (isNull && other.isNull) || (isString && other.isString && text.utf8.elementsEqual(other.text.utf8))
    }

    func matchesRestartFilters(_ expected: J) -> Bool {
        fields.count == expected.fields.count && expected.fields.allSatisfy { key, value in
            guard let actual = fields[key] else { return false }
            return value.isString ? actual.sameRestartText(value) : actual == value
        }
    }

    var restartIDs: [String]? {
        guard case .array(let rows) = self, rows.count <= 200, rows.allSatisfy(\.restartID) else { return nil }
        let ids = rows.map(\.text)
        return Set(ids).count == ids.count ? ids : nil
    }

    var validRestartSelection: Bool {
        guard self["operation_id"].restartID, let ids = self["session_ids"].restartIDs, !ids.isEmpty,
              case .array(let reviews) = self["reviews"], reviews.count == ids.count else { return false }
        return zip(ids, reviews).allSatisfy { id, review in
            review.fields.count == 2 && review["session_id"].sameRestartText(.string(id)) &&
                review["review_digest"].validWorkspaceKey
        }
    }

    var validRestartCursor: Bool {
        let cursor = self["cursor"]
        return cursor.isNull || (cursor.present && cursor.text.utf8.count <= 8192)
    }

    var restartHistoryScope: J? {
        guard let revision = Int64(self["revision"].text), revision >= 0, String(revision) == self["revision"].text,
              self["stream"].oneOf("candidates", "refusals"), self["all_projects"].isBool,
              self["all_projects"].flag == self["project_id"].isNull, validRestartCursor,
              self["search"].isString, self["search"].text.utf8.count <= 256, !self["search"].text.utf8.contains(0)
        else { return nil }
        var scope = self
        for key in ["project_id", "task_id", "session_id"] {
            guard self[key].isNull || self[key].restartID else { return nil }
            scope[key] = self[key]
        }
        scope["cursor"] = .null
        return scope.fields.count == 8 ? scope : nil
    }

    // The host uses the same cursor format for both streams and receipt ordinals.
    func restartPosition(boot: J, revision: Int64, filters: J) -> [J]? {
        if isNull { return [] }
        guard let cursor = try? JSONDecoder().decode(J.self, from: Data(text.utf8)),
              cursor.fields.count == 4, cursor["incarnation"].sameRestartText(boot),
              cursor["revision"].number == revision, cursor["filters"].matchesRestartFilters(filters),
              case .array(let last) = cursor["last"], !last.isEmpty, last.allSatisfy(\.present)
        else { return nil }
        return last
    }

    func matchesRestartHistory(_ query: J) -> Bool {
        guard fields.count == 6, let scope = query.restartHistoryScope, self["scope"].matchesRestartFilters(scope),
              let revision = Int64(scope["revision"].text), case .array(let rows) = self["rows"], rows.count <= 40,
              query["cursor"].isNull || !rows.isEmpty,
              let previous = self["cursor"].restartPosition(boot: self["incarnation"], revision: revision, filters: scope),
              let next = self["next_cursor"].restartPosition(boot: self["incarnation"], revision: revision, filters: scope),
              previous.isEmpty || (previous.count == 2 && previous[0].text.utf8.count <= 128 && previous[1].restartID),
              next.isEmpty || (!rows.isEmpty && next.count == 2)
        else { return false }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        guard let bytes = try? encoder.encode(self), bytes.count <= 128 * 1024 else { return false }
        var boundary = previous
        var seen = Set(previous.last.map { [$0.text] } ?? [])
        for row in rows {
            guard row.validRestartHistoryRow(scope), seen.insert(row.id).inserted else { return false }
            let stamp = row["recorded_at"]
            if !boundary.isEmpty {
                let older = stamp.sameRestartText(boundary[0])
                    ? row.id.utf8.lexicographicallyPrecedes(boundary[1].text.utf8)
                    : stamp.text.utf8.lexicographicallyPrecedes(boundary[0].text.utf8)
                guard older else { return false }
            }
            boundary = [stamp, row["id"]]
        }
        return next.isEmpty || (next[0].sameRestartText(boundary[0]) && next[1].sameRestartText(boundary[1]))
    }

    func validRestartHistoryRow(_ scope: J) -> Bool {
        guard fields.count == 13, self["id"].restartID, self["attempt_id"].restartID,
              self["recorded_at"].present, self["recorded_at"].text.utf8.count <= 128,
              self["summary"].present, self["summary"].text.utf8.count <= 256 else { return false }
        for key in ["project_id", "task_id", "session_id"] {
            guard self[key].restartID, scope[key].isNull || self[key].sameRestartText(scope[key]) else { return false }
        }
        for (key, limit) in [("project_name", 256), ("task_title", 512), ("role", 64),
                             ("provider", 64), ("executable_version", 128)] {
            guard self[key].isString, self[key].text.unicodeScalars.count <= limit else { return false }
        }
        if scope["stream"] == "candidates" {
            return self["id"].sameRestartText(self["session_id"]) &&
                self["kind"].oneOf("resumed", "released_fresh_dispatch", "cancelled", "skipped")
        }
        return self["kind"].oneOf("session.resume.rejected", "session.resume.fresh_route.reserved")
    }
}

private extension J {
    func matchesRestartPage(_ query: J) -> Bool {
        let total = query["session_ids"].items.count
        guard fields.count == 9, self["request_hash"].validWorkspaceKey, self["receipt_digest"].validWorkspaceKey,
              self["total"].number == Int64(total), let start = self["start"].number,
              start >= 0, start < Int64(total), start % 40 == 0 else { return false }
        let filters: J = ["operation_id": query["operation_id"], "request_hash": self["request_hash"],
                          "receipt_digest": self["receipt_digest"]]
        let end = min(Int(start) + 40, total)
        guard let previous = self["cursor"].restartPosition(boot: self["incarnation"], revision: 1, filters: filters),
              let next = self["next_cursor"].restartPosition(boot: self["incarnation"], revision: 1, filters: filters)
        else { return false }
        return previous == (start == 0 ? [] : [J.string(String(start))]) &&
            next == (end == total ? [] : [J.string(String(end))]) &&
            self["result"].matchesRestartResult(query, range: Int(start)..<end)
    }

    // Selection order is the receipt order. Queue order is independent and has one-based ordinals.
    func matchesRestartResult(_ request: J, range: Range<Int>? = nil) -> Bool {
        guard request.validRestartSelection, fields.count == 8, self["mode"] == "selected",
              self["operation_id"].sameRestartText(request["operation_id"]),
              let ids = self["selected_ids"].restartIDs, ids.count == request["session_ids"].items.count,
              zip(self["selected_ids"].items, request["session_ids"].items).allSatisfy({ $0.0.sameRestartText($0.1) }),
              let queued = self["queued_ids"].restartIDs, queued.count <= 4,
              let omitted = self["omitted_ids"].restartIDs, self["omitted_count"].number == Int64(omitted.count),
              case .array(let outcomes) = self["outcomes"] else { return false }
        let single = ids.count == 1
        let slice = range ?? ids.indices
        let direct = self["state"].oneOf("admitting", "resumed")
        guard outcomes.count == slice.count, slice.lowerBound >= 0, slice.upperBound <= ids.count else { return false }
        if direct {
            guard single, queued.isEmpty, omitted.isEmpty else { return false }
        } else {
            guard self["state"] == (queued.isEmpty ? "completed" : "queued"),
                  queued.count + omitted.count == ids.count,
                  Set((queued + omitted).map { Data($0.utf8) }) == Set(ids.map { Data($0.utf8) }) else { return false }
        }
        let omittedIDs = Set(omitted)
        let invalidMember = outcomes.first?["invalid_session_id"] ?? .null
        for (index, row) in zip(slice, outcomes) {
            let id = ids[index], state = row["state"]
            let queueIndex = queued.firstIndex(of: id)
            guard row["session_id"].sameRestartText(.string(id)),
                  row.validRestartOutcome(single: single, operationID: request["operation_id"]),
                  direct == state.oneOf("admitting", "resumed"),
                  (queueIndex != nil) == state.oneOf("queued", "queued_capacity"),
                  omittedIDs.contains(id) == (!direct && queueIndex == nil) else { return false }
            if direct && state != self["state"] { return false }
            if state == "admitting" && row["review_digest"] != request["reviews"].items[index]["review_digest"] { return false }
            if state == "queued" {
                guard let queueIndex, row["ordinal"].number == Int64(queueIndex + 1),
                      row["batch_operation_id"].sameRestartText(request["operation_id"]) else { return false }
            }
            if !single {
                guard row["invalid_session_id"].sameRestartText(invalidMember),
                      (row["reason_code"] == "restart.invalid_accounting") == !invalidMember.isNull else { return false }
            }
        }
        if !invalidMember.isNull {
            guard !single, queued.isEmpty, self["selected_ids"].items.contains(where: { $0.sameRestartText(invalidMember) })
            else { return false }
        }
        return true
    }

    var restartAdmissionRefusal: Bool {
        oneOf("restart.fresh_only_role", "restart.replacement_limit_reached",
              "restart.native_binding_unavailable", "restart.native_history_missing",
              "restart.current_capability_missing", "restart.isolated_validation",
              "restart.current_attempt_missing", "restart.current_generation_missing",
              "restart.current_configuration_missing", "restart.project_queue_held",
              "restart.review_delivery_missing", "restart.control_held", "restart.human_hold",
              "restart.explorer_inactive", "restart.trip_not_ready")
    }

    func validRestartOutcome(single: Bool, operationID: J) -> Bool {
        guard self["state"] == "admitting" || self["reason"].present else { return false }
        let delivery = self["delivery"]
        var allowed: Set<String> = ["session_id", "state", "reason"]
        switch self["state"].text {
        case "admitting":
            guard single, fields.count == 4, self["admission_id"].restartID, self["review_digest"].validWorkspaceKey
            else { return false }
            allowed.formUnion(["admission_id", "review_digest"])
        case "queued":
            guard !single, fields.count == 5 else { return false }
            allowed.formUnion(["batch_operation_id", "ordinal"])
        case "omitted":
            if let code = fields["reason_code"] {
                allowed.insert("reason_code")
                if code == "restart.invalid_accounting" {
                    if !single {
                        guard self["invalid_session_id"].restartID else { return false }
                        allowed.insert("invalid_session_id")
                    }
                } else {
                    guard code.oneOf("restart.review_changed", "restart.task_access_changed") ||
                            (!single && code == "restart.explicit_resume_required") || code.restartAdmissionRefusal
                    else { return false }
                }
            } else if let candidate = fields["candidate_state"] {
                guard candidate.oneOf("pending_reconciliation", "blocked", "skipped", "resumed",
                                      "released_fresh_dispatch", "cancelled") || (!single && candidate == "admitting")
                else { return false }
                allowed.insert("candidate_state")
            } else if let batch = fields["batch_operation_id"] {
                guard !single, !batch.sameRestartText(operationID) else { return false }
                allowed.insert("batch_operation_id")
            }
        case "held":
            allowed.insert("reason_code")
            switch self["reason_code"].text {
            case "restart.provider_failure_hold":
                guard self["hold_id"].restartID else { return false }
                allowed.insert("hold_id")
            case "restart.stop_pending": break
            case "restart.workspace_held" where single: break
            default: return false
            }
        case "stale_outcome_ignored":
            guard single, self["admission_id"].restartID else { return false }
            allowed.insert("admission_id")
        case "blocked" where fields["delivery"] == nil:
            // Only a direct refusal before launch can omit delivery and failure accounting.
            guard single, self["prior_reason"].present, self["reason_code"].restartAdmissionRefusal
            else { return false }
            allowed.formUnion(["reason_code", "prior_reason"])
        case "resumed", "queued_capacity", "blocked", "failed":
            guard single, let failures = self["replacement_failures"].number else { return false }
            switch (self["state"].text, delivery.text, fields["admission_id"] != nil) {
            case ("resumed", "running", false), ("queued_capacity", "not_attempted_capacity", false),
                 ("blocked", "uncertain_or_delivered", _), ("blocked", "proven_nondelivery", true):
                guard (0..<3).contains(failures) else { return false }
            case ("blocked", "preflight_failure", false), ("blocked", "proven_nondelivery", false):
                guard failures == 3 else { return false }
            case ("blocked", "proven_nondelivery_or_preflight", true):
                guard (0...3).contains(failures) else { return false }
            case ("failed", "preflight_failure", false), ("failed", "proven_nondelivery", false),
                 ("failed", "proven_nondelivery_or_preflight", true):
                guard (1..<3).contains(failures) else { return false }
            default: return false
            }
            allowed.formUnion(["delivery", "replacement_failures", "admission_id"])
        default: return false
        }
        return fields.allSatisfy { key, value in
            guard allowed.contains(key) else { return false }
            switch key {
            case "ordinal": return value.nonnegative
            case "replacement_failures": return (0...3).contains(value.number ?? -1)
            case "reason", "prior_reason": return value.isString
            default: return value.restartID
            }
        }
    }
}

private extension J {
    var validCompatibilityStatus: Bool {
        return (fields["sequence"] == .null || self["sequence"].nonnegative)
            && ["updated_at", "expires_at", "last_checked_at"].allSatisfy {
                fields[$0] == .null || self[$0].timestampDate != nil
            }
            && self["automatic"].isBool && self["expired"].isBool && nullableStrings("problem")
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

    // Terminal frames use transient attachment state and never enter the mutation journal.
    func chatTerminal(_ frame: J) async throws {
        guard frame.validChatTerminal else { throw DesktopError.invalid }
        let request = DesktopRequest(path: "/api/chat/terminal", body: frame)
        let input = try request.encoded(for: identity)
        try Task.checkCancellation()
        let output = try await exchange(input, request.commandTimeout)
        try Task.checkCancellation()
        _ = try decode(output, for: request)
    }

    func read(_ path: String, body: J? = nil) async throws -> J {
        let request = DesktopRequest(path: path, body: body)
        guard request.isRead else { throw DesktopError.unsupported }
        return try await send(request)
    }

    func restartReceipt(_ saved: SavedMutation) async throws -> J {
        guard saved.identity.instanceKey.utf8.elementsEqual(identity.instanceKey.utf8) else { throw DesktopError.changed }
        let request = try saved.restartRequest()
        guard let command = request.body else { throw DesktopError.storage }
        var query: J = ["operation_id": command["operation_id"], "session_ids": command["session_ids"],
                        "reviews": command["reviews"], "cursor": .null]
        var outcomes = [J]()
        var header: J?
        var receipt: J = .null
        repeat {
            try Task.checkCancellation()
            let page = try await read("/api/restart/receipt", body: query)
            try Task.checkCancellation()
            var result = page["result"]
            let rows = result["outcomes"].items
            result["outcomes"] = []
            // The host hashes the ordered request and the complete result separately.
            // Neither hash is the local journal's SHA of the desktop envelope.
            let current: J = ["request_hash": page["request_hash"], "receipt_digest": page["receipt_digest"],
                              "result": result]
            guard page["start"].number == Int64(outcomes.count), header == nil || header == current,
                  !rows.isEmpty, outcomes.count + rows.count <= command["session_ids"].items.count
            else { throw DesktopError.uncertain }
            header = current
            receipt = result
            outcomes += rows
            query["cursor"] = page["next_cursor"]
        } while !query["cursor"].isNull
        receipt["outcomes"] = .array(outcomes)
        guard receipt.matchesRestartResult(command) else { throw DesktopError.uncertain }
        try Task.checkCancellation()
        return receipt
    }

    func readPlan(_ thread: J, lookup: J) async throws -> J {
        try await read("/api/chat-plan/status", body: ["thread": thread, "lookup": lookup])
    }

    fileprivate func checkPlan(_ saved: SavedMutation, snapshot: J) async throws {
        guard let thread = saved.planThread, let request = saved.request else { return }
        guard identity == saved.identity, snapshot.planSupported, saved.ticketRetryBlock(in: snapshot) == nil,
              !WorkspaceIndex(snapshot).restoreHeld else { throw DesktopError.stale }
        if let command = request.planCommand {
            let status = try await readPlan(thread, lookup: ["kind": "review"])
            let saving = command["kind"] == "save_chat_plan", review = status["review"]
            let plan = saving ? command["plan"] : review["plan"]
            guard status.planLinksMatch(snapshot), status["project"]["eligible"].flag,
                  plan.matches(status["project"], "project_version", "repository_digest"),
                  status["head"] == (saving ? plan["expected_head"] : command["head"]),
                  status.selectionIssue(plan) == nil, saving ? status.briefIssue(plan) == nil : status.savedReportIssue == nil,
                  saving || (saved.matchesReviewedPlan(status) && review["creation_id"].isNull &&
                    (command["kind"] == "approve_chat_plan") == review["approval_id"].isNull)
            else { throw DesktopError.stale }
        } else if let command = request.ideaCommand {
            let id = command["ideas"].items.first?["id"] ?? command["idea_id"]
            let origin = snapshot.planOrigin(idea: id.text)
            let status = try await readPlan(thread, lookup: ["kind": "idea", "idea_id": id])
            let row = status.planItem(saved.planSource["item_id"])
            guard origin["source"] == saved.planSource, status.matchesOrigin(origin), status.planLinksMatch(snapshot),
                  row["state"] == "editable",
                  row["link"]["idea_version"] == snapshot.ideaRow(id.text)["version"] else { throw DesktopError.stale }
            if command["kind"] == "convert_chat_idea" {
                guard !row["blocked"].flag, row["prerequisite"] == command["prerequisite"],
                      status["project"]["project_version"] == command["project_version"],
                      status["project"]["repository_digest"] == status["review"]["plan"]["repository_digest"]
                else { throw DesktopError.stale }
            }
        }
    }

    fileprivate func planReceipt(_ saved: SavedMutation, inspecting: Bool = false) async throws -> J? {
        guard let thread = saved.planThread, identity.instanceKey == saved.identity.instanceKey,
              inspecting || identity == saved.identity, let request = saved.request,
              let command = request.body?["command"], command["operation_id"].text == saved.operationID
        else { throw DesktopError.stale }
        let outcome = try await readPlan(thread, lookup: ["kind": "operation", "command": command])
        let receipt = outcome["receipt"]
        if receipt.isNull { return nil }
        let version = request.planCommand == nil ? saved.planSource["head"]["version"] : receipt["version"]
        var status = try await readPlan(thread, lookup: ["kind": "review", "version": version])
        // The receipt is immutable. Its ordered links must still agree, even if the Ideas have since been spent.
        guard status["items"] == outcome["items"], status["head"] == outcome["head"], status["project"] == outcome["project"],
              !saved.hasDecisionPin || saved.matchesReviewedPlan(status),
              status.confirmsPlanReceipt(receipt, command: command, source: saved.planSource)
        else { throw DesktopError.uncertain }
        status["receipt"] = receipt
        return status
    }

    func recheckStartingBranch(_ request: DesktopRequest, projectID: String) async throws {
        guard let branch = request.branchChoice ?? (request.approvesWorkspace ? request.body?["starting_branch"] : nil)
        else { return }
        let list = try await read("/api/workspace/branches", body: ["project_id": .string(projectID)])
        guard list.offersBranch(branch), !request.setsStartingBranch || list["version"] == request.body?["expected_version"]
        else { throw DesktopError.stale }
    }

    func send(_ request: DesktopRequest) async throws -> J {
        guard !request.isTargetReview else { throw DesktopError.unsupported }
        return try await sendReviewed(request)
    }

    fileprivate func sendReviewed(_ request: DesktopRequest) async throws -> J {
        if !request.isRead {
            try request.validateMutation()
            guard !request.needsWorkspaceSelection else { throw DesktopError.stale }
        }
        let input = try request.encoded(for: identity)
        try Task.checkCancellation()
        let output = try await exchange(input, request.commandTimeout)
        try Task.checkCancellation()
        return try decode(output, for: request)
    }

    private func planRefusal(_ body: J) -> String? {
        let reason = body["error"].text
        guard body["error"].present, reason.utf8.count <= 512, reason.rangeOfCharacter(from: .controlCharacters) == nil,
              !sensitivePermissionText(reason) else { return nil }
        return reason
    }

    func decode(_ data: Data, for request: DesktopRequest) throws -> J {
        let limit = request.path == BoardBaseline.path ? BoardBaseline.responseLimit : Self.responseLimit
        guard data.count <= limit + (data.last == 10 ? 1 : 0) else { throw DesktopError.tooLarge }
        guard let envelope = try? JSONDecoder().decode(J.self, from: data),
              let status = envelope["status"].number, (100...599).contains(status),
              let body = envelope.fields["body"] else { throw DesktopError.invalid }
        guard envelope["instance_key"].text == identity.instanceKey, !identity.instanceKey.isEmpty,
              envelope["incarnation"].text == identity.incarnation, !identity.incarnation.isEmpty else {
            throw DesktopError.changed
        }
        if request.isPermissionDecision {
            guard envelope.fields.count == 4, DesktopRequest.targetReviewIntegers(data),
                  envelope["instance_key"].matchesIdentifier(.string(identity.instanceKey)),
                  envelope["incarnation"].matchesIdentifier(.string(identity.incarnation)) else { throw DesktopError.uncertain }
            if status != 200 {
                let refusal = status == 409 && body.fields.count == 3 && body["outcome_unknown"] == false &&
                    body["operation_id"].matchesIdentifier(.string(request.operationID))
                guard body["error"].present, refusal || (status == 422 && body.fields.count == 1)
                else { throw DesktopError.uncertain }
                throw DesktopError.refused(terminal: false)
            }
        }
        if request.isRestartRead || request.isRestartResume {
            guard envelope.fields.count == 4, DesktopRequest.targetReviewIntegers(data),
                  request.isRead || request.isRestartResume,
                  envelope["instance_key"].text.utf8.elementsEqual(identity.instanceKey.utf8),
                  envelope["incarnation"].text.utf8.elementsEqual(identity.incarnation.utf8)
            else { throw DesktopError.invalid }
            if status == 200 && request.isRestartRead {
                guard body["instance_key"].sameRestartText(envelope["instance_key"]),
                      body["incarnation"].sameRestartText(envelope["incarnation"]) else { throw DesktopError.changed }
            }
        }
        if request.path == "/api/chat/terminal" {
            guard status == 200, let frame = request.body, frame.validChatTerminal, body.fields.count == 5,
                  body.matches(frame, "kind", "chat_id", "epoch", "binding", "sequence") else { throw DesktopError.uncertain }
            return body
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
                if (request.path == "/api/ledger/lessons" || request.isRestartRead), status == 409 { throw DesktopError.stale }
                if request.path == "/api/chat-plan/status", request.body?["lookup"]["kind"] == "inputs",
                   let reason = planRefusal(body) {
                    throw DesktopError.chatRefused("Couldn’t read these inputs. \(reason)", terminal: false)
                }
                if status == 409, ["/api/knowledge/read", "/api/knowledge/preview"].contains(request.path),
                   let reason = planRefusal(body) {
                    throw DesktopError.chatRefused(reason, terminal: false)
                }
                throw DesktopError.refused(terminal: false)
            }
            if request.isRestartResume {
                if status == 404 || status == 422 || !body["protocol_error"].isNull { throw DesktopError.unsupported }
                throw DesktopError.uncertain
            }
            let id = body["operation_id"]
            let exact = id.present && id.text == request.operationID
            // An ID alone cannot distinguish a refusal from a collision with another decision.
            if request.isTargetReview { throw DesktopError.uncertain }
            if request.setsCapacity || request.cleansWorkspace || request.approvesWorkspace || request.resumesReviewCommit ||
                request.isDelivery || request.setsRepository || request.branchChoice != nil {
                guard id.matchesIdentifier(.string(request.operationID)), body["error"].present,
                      body["outcome_unknown"] == false,
                      body.fields["terminal_refusal"] == nil || body["terminal_refusal"].isBool else { throw DesktopError.uncertain }
                throw DesktopError.refused(terminal: body["terminal_refusal"].flag)
            }
            let preflight = [400, 401, 403, 413, 415, 422].contains(status) && body.fields["operation_id"] == nil
            if request.path == "/api/ledger/memory" {
                if status == 409, !body["protocol_error"].isNull, body.fields["operation_id"] == nil,
                   body.fields["outcome_unknown"] == nil {
                    throw DesktopError.unsupported
                }
                guard preflight || (status == 409 && exact) else { throw DesktopError.uncertain }
            }
            let knowledge = request.path == "/api/knowledge/command" && status == 409 && body.fields["operation_id"] == nil
            guard body["error"].present,
                  ((body["outcome_unknown"] == false && (exact || knowledge))
                   || (preflight && (body.fields["outcome_unknown"] == nil || body["outcome_unknown"] == false)))
            else { throw DesktopError.uncertain }
            let terminal = exact && body["terminal_refusal"].flag
            if request.kind == "check_run", terminal {
                try explainMissingExecutable(body["error"])
            }
            if request.localCheck || request.startAction != nil || request.ideaCommand != nil || request.chatCommand, exact {
                let reason = body["error"].text
                if reason.utf8.count <= 512, reason.rangeOfCharacter(from: .controlCharacters) == nil,
                   !sensitivePermissionText(reason) {
                    if request.chatCommand {
                        throw DesktopError.chatRefused("Chat request refused. \(reason) Refresh and review Chat.", terminal: terminal)
                    }
                    if request.ideaCommand != nil {
                        throw DesktopError.ideaRefused("Couldn’t apply this change. \(reason) Review Ideas before trying again.", terminal: terminal)
                    }
                    if let action = request.startAction {
                        let title = action == .start ? "Start refused." : "Couldn’t withdraw Start."
                        throw DesktopError.startRefused("\(title) \(reason) Refresh and review this task.", terminal: terminal)
                    }
                    throw DesktopError.localCheckRefused("Local check stopped. \(reason) Review AI tools and Project setup.", terminal: terminal)
                }
            }
            if exact, request.planCommand != nil, let reason = planRefusal(body) {
                throw DesktopError.chatRefused("The service refused this plan change. \(reason)", terminal: terminal)
            }
            throw DesktopError.refused(terminal: terminal)
        }
        if request.path == "/api/delivery/target" || request.path == BoardBaseline.path || request.isTargetReview ||
            request.path == DesktopRequest.chatReviewPath {
            guard envelope.fields.count == 4, DesktopRequest.targetReviewIntegers(data) else {
                throw request.isRead ? DesktopError.invalid : DesktopError.uncertain
            }
        }
        if request.path == BoardBaseline.path {
            guard envelope["instance_key"].text.utf8.elementsEqual(identity.instanceKey.utf8),
                  envelope["incarnation"].text.utf8.elementsEqual(identity.incarnation.utf8) else { throw DesktopError.changed }
        }
        if request.isRead {
            let value = request.path == "/api/operation" ? body["result"] : body
            guard body.fields["error"] == nil, !value.isNull, value.isArray || !value.fields.isEmpty,
                  request.readMatches(value) else { throw DesktopError.invalid }
            if request.path == "/api/state" {
                var resolved = try body.resolvingVerification()
                try resolved.validateSnapshot(identity)
                resolved.checkPermissionNumbers(data)
                // Preserve ordinary Chat on a bad extension, but never interpret malformed links as an older host.
                if !resolved.validPlanOrigins { resolved["chat_plan_origins"] = .null }
                return resolved
            }
        } else {
            try request.validateReceipt(body)
        }
        return body
    }
}

extension J {
    func resolvingVerification() throws -> J {
        let projects = Set(self["projects"].items.map(\.id))
        let paired = fields["runtime_admissions"] != nil
        var table = [String: J]()
        if paired {
            guard case .array(let rows) = self["runtime_admissions"] else { throw DesktopError.invalid }
            for row in rows {
                guard projects.contains(row["project_id"].text), row.validVerification, table[row.id] == nil
                else { throw DesktopError.invalid }
                table[row.id] = row
            }
        }
        guard case .array(let setups) = self["trip_setups"] else { throw DesktopError.invalid }
        var used = Set<String>()
        var unique = Set<String>()
        let resolved = try setups.map { original -> J in
            let project = original["project_id"]
            guard projects.contains(project.text), original["setup_operation_id"].present,
                  unique.insert(original["setup_operation_id"].text).inserted else { throw DesktopError.invalid }
            var seen = Set<String>()
            if !paired {
                guard original.fields["runtime_admission_ids"] == nil, original.fields["reuse_hints"] == nil,
                      case .array(let rows) = original["runtime_admissions"], rows.allSatisfy({
                          $0["project_id"] == project && $0.validVerification && seen.insert($0.id).inserted
                      }) else { throw DesktopError.invalid }
                return original
            }
            guard original.fields["runtime_admissions"] == nil,
                  case .array(let ids) = original["runtime_admission_ids"],
                  case .array(let hints) = original["reuse_hints"] else { throw DesktopError.invalid }
            var setup = original
            var rows = try ids.map { key -> J in
                guard let row = table[key.text], row["project_id"] == project, seen.insert(key.text).inserted,
                      row["probes"].items.allSatisfy({ $0.fields["carried_to"] == nil })
                else { throw DesktopError.invalid }
                used.insert(key.text)
                return row
            }
            for entry in hints {
                let hint = entry["carried_to"]
                guard hint["setup_operation_id"] == setup["setup_operation_id"],
                      hint.has("revision", "configuration_hash", "profile_hash"),
                      let index = rows.firstIndex(where: { $0.id == entry.id }), rows[index]["task_id"].isNull
                else { throw DesktopError.invalid }
                var probes = rows[index]["probes"].items
                guard let role = probes.firstIndex(where: { $0["role"] == entry["role"] }),
                      probes[role]["state"] == "published", probes[role]["verified_origin"] == true,
                      probes[role].fields["carried_to"] == nil else { throw DesktopError.invalid }
                probes[role]["carried_to"] = hint
                rows[index]["probes"] = .array(probes)
            }
            setup["runtime_admissions"] = .array(rows)
            return setup
        }
        guard used.count == table.count else { throw DesktopError.invalid }
        var snapshot = self
        snapshot["trip_setups"] = .array(resolved)
        return snapshot
    }

    fileprivate var validVerification: Bool {
        guard self.has("id", "project_id"), fields["task_id"] != nil,
              case .array(let probes) = self["probes"] else { return false }
        var roles = Set<String>()
        return probes.allSatisfy { $0["role"].present && roles.insert($0["role"].text).inserted }
    }

    var activeGuidance: Bool {
        self["state"].oneOf("queued", "delivery_reserved", "written_awaiting_submit", "delivery_unknown", "submitted")
    }

    static let snapshotEntryLimit: Int64 = 8192
    static let snapshotPathLimit = 256
    static let snapshotFileLimit: Int64 = 10 * 1024 * 1024
    static let snapshotByteLimit: Int64 = 100 * 1024 * 1024
    static let textPreviewLimit = 512 * 1024

    var validInventoryPage: Bool {
        guard let index = self["index"].number, index >= 0,
              let count = self["entry_count"].number, count >= index, count <= Self.snapshotEntryLimit,
              let bytes = self["total_bytes"].number, (0...Self.snapshotByteLimit).contains(bytes),
              case .array(let entries) = self["entries"] else { return false }
        return entries.count <= count - index && entries.isEmpty == (count == 0)
    }

    var safeSnapshotPath: Bool {
        containedGuidePath(text) && !text.lowercased().split(separator: "/").contains(".git") &&
            text.split(separator: "/").first != ".agentpane-snapshot-meta"
    }

    fileprivate var validDiffFile: Bool {
        guard self["index"].nonnegative, self["path"].safeSnapshotPath,
              self["status"].oneOf("added", "deleted", "modified"),
              self["preview_kind"].oneOf("text", "binary", "too_large", "line_limit") else { return false }
        for side in ["before", "after"] {
            let absent = self["status"].text == (side == "before" ? "added" : "deleted")
            guard let mode = fields[side + "_mode"], let bytes = fields[side + "_bytes"] else { return false }
            if absent {
                guard mode.isNull, bytes.isNull || bytes == 0 else { return false }
            } else {
                guard let bits = mode.number, (0o100000...0o100777).contains(bits) || (0o120000...0o120777).contains(bits),
                      let size = bytes.number, (0...Self.snapshotFileLimit).contains(size) else { return false }
                if self["preview_kind"].oneOf("text", "line_limit") && size > Int64(Self.textPreviewLimit) { return false }
            }
        }
        return true
    }
}

enum PermissionDecisionReceipt {
    case approvedOnce, approvedRule, denied

    init?(command: J, result: J) {
        let detail = result["detail"]
        guard result["entity_kind"] == "permission_request",
              result["entity_id"].matchesIdentifier(command["request_id"]),
              result["version"].follows(command["expected_revision"]),
              detail["human_only"].flag, let ruleID = detail.fields["matching_rule_id"] else { return nil }
        switch (command["decision"].text, result["state"].text) {
        case ("approve_once", "approved_once") where ruleID.isNull: self = .approvedOnce
        case ("always_approve", "approved_rule") where ruleID.boundedIdentifier: self = .approvedRule
        case ("deny", "denied") where ruleID.isNull: self = .denied
        default: return nil
        }
    }
}

private extension DesktopRequest {
    func matchesAcceptedFiles(_ value: J) -> Bool {
        guard let body, body.fields.count == 6,
              value.has("project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "project_id", "task_id", "attempt_id", "snapshot_id", "candidate_hash", "index"),
              value.validInventoryPage, let bytes = value["total_bytes"].number else { return false }
        return value["entries"].items.allSatisfy { entry in
            guard entry["path"].safeSnapshotPath, entry["mode"].nonnegative, entry["deleted"].isBool,
                  let size = entry["bytes"].number, (0...min(bytes, J.snapshotFileLimit)).contains(size) else { return false }
            if entry["kind"] == "file" {
                return !entry["deleted"].flag && entry["data"].isString && entry["hash"].validWorkspaceKey &&
                    Int64(entry["data"].text.utf8.count) == ((size + 2) / 3) * 4 &&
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
            guard files.isArray, files.items.count <= J.snapshotPathLimit,
                  value["patch_base64"].isNull, value["sha256"].isNull else { return false }
            if files.items.isEmpty { return value["reason"].oneOf("no_changes", "too_large") }
            return value["reason"] == "unsupported_files" && files.items.allSatisfy {
                $0["path"].present && $0["reason"].oneOf("binary", "link", "permissions", "too_large", "unsafe_path")
            }
        }
        guard value["kind"] == "patch", let count = value["file_count"].number, (1...Int64(J.snapshotPathLimit)).contains(count),
              value["files"].isNull, value["reason"].isNull,
              let data = Data(base64Encoded: value["patch_base64"].text), !data.isEmpty else { return false }
        return value["sha256"].text == SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    func matchesDiff(_ value: J) -> Bool {
        guard let body, value.has("task_id", "attempt_id", "snapshot_id", "candidate_hash", "baseline"),
              value.matches(body, "task_id", "attempt_id", "snapshot_id", "candidate_hash"),
              value.fields["index"] == body["index"] else { return false }
        if let previous = body.fields["review_snapshot_id"] {
            guard previous.present, value["baseline"].text.utf8.elementsEqual(previous.text.utf8) else { return false }
        }
        if body["index"].isNull {
            guard value["content"].isNull, case .array(let files) = value["files"],
                  files.count <= J.snapshotPathLimit else { return false }
            var paths = Set<String>(), indices = Set<Int64>()
            var total: Int64 = 0
            for file in files {
                guard file.validDiffFile, let index = file["index"].number, indices.insert(index).inserted,
                      paths.insert(file["path"].text.lowercased()).inserted else { return false }
                // Count a path once, including the old bytes of deletions and shrinking files.
                total += max(file["before_bytes"].number ?? 0, file["after_bytes"].number ?? 0)
                if total > J.snapshotByteLimit { return false }
            }
            return true
        }
        let file = value["file"], content = value["content"]
        guard file.validDiffFile, file["index"] == body["index"] else { return false }
        if content["kind"].oneOf("binary", "too_large", "line_limit") {
            return content["kind"] == file["preview_kind"] && content["before"].isNull && content["after"].isNull
        }
        return content["kind"] == "text" && file["preview_kind"].oneOf("text", "line_limit") && ["before", "after"].allSatisfy {
            content[$0].isString && Int64(content[$0].text.utf8.count) == (file[$0 + "_bytes"].number ?? 0)
        }
    }

    func readMatches(_ value: J) -> Bool {
        if isRestartRead, let body {
            guard isRead, value.has("instance_key", "incarnation"), value.fields["cursor"] != nil,
                  value.fields["next_cursor"] != nil, value["cursor"].sameRestartText(body["cursor"]),
                  value["next_cursor"].isNull || (value["next_cursor"].present &&
                    value["next_cursor"].text.utf8.count <= 8192 && value["next_cursor"] != value["cursor"])
            else { return false }
            return path == "/api/history/restarts" ? value.matchesRestartHistory(body) : value.matchesRestartPage(body)
        }
        if path == "/api/history/evidence", let body {
            guard value["scope"].matches(body, "project_id", "task_id", "attempt_id", "revision", "kind"),
                  value.fields["cursor"] == body.fields["cursor"], value.fields["next_cursor"] != nil,
                  case .array(let rows) = value["rows"], rows.count <= 40,
                  let remaining = value["remaining"].number, remaining >= 0, value["total"].nonnegative,
                  (remaining == 0 ? value["next_cursor"].isNull :
                       value["next_cursor"].present && value["next_cursor"].text.utf8.count <= 8192 &&
                       value["next_cursor"] != body["cursor"] && !rows.isEmpty)
            else { return false }
            return rows.allSatisfy { row in
                if body["kind"] == "verification" { return row.validVerification && row["project_id"] == body["project_id"] }
                return row["attempt_id"] == body["attempt_id"] && row.has("id", "state", "role_generation_id")
                    && row["message_revision"].number != nil && row["body"].isString
                    && row.activeGuidance == (body["kind"] == "active")
            }
        }
        if path == BoardBaseline.path, let body { return isRead && value.matchesBoardPage(body) }
        if path == "/api/workspace/branches", let body { return isRead && value.matchesBranches(body) }
        if path == Self.chatReviewPath, let body { return isRead && value.matchesChatReview(body) }
        if path == "/api/workspace/rounds", let body { return isRead && value.matchesRounds(body) }
        if path == "/api/workspace/cleanup-preview", let body { return isRead && value.matchesCleanupPreview(body) }
        if path == "/api/workspace/preview", let body { return value.matchesWorkspacePreview(body) }
        if path == "/api/chat/read", let body { return value.chatChunk(for: body) != nil }
        if path == "/api/chat-plan/status", let body { return value.matchesPlanRead(body) }
        if path == Self.chatCloseReceiptPath { return matchesChatCloseLookup(value) }
        if path == "/api/chat/limits" { return value.validChatPreview }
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
        case "/api/delivery/repositories":
            guard let body else { return false }
            return value.matchesRepositories(body)
        case "/api/delivery/preview":
            guard let body else { return false }
            return value.matchesDeliveryPreview(body)
        case "/api/delivery/target":
            guard let body else { return false }
            return value.matchesTargetReviewView(body)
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
        case "/api/diagnostics":
            let backup = value["scheduled_backup"]
            return value["events"].isArray && (backup.isNull ||
                ((backup.fields.count == 2 || (backup.fields.count == 4 && backup["retention_warning"].isBool &&
                    backup["durability_warning"].isBool)) &&
                 backup["outcome"].oneOf("scheduled", "chat_deferred", "verified",
                    "retention_incomplete", "publication_durability_unconfirmed", "unpublished", "unknown") &&
                 (backup["last_success"].isNull || backup["last_success"].present)))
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
        default: return false
        }
    }

    func validateReceipt(_ response: J) throws {
        guard let body, !response["outcome_unknown"].flag, response.fields["error"] == nil else {
            throw DesktopError.uncertain
        }
        if isRestartResume && response.fields.count != 1 { throw DesktopError.uncertain }
        if isCompatibilityChange {
            guard response.validCompatibilityStatus,
                  path != "/api/compatibility/settings" ||
                  (response["automatic"] == body["automatic"] &&
                   (body["local_checks"].isNull || response["local_checks"] == body["local_checks"]))
            else { throw DesktopError.uncertain }
            return
        }
        if isTargetReview {
            guard response.matchesTargetReviewView(body) else { throw DesktopError.uncertain }
            return
        }
        let result = path == "/api/knowledge/command" ? response : response["result"]
        if isPermissionDecision {
            guard response.fields.count == 1, result.fields.count == 6, result["detail"].fields.count == 2
            else { throw DesktopError.uncertain }
        }
        guard !result["outcome_unknown"].flag, result["error"].isNull else { throw DesktopError.uncertain }
        if startAction != nil || ideaCommand != nil || planCommand != nil || endsTask || redirectsDependency || chatCommand || approvesWorkspace ||
            setsCapacity || cleansWorkspace || resumesReviewCommit || branchChoice != nil ||
            (path == "/api/command" && kind == "decide_permission") {
            guard response.fields["outcome_unknown"] == nil || response["outcome_unknown"] == false,
                  result.fields["outcome_unknown"] == nil || result["outcome_unknown"] == false,
                  response.fields["operation_id"] == nil || response["operation_id"].matchesIdentifier(.string(operationID))
            else { throw DesktopError.uncertain }
        }
        if kind == "check_run" && result["state"] == "rejected" {
            guard result.has("reason", "operation_id"), result["operation_id"].text == operationID,
                  result["proven_nondelivery"].flag else { throw DesktopError.uncertain }
            if body["prior_run_id"].present {
                guard result.matches(body, "attempt_id", "prior_run_id", "selected_revision"),
                      result["selected_check_id"] == body["check_id"],
                      result["candidate_hash"] == body["expected_candidate_hash"],
                      result["check_id"] != body["prior_run_id"] else { throw DesktopError.uncertain }
            }
            try explainMissingExecutable(result["reason"])
            throw DesktopError.refused(terminal: true)
        }
        guard !result.fields.isEmpty,
              result.fields["operation_id"] == nil || result["operation_id"].text == operationID
                || kind == "provider_validation_cancel" else { throw DesktopError.uncertain }
        let valid: Bool
        switch path {
        case "/api/chat/command": valid = matchesChatReceipt(result)
        case "/api/command":
            valid = (!(setsCapacity || cleansWorkspace || resumesReviewCommit || setsRepository) || response.fields.count == 1)
                && commandMatches(body, result)
        case "/api/knowledge/command": valid = knowledgeMatches(body, result)
        case "/api/delivery/command": valid = response.matchesDeliveryReceipt(body)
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
            return request.fields.count == 4 && result.matchesRestartResult(request)
        case "legacy_import":
            return exact && result["imported"].flag && result.matches(request, "project_id")
                && result["source_hash"].present && result["source_hash"] == request["expected_source_hash"]
                && result["task_id"].present && result["source"].text.hasPrefix("/")
        case "switch_role_request":
            return result["operation_id"].matchesIdentifier(request["operation_id"]) && state == "stopping_old"
                && result["intent_id"].boundedIdentifier
        case "check_run":
            if request["prior_run_id"].present {
                guard result.matches(request, "prior_run_id", "selected_revision"),
                      result["check_id"].boundedIdentifier, result["check_id"] != request["prior_run_id"]
                else { return false }
            }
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
        case "set_delivery_repository":
            return setsRepository && command == body && result.fields.count == 6 && type == "delivery_repository" &&
                state == "saved" && advanced && entity.matchesIdentifier(command["project_id"]) &&
                detail.fields.count == 1 && detail.matches(command, "repository")
        case "set_starting_branch":
            return setsStartingBranch && command == body && type == "starting_branch" && state == "saved" && advanced &&
                entity.matchesIdentifier(command["project_id"]) && result["operation_id"].matchesIdentifier(command["operation_id"]) &&
                detail.fields.count == 1 && detail["branch"].sameBranch(command["branch"])
        case "resume_review_commit":
            return resumesReviewCommit && command == body && command.validReviewCommitCommand && task &&
                result.fields.count == 6 && result["operation_id"].matchesIdentifier(command["operation_id"]) &&
                entity.matchesIdentifier(command["task_id"]) && state == "review_commit_recorded" &&
                result.fields["version"] == J.null && detail.fields.count == 2 && detail.matches(command, "preview", "action")
        case "approve_workspace_setup":
            return approvesWorkspace && command == body && task && advanced && state == "workspace_setup_reviewed" &&
                entity.matchesIdentifier(command["task_id"]) && result["operation_id"].matchesIdentifier(command["operation_id"]) &&
                detail.fields.count == 3 && detail["branch"].validStartingBranch && detail["base_revision"].validWorkspaceCommit &&
                (command.fields["starting_branch"] == nil || detail["branch"].sameBranch(command["starting_branch"])) &&
                detail["review_key"].validWorkspaceKey &&
                detail["review_key"].text.utf8.elementsEqual(command["review_key"].text.utf8)
        case "set_provider_capacity":
            return setsCapacity && command == body && command.validCapacityCommand && type == "provider_capacity" &&
                result["operation_id"].matchesIdentifier(command["operation_id"]) &&
                entity.matchesIdentifier(command["provider"]) && advanced && state == "saved"
        case "set_capacity":
            let owner: J = command["project_id"].isNull ? "global" : command["project_id"]
            return setsCapacity && command == body && command.validCapacityCommand && type == "capacity" &&
                result["operation_id"].matchesIdentifier(command["operation_id"]) && entity.matchesIdentifier(owner) &&
                advanced && state == "saved"
        case "cleanup_workspace":
            return cleansWorkspace && command == body && task && command.validCleanupCommand &&
                result["operation_id"].matchesIdentifier(command["operation_id"]) && entity.matchesIdentifier(command["task_id"]) &&
                (version.number ?? -1) >= (command["expected_version"].number ?? 0) &&
                state.oneOf("workspace_cleaned", "workspace_retained", "cleanup_held", "result_discarded") &&
                (state != "result_discarded" || command["action"].oneOf("discard", "retry"))
        case "end_task", "retry_end_task":
            guard endsTask, command == body, task, entity.matchesIdentifier(command["task_id"]), advanced,
                  state == "end_requested", EndChoice(rawValue: detail["choice"].text) != nil else { return false }
            if kind == "retry_end_task" { return detail["end_id"].matchesIdentifier(command["end_id"]) }
            return detail["end_id"].matchesIdentifier(command["operation_id"]) && detail["choice"] == command["choice"]
        case "redirect_dependency":
            return redirectsDependency && command == body && task && entity.matchesIdentifier(command["task_id"]) &&
                advanced && state == "dependency_redirected" && detail["from_task_id"].matchesIdentifier(command["from_task_id"]) &&
                detail["to_task_id"].matchesIdentifier(command["to_task_id"])
        case "save_chat_plan", "approve_chat_plan", "create_chat_drafts":
            return planCommand == command && result.matchesPlanResult(command)
        case "convert_chat_idea":
            let pin = command["prerequisite"]
            return validIdeaCommand && ideaCommand == command && result.fields.count == 6 &&
                type == "task" && state == "converted" && entity.boundedIdentifier && version == (pin.isNull ? 2 : 3) &&
                detail.fields.count == 3 + (pin.isNull ? 0 : 1) + (command["starting_branch"].present ? 1 : 0) &&
                detail.matches(command, "idea_id", "source") && detail["idea_version"] == command["expected_version"] &&
                detail.fields["prerequisite"] == (pin.isNull ? nil : pin) && detail.matchesStartingBranch(command)
        case "save_ideas":
            guard validIdeaCommand, ideaCommand == command, type == "ideas", state == "saved", version == 1,
                  entity.matchesIdentifier(command["operation_id"]), case .array(let rows) = detail["ideas"],
                  rows.count == command["ideas"].items.count else { return false }
            return zip(rows, command["ideas"].items).allSatisfy { row, input in
                row["id"].matchesIdentifier(input["id"]) && row["version"].follows(input["expected_version"])
            }
        case "delete_idea":
            return validIdeaCommand && ideaCommand == command && type == "idea" && state == "deleted" &&
                advanced && entity.matchesIdentifier(command["idea_id"])
        case "convert_idea":
            return validIdeaCommand && ideaCommand == command && type == "task" && state == "converted" &&
                entity.boundedIdentifier && (version.number ?? 0) > 0 && detail["idea_id"].matchesIdentifier(command["idea_id"]) &&
                detail["idea_version"] == command["expected_version"] && detail.matchesStartingBranch(command) &&
                result["operation_id"].matchesIdentifier(command["operation_id"])
        case "start_task", "withdraw_start":
            guard let startAction, task, advanced, entity.matchesIdentifier(command["task_id"]),
                  result["operation_id"].matchesIdentifier(command["operation_id"]) else { return false }
            switch startAction {
            case .start:
                return state == "start_requested" && detail["start_id"].matchesIdentifier(command["operation_id"])
            case .withdraw:
                return state == "start_withdrawn" && detail["start_id"].boundedIdentifier &&
                    detail["start_id"] != command["operation_id"]
            }
        case "authorize_task_access":
            return task && advanced && state == "ready" && detail["task_access"] == true &&
                detail["scope_hash"] == command["scope_hash"] && detail["grant_id"] == command["operation_id"]
        case "set_task_access_choices", "authorize_task_access_choices", "revoke_task_access":
            guard path == "/api/command", command == body, task, command["expected_version"].nonnegative,
                  entity.matchesIdentifier(command["task_id"]),
                  result["operation_id"].matchesIdentifier(command["operation_id"]) else { return false }
            if savesTaskChoices {
                return advanced && state == "task_access_choices_saved" && detail == .object([:])
            }
            if authorizesTaskAccess {
                return advanced && state == "ready" && command["starting_commit"].present &&
                    command["scope_hash"].isDigest && TaskChoices(command["choices"])?.needsReview == true &&
                    detail == ["task_access": true, "scope_hash": command["scope_hash"],
                               "grant_id": command["operation_id"], "choices": command["choices"]]
            }
            guard detail["grant_id"].matchesIdentifier(command["grant_id"]) else { return false }
            if state == "local_acceptance_withdrawn" {
                return version == command["expected_version"] && detail.fields.count == 1
            }
            return advanced && state == "task_access_revoked" && detail.fields.count == 2 &&
                detail["knowledge_preview_required"].isBool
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
            return result["operation_id"].matchesIdentifier(command["operation_id"])
                && PermissionDecisionReceipt(command: command, result: result) != nil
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
        case "activate_first_use":
            return localCheck && type == "profile_admission" && entity == command["admission_id"] &&
                state == "activated" && result.fields["version"] == .null &&
                detail["fresh_call_count"] == 0 && detail.localBinding
        case "prepare_profile_admission", "probe_profile_admission", "activate_profile_admission":
            guard type == "profile_admission", result.fields["version"] == J.null else { return false }
            if command["kind"] == "prepare_profile_admission" {
                if let prior = command.fields["replace_admission_id"] {
                    return prior.present && entity != prior && state == "pending"
                }
                return state.oneOf("pending", "activated")
            }
            guard entity == command["admission_id"] else { return false }
            if command["kind"] == "activate_profile_admission" {
                return writerActivation == command && state == "activated" &&
                    command.has("probe_task_id", "attempt_id") && detail.matches(command, "probe_task_id", "attempt_id")
            }
            return state == "probe_queued" && detail["probe_task_id"].present
        case "upsert_task_recipe", "upsert_single_agent_recipe", "upsert_profile_set", "upsert_recipe_schedule",
             "archive_task_recipe", "archive_profile_set", "archive_recipe_schedule", "pause_recipe_schedule",
             "resume_recipe_schedule", "create_draft_from_recipe":
            return recipeMatches(command, result)
        case "create_task":
            guard type == "task", entity.boundedIdentifier, detail.matchesStartingBranch(command),
                  result["operation_id"].matchesIdentifier(command["operation_id"]) else { return false }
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
            if command["kind"] == "retry_workspace_reservation" {
                return state == "workspace_reservation_recovered" && (advanced || version == command["expected_version"]) &&
                    detail["fresh_provider_call"] == false && (detail.matches(command, "task_id") ||
                        (detail["task_id"].isNull && detail["borrowed_checkout_unchanged"] == true))
            }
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
        case "replace_reviewer":
            return path == "/api/command" && task && advanced && state == "reviewer_replacement_reserved" &&
                ReviewReplacement.validCommand(command) && detail["actor"] == "human_control" &&
                detail["decision"] == command && detail["latest_review"]["id"] == command["failed_request_id"] &&
                detail["spent"].nonnegative && detail["reserved"].nonnegative && detail["budgets"].isArray &&
                ReviewReplacement.matchesEffect(detail["effect"], command: command)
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
            guard version.nonnegative, version == command["expected_project_version"],
                  detail["proposal_hash"].isDigest, detail["approved_preimages_hash"].isDigest else { return false }
            if action == "save_setup_draft" { return setup && state == "draft_saved" }
            return type == "trip_setup" && state == "revision_draft_saved" && result.revisesSetup(command["setup_operation_id"])
        case "stop_setup_manager":
            return setup && state.oneOf("manager_interrupt_requested", "manager_quiescent", "manager_stop_held", "manager_signal_delivery_failed")
        case "change_setup_manager":
            return type == "trip_setup" && state == "manager_replacement_ready"
                && detail["source_setup_operation_id"] == command["setup_operation_id"]
        case "check_setup_locally":
            let roles = detail["roles"].items
            return localCheck && setup && result.fields["version"] == .null && state == "preflight_complete" &&
                detail["authority"] == "first_use" && detail["fresh_call_count"] == 0 &&
                roles.count == setupRoles.count && Set(roles.map { $0["role"].text }) == Set(setupRoles) &&
                Set(roles.map { $0["first_use_id"].text }).count == roles.count &&
                Set(roles.map { $0["capability_key"].text }).count == roles.count &&
                roles.allSatisfy { $0.localBinding }
        case "check_runtime_locally":
            return localCheck && type == "first_use" && entity == detail["first_use_id"] && result.fields["version"] == .null &&
                state == "first_use" && detail.localBinding && detail["fresh_call_count"] == 0 && detail.matches(command, "role")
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

extension J {
    var validWorkspaceKey: Bool { text.utf8.count == 64 && isDigest }

    func matchesIdentifier(_ expected: J) -> Bool {
        expected.boundedIdentifier && text.utf8.elementsEqual(expected.text.utf8)
    }

    var boundedIdentifier: Bool {
        !text.isEmpty && text.utf8.count <= 128
            && text.rangeOfCharacter(from: CharacterSet.whitespacesAndNewlines.union(.controlCharacters)) == nil
    }
}

private extension J {
    var isDigest: Bool { text.range(of: "^[a-f0-9]{64}$", options: .regularExpression) != nil }
    var localBinding: Bool { self["authority"] == "first_use" && self["first_use_id"].present && self["capability_key"].isDigest }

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
    // JSONDecoder accepts 1.0 as Int64. Reject that evidence only for the affected run.
    mutating func checkPermissionNumbers(_ data: Data) {
        let sessions = self["active_sessions"].items
        guard sessions.contains(where: { !$0["permission_coverage"].isNull }) else { return }
        let envelope = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        let body = envelope?["body"] as? [String: Any]
        let originals = body?["active_sessions"] as? [[String: Any]] ?? []
        func fractional(_ field: Any?) -> Bool {
            guard let number = field as? NSNumber else { return false }
            return ["f", "d"].contains(String(cString: number.objCType))
        }
        var invalid = Set<String>()
        for session in originals {
            guard let fact = session["permission_coverage"] as? [String: Any], let id = session["id"] as? String else { continue }
            if fractional(fact["actionable_count"]) || fractional(fact["pending_delivery_count"]) { invalid.insert(id) }
        }
        for row in body?["permission_requests"] as? [[String: Any]] ?? [] where fractional(row["revision"]) {
            if let id = row["session_id"] as? String { invalid.insert(id) }
        }
        guard !invalid.isEmpty || originals.count != sessions.count else { return }
        self["active_sessions"] = .array(sessions.map { session in
            guard originals.count != sessions.count || invalid.contains(session.id) else { return session }
            var value = session
            value["permission_coverage"] = .null
            return value
        })
    }

    func validateSnapshot(_ identity: DesktopIdentity) throws {
        guard self["incarnation"].text == identity.incarnation else { throw DesktopError.changed }
        if let chat = fields["chat"], !chat.validChatProjection { throw DesktopError.invalid }
        let revision = self["revision"].text
        guard self["schema"] == 8, identity.incarnation.utf8.count <= 128,
              let cursor = Int64(revision), cursor >= 0, String(cursor) == revision else { throw DesktopError.invalid }
        let lists = ["projects", "tasks", "ideas", "start_requests", "active_sessions", "attention", "task_actions", "permission_requests",
                     "permission_rules", "trip_setups", "trip_explorer", "trip_lanes", "trip_checks", "trip_task_verification",
                     "decisions", "continuation_actions", "recovery", "profile_sets", "task_recipes", "recipe_schedules",
                     "production_role_restrictions", "capabilities", "controls", "guidance", "check_suites", "checks",
                     "switches", "history", "restart_candidates", "workflow_execution"]
        guard lists.allSatisfy({ self[$0].isArray }), validWorkspacePlans, validDeliveries, validTargetNotices
        else { throw DesktopError.invalid }
        for key in ["projects", "tasks", "active_sessions", "attention", "permission_requests"] {
            var seen = Set<String>()
            guard self[key].items.allSatisfy({ $0["id"].present && seen.insert($0.id).inserted }) else {
                throw DesktopError.invalid
            }
        }
        let projects = Set(self["projects"].items.map(\.id))
        guard validCleanupSummaries, validCapacity else { throw DesktopError.invalid }
        if let records = fields["task_end"] {
            guard case .array(let rows) = records else { throw DesktopError.invalid }
            let tasks = Dictionary(uniqueKeysWithValues: self["tasks"].items.map { ($0.id, $0) })
            var seen = Set<String>()
            for row in rows {
                let id = row["task_id"].text
                guard seen.insert(id).inserted, let task = tasks[id], TaskEnd(row, task: task) != nil
                else { throw DesktopError.invalid }
            }
        }
        var ideaIDs = Set<UUID>()
        for idea in self["ideas"].items {
            guard idea.validIdea(input: false), let id = UUID(uuidString: idea.id), ideaIDs.insert(id).inserted,
                  idea["project_id"].isNull || projects.contains(idea["project_id"].text) else { throw DesktopError.invalid }
        }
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

        if !self["start_requests"].items.isEmpty {
            let tasks = Dictionary(uniqueKeysWithValues: self["tasks"].items.map { ($0.id, $0) })
            let probes = agentCheckTaskIDs
            var selected = Set<String>(), operations = Set<String>()
            for row in self["start_requests"].items {
                let id = row["task_id"].text
                guard row["task_id"].boundedIdentifier, row["start_id"].boundedIdentifier, row["reason"].present,
                      selected.insert(id).inserted, operations.insert(row["start_id"].text).inserted,
                      let task = tasks[id], task["id"].matchesIdentifier(row["task_id"]),
                      row["version"] == task["version"], (row["version"].number ?? 0) > 0,
                      task["lifecycle"] == "ready", task["archived"] == false, task.fields["active_attempt"] == J.null,
                      task["workspace_mode"] == "isolated_worktree", task["attention"] != "run_next_requested",
                      task["workflow"].isNull || task["workflow"]["workspace_mode"] == "isolated_worktree",
                      !probes.contains(id)
                else { throw DesktopError.invalid }
            }
        }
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
            return request["id"].matchesIdentifier(target["request_id"]) &&
                request["revision"] == target["request_revision"] &&
                request.matches(target, "project_id", "task_id", "attempt_id", "session_id") &&
                permissionOwner(request) != nil
        }
        guard !project.isNull else { return false }
        switch kind {
        case "project_setup":
            return target.nullableStrings("setup_operation_id") && project["trip"]["setup_operation_id"] == target["setup_operation_id"]
        case "session":
            let session = row("active_sessions", target["session_id"].text)
            let task = row("tasks", target["task_id"].text)
            if session["setup_operation_id"].present, !task.isNull, task["project_id"] != target["project_id"],
               self["attention"].items.contains(where: {
                   $0["target"] == target && $0["category"] == "blocked" && $0.id.hasPrefix("permission_request:")
               }) {
                let setups = self["trip_setups"].items.filter { $0["setup_operation_id"] == session["setup_operation_id"] }
                guard setups.count == 1, let setup = setups.first, setup["project_id"] == project["id"],
                      session.matches(target, "task_id", "attempt_id", "role_generation_id") else { return false }
                return AgentSession(session: session, task: .null, setup: setup, project: project,
                                    currentSetup: matchesTripSetup(session["setup_operation_id"], for: project)).live
            }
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
            guard target.has("attempt_id", "recovery_id"), recovery["task_id"].isNull || recovery.matches(target, "task_id"),
                  recovery.matches(target, "attempt_id"), recovery["state"] == "attention_required" else { return false }
            if attempt["id"] == target["attempt_id"] { return true }
            return !stopRecoveries(for: task, target: target).isEmpty
        default: return false
        }
    }
}

struct PermissionCoverage {
    let decisions: Int64?
    let deliveries: Int64?
    let unverified: Set<String>

    enum Outstanding { case unknown, none, oneDecision, oneDelivery, multiple }
    var outstanding: Outstanding {
        guard let decisions, let deliveries else { return .unknown }
        switch (decisions, deliveries) {
        case (0, 0): return .none
        case (1, 0): return .oneDecision
        case (0, 1): return .oneDelivery
        default: return .multiple
        }
    }

    init?(session: J, in snapshot: J) {
        let fact = session["permission_coverage"]
        guard session.has("id", "task_id", "attempt_id", "role_generation_id"),
              fact.fields.count == 4, fact["transcript_epoch"].matchesIdentifier(session["transcript_epoch"]),
              let actions = fact.fields["actionable_count"], actions.isNull || actions.nonnegative,
              let pending = fact.fields["pending_delivery_count"], pending.isNull || pending.nonnegative,
              case .array(let ids) = fact["unverified_ids"], ids.allSatisfy(\.boundedIdentifier),
              case .array(let rows) = snapshot["permission_requests"],
              snapshot["active_sessions"].items.filter({ $0.id == session.id }) == [session] else { return nil }
        decisions = actions.number
        deliveries = pending.number
        unverified = Set(ids.map(\.text))
        guard unverified.count == ids.count else { return nil }
        var remaining = unverified
        var seen = Set<String>()
        var uncertainDecision = false
        var visibleDecisions: Int64 = 0, visibleDeliveries: Int64 = 0
        for row in rows where row["session_id"] == session["id"] {
            guard row["id"].boundedIdentifier, seen.insert(row.id).inserted,
                  row.matches(session, "task_id", "attempt_id", "role_generation_id"),
                  row["revision"].nonnegative, row["actionable"].isBool,
                  row["state"].oneOf("pending", "approved_once", "approved_rule", "denied", "expired", "policy_denied"),
                  let native = row.fields["native_resolution"],
                  row["actionable"].flag == (row["state"] == "pending" && native.isNull),
                  row["delivery_state"].oneOf("not_reserved", "reserved", "unknown", "deny_required",
                                              "expired", "delivered", "not_delivered") else { return nil }
            let uncertain = remaining.remove(row.id) != nil
            if !native.isNull {
                guard !uncertain, native.fields.count == 4, native.has("hook_event_id", "tool_use_id"),
                      native["observed_at"].timestampDate != nil,
                      native["kind"].oneOf("tool_finished", "tool_failed", "native_denied"),
                      row["delivery_state"].oneOf("not_reserved", "deny_required") else { return nil }
            } else if row["actionable"].flag {
                guard row["delivery_state"] == "not_reserved", !uncertain || decisions == nil else { return nil }
                if uncertain {
                    uncertainDecision = true
                } else {
                    guard row["native_session_id"].present, row.matches(session, "native_session_id", "provider"),
                          row["actor"] == session["role"] else { return nil }
                }
                visibleDecisions += 1
            } else if row["delivery_state"].oneOf("not_reserved", "reserved", "unknown", "deny_required") {
                guard !uncertain || deliveries == nil else { return nil }
                visibleDeliveries += 1
            } else if uncertain { return nil }
        }
        guard remaining.isEmpty, decisions == visibleDecisions || uncertainDecision,
              deliveries.map({ $0 >= visibleDeliveries }) ?? true else { return nil }
    }
}

extension J {
    func permissionOwner(_ row: J, inspecting: Bool = false) -> AgentSession? {
        let session = self.row("active_sessions", row["session_id"].text)
        guard let coverage = PermissionCoverage(session: session, in: self),
              !coverage.unverified.contains(row.id), self.row("permission_requests", row.id) == row,
              row.has("id", "session_id", "task_id", "project_id", "attempt_id", "role_generation_id",
                      "native_session_id", "actor", "provider", "tool_name"),
              row["native_session_id"] == session["native_session_id"], row["actor"] == session["role"],
              row["provider"] == session["provider"], row["role"].isNull || row["role"] == session["role"],
              ["cwd", "workdir"].allSatisfy({ row["input"].fields[$0] == nil || row["input"][$0] == session["launch"]["cwd"] })
        else { return nil }
        if !inspecting {
            guard row["actionable"].flag, row["revision"].number != Int64.max,
                  let deadline = row["deadline_at"].timestampDate, deadline > Date() else { return nil }
        }
        if !session["setup_operation_id"].isNull {
            guard inspecting || (coverage.outstanding == .oneDecision && setupRequest(for: session) == row)
            else { return nil }
            return setupAgent(for: row)
        }
        let task = self.row("tasks", row["task_id"].text)
        let project = self.row("projects", row["project_id"].text)
        let agent = AgentSession(session: session, task: task, setup: .null, project: project, currentSetup: false)
        return agent.live ? agent : nil
    }
}

enum DesktopRecovery: String, Codable {
    case provider, resend, inspect
}

extension J {
    fileprivate var isolatedForWork: Bool { isolatedTask && !self["workflow"]["checkout_authorized"].flag }
    var stopsTaskWork: Bool { oneOf("pause_now", "pause_after_role", "stop_manager", "cancel") }
    var nonExecutingProgression: Bool { oneOf("accept", "refresh", "retire", "revoke") }

    var permittedOnOriginal: Bool {
        switch self["kind"].text {
        case "control": return self["action"].stopsTaskWork
        case "end_task": return self["choice"] == "keep"
        case "resolve_recovery": return self["decision"].oneOf("cancel", "confirm_quiescent")
        case "human_review": return self["decision"] == "accept"
        case "progression": return self["action"].nonExecutingProgression && !self["accept_saved_bytes"].flag
        case "authorize_check": return self["decision"] == "denied"
        case "trip":
            return self["action"] == "revoke_check_permission_rule" ||
                (self["action"] == "authorize_check" && self["decision"] == "denied")
        case "retry_end_task", "withdraw_start", "revoke_task_access", "cancel_workspace_reservation",
             "retry_graceful_stop", "force_stop_exact_process", "stop_failed_session", "cleanup_workspace",
             "cancel_guidance", "abandon_unconfirmed_guidance", "cancel_stale_restart_candidate",
             "accept_result", "add_task_comment", "archive", "restore", "delete_draft_task",
             "dismiss_native_prompt":
            return true
        default: return false
        }
    }

    func permitsHoldRelease(_ command: J) -> Bool {
        let sessions = self["active_sessions"].items.filter { $0["id"] == command["session_id"] }
        guard let session = sessions.first, !session["setup_operation_id"].isNull else {
            return row("tasks", command["task_id"].text).isolatedForWork
        }
        return sessions.count == 1 && permitsSetupHoldRelease(command, session: session)
    }

    fileprivate func permitsRoleResume(_ command: J, projectID: String?) -> Bool {
        let sessions = self["active_sessions"].items.filter { $0["id"] == command["session_id"] }
        guard let session = sessions.first else { return false }
        guard !session["setup_operation_id"].isNull else {
            return row("tasks", session["task_id"].text).isolatedForWork
        }
        return sessions.count == 1 && permitsSetupResume(command, session: session, projectID: projectID)
    }

    private func permitsSetupResume(_ command: J, session: J, projectID: String?) -> Bool {
        guard command.has("session_id", "expected_epoch"), command["prompt"] == "",
              command["expected_epoch"] == session["transcript_epoch"],
              session["role"].present, session["role"] != "final_verifier",
              session["resume_count"] == 0,
              session["has_newer_generation"] == 0 || session["has_newer_generation"] == false,
              let owner = stoppedSetupOwner(of: session),
              projectID == nil || owner.project.id == projectID,
              owner.project["trip"]["setup_operation_id"] == session["setup_operation_id"] else { return false }
        let member = owner.setup.row("sessions", session.id)
        guard member["has_native_session"].flag, member["launch_error"].text.isEmpty,
              member["resume_count"] == 0, member["process_group_quiescent"].flag else { return false }
        switch owner.setup["state"].text {
        case "discovery":
            return session["validation_cell"] == "trip_setup_discovery" && session["attempt_id"] == owner.setup["discovery_attempt_id"]
        case "probing":
            return session["validation_cell"] == "trip_setup_probe" && session["attempt_id"] == owner.setup["probe_attempt_id"]
        default: return false
        }
    }

    // Setup runs on a hidden task, so its identity must come from the setup record.
    private func stoppedSetupOwner(of session: J) -> AgentSession? {
        let setups = self["trip_setups"].items.filter { $0["setup_operation_id"] == session["setup_operation_id"] }
        guard setups.count == 1, let setup = setups.first,
              session.has("task_id", "attempt_id", "role_generation_id", "transcript_epoch"),
              row("tasks", session["task_id"].text).isNull,
              session["status"] == "exited",
              session["process_group_quiescent"].flag || session["process_group_quiescent"].number == 1 else { return nil }
        let members = setup["sessions"].items.filter { $0["id"] == session["id"] }
        let project = row("projects", setup["project_id"].text)
        let agent = AgentSession(session: session, task: .null, setup: setup, project: project,
                                 currentSetup: matchesTripSetup(session["setup_operation_id"], for: project))
        guard members.count == 1, members[0].matches(session, "generation"), agent.currentOwner else { return nil }
        return agent
    }

    private func permitsSetupHoldRelease(_ command: J, session: J) -> Bool {
        let holds = session["provider_failure_holds"].items.filter { $0["id"] == command["hold_id"] }
        guard holds.count == 1, let hold = holds.first,
              command.has("hold_id", "session_id", "task_id", "attempt_id"),
              hold.matches(command, "session_id", "task_id", "attempt_id"),
              hold.matches(session, "task_id", "attempt_id", "role_generation_id", "transcript_epoch"),
              hold["task_version"] == command["expected_task_version"],
              hold["task_version"].nonnegative, hold["task_version"].number != Int64.max,
              let agent = stoppedSetupOwner(of: session),
              !agent.setup["state"].oneOf("aborted", "superseded") else { return false }
        let setup = agent.setup, project = agent.project
        guard let admission = agent.runtimeOwner else {
            return session["attempt_id"] == setup["discovery_attempt_id"] || session["attempt_id"] == setup["probe_attempt_id"]
        }
        guard !admission["task_id"].isNull else { return true }
        let owner = row("tasks", admission["task_id"].text)
        return owner["project_id"] == project["id"] && owner.isolatedForWork
    }
}

extension DesktopRequest {
    var authorizesTaskAccess: Bool {
        path == "/api/command" && ["authorize_task_access", "authorize_task_access_choices"].contains(kind)
    }

    var savesTaskChoices: Bool { path == "/api/command" && kind == "set_task_access_choices" }

    private var workspaceCommand: J? {
        guard let body, path == "/api/command" || path == "/api/operation",
              !body["kind"].oneOf("history_pane_open", "provider_validation_start", "provider_validation_cancel",
                                 "provider_validation_reconcile") else { return nil }
        return kind == "workflow" ? body["command"] : body
    }

    // Old journals still need their original payload for status and proof lookup.
    fileprivate var needsWorkspaceSelection: Bool {
        guard let command = workspaceCommand else { return false }
        let selection = command["selection"]
        if command["kind"] == "verify_main_checkout" || command.mainCheckout || selection.mainCheckout ||
            body?["checkout_authorization"].isNull == false || !command["checkout_authorization"].isNull ||
            !selection["checkout_authorization"].isNull { return true }
        if command["kind"] == "set_task_workflow" {
            return !selection.validIdeaSelection || selection["workspace_mode"] != "isolated_worktree"
        }
        if let creationCommand, !creationCommand["starting_branch"].validStartingBranch { return true }
        if command["kind"] == "save_ideas" {
            return command["ideas"].items.contains { $0["selection"].mainCheckout }
        }
        return false
    }

    // A saved request passes its own project, which the current selection may no longer match.
    func blocksWorkspaceEffect(in snapshot: J, taskID: String = "", projectID: String? = nil) -> Bool {
        guard let command = workspaceCommand else { return false }
        if needsWorkspaceSelection { return true }
        if command["kind"].oneOf("convert_idea", "convert_chat_idea") {
            return snapshot.ideaRow(command["idea_id"].text)["selection"].mainCheckout
        }
        if command["kind"] == "role_resume" { return !snapshot.permitsRoleResume(command, projectID: projectID) }
        if command["kind"] == "restart_resume" {
            return command["session_ids"].items.contains { id in
                let session = snapshot.row("active_sessions", id.text)
                return !snapshot.row("tasks", session["task_id"].text).isolatedForWork
            }
        }
        if command.permittedOnOriginal { return false }
        if command["kind"] == "release_provider_failure_hold" { return !snapshot.permitsHoldRelease(command) }
        if command["kind"] == "set_task_workflow" {
            let task = snapshot.row("tasks", command["task_id"].text)
            guard task.workspaceCurrent else { return true }
            return task.mainCheckout && (!task["lifecycle"].oneOf("backlog", "ready") || task["archived"].flag ||
                task.fields["active_attempt"] != J.null || !task["workflow"]["run"].isNull)
        }
        if command["kind"].oneOf("check_run", "switch_role_request", "snapshot_freeze") ||
            (command["kind"] == "trip" && command["action"] == "authorize_check") {
            return !snapshot["tasks"].items.contains {
                command["attempt_id"].present && $0["active_attempt"]["id"] == command["attempt_id"] && $0.isolatedForWork
            }
        }
        if command["kind"] == "set_task_knowledge" {
            let task = snapshot.row("tasks", command["request"]["consumer"]["task_id"].text)
            return task["lifecycle"] == "ready" && !task.isolatedForWork
        }
        var owners = [command["task_id"], command["probe_task_id"]]
        if command["kind"] == "prepare_next_run_knowledge" { owners.append(command["request"]["task_id"]) }
        if command["kind"].oneOf("runtime_probe_launch", "runtime_probe_resume") ||
            (command["kind"] == "trip" && command["action"].oneOf("authorize_runtime_admission", "publish_runtime_proof")) {
            let admission = command["admission_id"].text
            owners += snapshot["trip_setups"].items.map { $0.row("runtime_admissions", admission)["task_id"] }
            owners.append(.string(taskID))
        } else if command["kind"].oneOf("prepare_profile_admission", "probe_profile_admission",
                                        "activate_profile_admission", "activate_first_use") ||
            (command["kind"] == "trip" && command["action"].oneOf("prepare_runtime_admission", "check_runtime_locally")) {
            owners.append(.string(taskID))
        }
        return owners.contains { $0.present && !snapshot.row("tasks", $0.text).isolatedForWork }
    }

    func workspaceResendNotice(in snapshot: J) -> String {
        guard kind == "role_resume", let session = body?["session_id"], session.present,
              snapshot["trip_setups"].items.contains(where: { !$0.row("sessions", session.text).isNull })
        else { return retiredCheckoutNotice }
        return "Delivery is unconfirmed. Check the setup session before continuing. This request cannot be resent."
    }

    var recovery: DesktopRecovery {
        guard let body, !isRead else { return .inspect }
        switch path {
        case "/api/command":
            switch kind {
            case "end_task", "retry_end_task", "redirect_dependency", "approve_workspace_setup", "set_starting_branch",
                 "set_capacity", "set_provider_capacity", "cleanup_workspace", "resume_review_commit": return .inspect
            case "add_project", "register_project", "relink_project", "update_project_settings", "upsert_check_suite", "remove_check_suite",
                 "set_queue_paused", "set_run_controls", "create_task", "update_task", "archive", "restore", "delete_draft_task", "make_ready",
                 "start_task", "withdraw_start", "add_dependency", "remove_dependency", "set_role_settings", "activate_task_profile",
                 "normalize_legacy_task",
                 "approve_plan", "request_plan_changes", "progression", "replace_reviewer", "extend_review_budget",
                 "human_review", "replan_missing_checks", "add_task_comment",
                 "guidance", "edit_guidance", "cancel_guidance", "set_task_knowledge", "prepare_next_run_knowledge",
                 "reauthorize_attempt_guidance", "upsert_profile_set", "archive_profile_set", "upsert_task_recipe",
                 "upsert_single_agent_recipe", "archive_task_recipe", "create_draft_from_recipe", "upsert_recipe_schedule",
                 "pause_recipe_schedule", "resume_recipe_schedule", "archive_recipe_schedule": return .resend
            case "trip":
                return body["action"].oneOf("inspect_project", "adopt_installation", "begin_setup", "cancel_setup_preparation", "save_setup_draft",
                    "revise_setup_draft", "change_setup_manager", "check_setup_locally", "check_runtime_locally",
                    "authorize_setup_probes", "prepare_runtime_admission",
                    "authorize_runtime_admission", "publish_runtime_proof", "finalize_installation", "authorize_installation",
                    "apply_installation", "recover_installation", "migrate_attempt", "authorize_implementation",
                    "authorize_additional_explorer", "revoke_check_permission_rule") ? .resend : .inspect
            default: return .inspect
            }
        case "/api/delivery/command": return .inspect
        case "/api/ledger/memory": return .resend
        case "/api/ledger/correction": return kind == "ledger_correction" ? .resend : .inspect
        case "/api/knowledge/command": return body["kind"].oneOf("mutate", "revalidate") ? .resend : .inspect
        case "/api/operation":
            switch kind {
            case "provider_validation_start", "provider_validation_reconcile": return .provider
            case "workflow":
                if let command = writerActivation, !command.has("probe_task_id", "attempt_id") { return .inspect }
                return body["command"]["kind"].oneOf("set_project_workflow_default", "save_execution_configuration",
                    "save_agent_profile", "prepare_profile_admission", "probe_profile_admission", "activate_profile_admission", "activate_first_use",
                    "set_task_workflow", "accept_result", "request_rework", "create_task",
                    "save_ideas", "convert_idea", "delete_idea", "convert_chat_idea",
                    "save_chat_plan", "approve_chat_plan", "create_chat_drafts") ? .resend : .inspect
            case "check_run": return body["expected_candidate_hash"].present ? .resend : .inspect
            case "trip_setup_dispatch", "runtime_probe_launch", "runtime_probe_resume",
                 "role_resume", "legacy_import", "history_pane_open": return .resend
            // Restart recovery can inspect a receipt but must never repeat admission.
            case "restart_resume": return .inspect
            default: return .inspect
            }
        default: return .inspect
        }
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
            "create_task", "make_ready", "start_task", "withdraw_start", "set_queue_paused", "set_run_controls", "update_task", "set_role_settings",
            "activate_task_profile", "add_dependency", "remove_dependency",
            "archive", "restore", "delete_draft_task", "normalize_legacy_task", "approve_workspace_setup"
        ) else { return nil }
        return body
    }

    // Ticket versions do not pin automatic pickup, repository bindings or
    // writer configuration. Keep only a digest of the reviewed choices.
    func ticketReview(in snapshot: J, projectID: String, taskID: String) -> Data? {
        if let command = planCommand {
            let thread = command["thread"], chat = snapshot["chat"].row("rows", thread["chat_id"].text)
            guard command.validPlanCommand, taskID.isEmpty, thread["project_id"].text == projectID,
                  snapshot.planSupported, let project = snapshot.chatProject(projectID),
                  chat.planThread == thread, chat["state"].oneOf("open", "closed"),
                  !chat["folder_unverified"].flag, chat["folder"] == project["repository_path"],
                  !WorkspaceIndex(snapshot).restoreHeld else { return nil }
            return Self.reviewDigest([command, project.chatProjectReview])
        }
        if setsStartingBranch || setsRepository, let body {
            let project = snapshot.row("projects", projectID)
            guard project["id"].matchesIdentifier(body["project_id"]),
                  project.has("repository_identity", "repository_path"), project["version"].nonnegative,
                  !WorkspaceIndex(snapshot).restoreHeld else { return nil }
            return Self.reviewDigest([body, project["repository_identity"], project["repository_path"], project["version"]])
        }
        if chatCommand {
            guard let pins = chatReview(in: snapshot) else { return nil }
            return Self.reviewDigest(pins)
        }
        if conflictsWithEnd(in: snapshot) { return nil }
        if setsCapacity, let body {
            let owner = body["project_id"]
            guard body.validCapacityCommand, taskID.isEmpty, owner.text.utf8.elementsEqual(projectID.utf8),
                  body["expected_version"] == snapshot["capacity"]["version"],
                  let scope = snapshot.capacityReviewScope(body), !WorkspaceIndex(snapshot).restoreHeld else { return nil }
            if kind == "set_provider_capacity" {
                guard !snapshot.providerRow(body["provider"]).matches(body, "limit", "manager_limit") else { return nil }
            } else if snapshot.taskLimitRow(owner)["limit"] == body["limit"] { return nil }
            return Self.reviewDigest(scope + [body])
        }
        if cleansWorkspace, let body {
            let task = snapshot.row("tasks", taskID), project = snapshot.row("projects", projectID)
            let summary = snapshot.cleanupSummary(task)
            guard body.validCleanupCommand, task["id"].matchesIdentifier(body["task_id"]),
                  task["version"] == body["expected_version"], task["project_id"].matchesIdentifier(project["id"]),
                  task.isolatedTask, task["title"].present, project.has("repository_identity", "repository_path", "display_name"),
                  summary["can_review"].flag, !WorkspaceIndex(snapshot).restoreHeld else { return nil }
            return Self.reviewDigest([body, summary, project["id"], project["version"], project["display_name"],
                                      project["repository_identity"], project["repository_path"], task["title"],
                                      task["lifecycle"], task["task_access"], task["active_attempt"]["id"],
                                      snapshot.workspacePlan(for: task), snapshot.delivery(for: task.acceptedDeliveryTarget)])
        }
        if resumesReviewCommit, let body {
            let task = snapshot.row("tasks", taskID), project = snapshot.row("projects", projectID)
            guard body.validReviewCommitCommand, task["id"].matchesIdentifier(body["task_id"]),
                  task["version"] == body["expected_version"], task["project_id"].matchesIdentifier(project["id"]),
                  project.has("repository_identity", "repository_path"), project["version"].nonnegative,
                  snapshot.canResumeReviewCommit(task) else { return nil }
            return Self.reviewDigest([body, project["id"], project["repository_identity"], project["repository_path"],
                                      project["version"], task["active_attempt"], task["workflow"], task["lifecycle"],
                                      snapshot.workspacePlan(for: task)])
        }
        if isTargetReview, let body {
            let task = snapshot.row("tasks", taskID)
            guard body.validTargetReviewCommand, body["target"].sameTargetReviewOwner(task.targetReviewScope),
                  body["target"] == task.targetReviewScope, snapshot.workspacePlan(for: task)["task_branch"].validTaskBranch,
                  snapshot.targetReviewPins(projectID: projectID, taskID: taskID) != nil,
                  !WorkspaceIndex(snapshot).restoreHeld || body["decision"]["action"] == "stop",
                  task["workflow"]["family"] != "single_agent" ||
                    !body["decision"]["action"].oneOf("link", "cancel_link", "grant", "set_limit", "release_hold")
            else { return nil }
            return Self.reviewDigest(snapshot.targetReviewOwnerPins(body))
        }
        if isDelivery, let body {
            let task = snapshot.row("tasks", taskID), project = snapshot.row("projects", projectID)
            let target = body["target"]
            let plan = snapshot.workspacePlan(for: task)
            guard let action = DeliveryAction(rawValue: body["action"].text) else { return nil }
            let sharesInput = action.publishesInput && !plan["edits"].items.isEmpty
            guard plan["task_branch"].validTaskBranch, body["allow_input"].flag == sharesInput,
                  task.acceptedDeliveryTarget.sameDeliveryTarget(target), target["project_id"].matchesIdentifier(project["id"]),
                  project.has("repository_identity", "repository_path"), project["version"].nonnegative,
                  !snapshot.agentCheckTaskIDs.contains(taskID), snapshot["deliveries"].isArray, task["archived"] == false,
                  action.handlesExistingOperation || !WorkspaceIndex(snapshot).restoreHeld,
                  snapshot.taskEnd(for: task)?.hasIntent != true else { return nil }
            return Self.reviewDigest([body, project["repository_identity"], project["repository_path"], project["version"],
                                      task["title"], task["version"], task["active_attempt"], task["workflow"], task["lifecycle"],
                                      snapshot.workspacePlan(for: task), snapshot.delivery(for: target)])
        }
        if endsTask || redirectsDependency, let body {
            let task = snapshot.row("tasks", taskID), project = snapshot.row("projects", projectID)
            guard task["id"] == body["task_id"], task["project_id"] == project["id"],
                  task["version"] == body["expected_version"] else { return nil }
            if redirectsDependency {
                guard let pins = dependencyReview(in: snapshot, task: task) else { return nil }
                return Self.reviewDigest(pins + [project["id"], project["repository_identity"], project["queue_paused"]])
            }
            guard body["operation_id"].boundedIdentifier, let end = snapshot.taskEnd(for: task),
                  end.row["review_key"] == body["review_key"],
                  let pins = end.review(in: snapshot, task: task, project: project) else { return nil }
            if kind == "end_task" {
                guard end.phase == .available, body.fields["end_id"] == nil,
                      EndChoice(rawValue: body["choice"].text) != nil else { return nil }
            } else {
                guard end.phase == .held, body.fields["choice"] == nil, body["end_id"].matchesIdentifier(end.row["end_id"]),
                      body["operation_id"] != body["end_id"] else { return nil }
            }
            return Self.reviewDigest(pins + [body])
        }
        if draftIntake, let body {
            guard body["project_id"].text == projectID, snapshot.canAddTask(to: projectID) else { return nil }
            var pins = [body, snapshot.ideaProjectReview(projectID)]
            for collection in ["trip_checks", "profile_sets"] {
                pins.append(.array(snapshot[collection].items.filter { $0["project_id"].text == projectID }))
            }
            if body["schedule_id"].present {
                let scheduled = snapshot["recipe_schedules"].items.filter { $0["id"] == body["schedule_id"] }
                guard scheduled.count == 1, let row = scheduled.first, row.draftSchedule, row["archived"] == false,
                      row.matches(body, "project_id"), row["version"] == body["expected_version"] else { return nil }
                pins.append(row)
                if kind == "resume_recipe_schedule" {
                    guard row["paused"] == true, row["recipe_archived"] == false else { return nil }
                    return Self.reviewDigest(pins)
                }
            }
            let recipes = snapshot["task_recipes"].items.filter {
                $0["revision_id"] == body["recipe_revision_id"] && $0.matches(body, "project_id")
            }
            guard recipes.count == 1, let recipe = recipes.first, recipe["archived"] == false,
                  recipe["family"].oneOf("trip", "single_agent") else { return nil }
            if kind == "create_draft_from_recipe" {
                guard recipe["id"] == body["recipe_id"], recipe["version"] == body["expected_recipe_version"]
                else { return nil }
            }
            return Self.reviewDigest(pins + [recipe])
        }
        if ideaCommand != nil {
            guard taskID.isEmpty, let pins = ideaReview(in: snapshot, projectID: projectID),
                  var digest = Self.reviewDigest(pins) else { return nil }
            // SaveIdeas and DeleteIdea have no source on the wire. Keep it with their review after consumption.
            if let source = linkedEditSource(in: snapshot) {
                let encoder = JSONEncoder()
                encoder.outputFormatting = [.sortedKeys]
                guard let data = try? encoder.encode(source) else { return nil }
                digest.append(data)
            }
            return digest
        }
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
        if let branch = command.fields["starting_branch"], command["kind"] == "create_task" { pins.append(branch) }
        if command["kind"].oneOf("create_task", "set_queue_paused", "set_run_controls") {
            guard command["project_id"].text == projectID else { return nil }
            if queuesTask {
                guard !project["archived"].flag, !command.draftTitle.isEmpty, command.draftTitle.unicodeScalars.count <= 200,
                      command.hasValidDraftContent,
                      execution.first?.tripReady == true, !snapshot.activeTripSetup(for: project).isNull,
                      let roles = TeamPreset.choices(command["role_overrides"]),
                      TeamPreset.choices(project["settings"]["roles"]) == roles else { return nil }
            }
            if command["selection"]["family"] == "single_agent" && execution.isEmpty { return nil }
            if command["kind"].oneOf("set_queue_paused", "set_run_controls") {
                guard command["expected_version"] == project["version"] else { return nil }
                if !project["run_controls"].isNull { pins.append(project["run_controls"]) }
                let queued = snapshot["tasks"].items.filter {
                    $0["project_id"].text == projectID && $0["lifecycle"] == "ready" && !$0["archived"].flag
                }
                pins.append(.array(queued))
                pins.append(.array(queued.map { snapshot.workspacePlan(for: $0) }))
            }
        } else {
            let ticket = snapshot.row("tasks", taskID)
            guard command["task_id"].text == taskID, ticket["project_id"].text == projectID,
                  ticket["version"].nonnegative, ticket["version"] == command["expected_version"] else { return nil }
            if (ticket["workflow"]["family"] == "single_agent" || command["selection"]["family"] == "single_agent")
                && execution.isEmpty { return nil }
            pins += [ticket["id"], ticket["version"], ticket["lifecycle"], ticket["archived"], ticket["workspace_mode"],
                     ticket["workflow"], ticket["role_overrides"], ticket["role_settings"], ticket["active_attempt"]["id"]]
            let plan = snapshot.workspacePlan(for: ticket)
            if approvesWorkspace || queuesTask || startAction == .start ||
                (startAction == .withdraw && plan.fields["fresh_plan_parent"] != nil) {
                pins.append(plan)
            }
            if approvesWorkspace {
                guard snapshot.canReviewWorkspace(ticket), ticket["id"].matchesIdentifier(command["task_id"]),
                      !WorkspaceIndex(snapshot).restoreHeld else { return nil }
                pins += [command, ticket, snapshot.startRequest(for: taskID)]
            }
            if command["kind"] == "remove_dependency" {
                let old = snapshot.row("tasks", command["depends_on_task_id"].text)
                guard old["project_id"] == ticket["project_id"], ticket.dependencyIDs?.contains(old.id) == true,
                      old["lifecycle"] != "cancelled" || snapshot.taskEnd(for: old) != nil else { return nil }
                if snapshot.endBlocksWork(old) {
                    guard let change = dependencyReview(in: snapshot, task: ticket) else { return nil }
                    pins += change
                }
            }
            if queuesTask {
                let queue = TicketQueueState(task: ticket, project: project, decisions: snapshot["decisions"].items)
                guard ticket.isolatedTask, command["checkout_authorization"].isNull, queue.canQueue,
                      ticket.savedRunIssue(in: snapshot, project: project) == nil else { return nil }
            }
            if let startAction {
                let active = snapshot.startRequest(for: taskID)
                guard snapshot["start_requests"].isArray, ticket["id"].matchesIdentifier(command["task_id"]),
                      ticket.isolatedTask, ticket["archived"] == false,
                      ticket.fields["active_attempt"] == J.null,
                      !snapshot.agentCheckTaskIDs.contains(taskID) else { return nil }
                switch startAction {
                case .start:
                    guard active.isNull, ticket.startIssue(in: snapshot, project: project) == nil else { return nil }
                case .withdraw:
                    guard ticket["lifecycle"] == "ready", active["version"] == ticket["version"],
                          active["start_id"].boundedIdentifier else { return nil }
                }
                pins += [ticket["title"], ticket["description"], ticket["acceptance_criteria"],
                         ticket["task_access"], ticket["dependencies"], active["start_id"]]
            }
        }
        return Self.reviewDigest(pins)
    }

    static func reviewDigest(_ pins: [J]) -> Data? {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        guard let bytes = try? encoder.encode(pins) else { return nil }
        return Data(SHA256.hash(data: bytes))
    }

    var preparesProjectRuntime: Bool {
        kind == "trip" && body?["action"] == "prepare_runtime_admission" && body?["task_id"].isNull == true
    }
}

fileprivate enum FormJournalPhase: String, Codable {
    case preparing, refused, confirmed
}

struct PermissionInspection: Codable, Equatable {
    struct Setup: Codable, Equatable {
        let operation, project: String
        let runtimeTask: String?
    }

    let version: Int
    let mutation: UUID
    let identity: DesktopIdentity
    let operation, revision, selectedProject, selectedTask: String
    let request: String
    let reviewed: Int64
    let project, task, attempt, session, generation, epoch: String
    let setup: Setup?

    static let title = "Permission decision"
    static let detail = "Check the original request and its delivery. This decision cannot be resent."
    // Existing reviews are pins or a 32-byte digest followed by JSON. Byte 32 here cannot start JSON.
    private static let marker = Data("AgentPane.permission.inspection.".utf8) + Data([0xff])
    private static let size = 4096

    static func marked(_ data: Data) -> Bool {
        data.count != 32 && data.count != 64 && data.starts(with: marker)
    }

    func encoded() throws -> Data {
        let identifiers = [identity.instanceKey, identity.incarnation, operation, request, project, task,
                           attempt, session, generation, epoch]
        guard version == 1, reviewed >= 0, reviewed < Int64.max,
              let value = Int64(revision), value >= 0, String(value) == revision,
              identifiers.allSatisfy({ J.string($0).boundedIdentifier }),
              selectedProject.isEmpty || selectedProject == (setup?.project ?? project),
              selectedTask.isEmpty || selectedTask == (setup.map { $0.runtimeTask ?? "" } ?? task)
        else { throw DesktopError.storage }
        if let setup {
            guard J.string(setup.operation).boundedIdentifier, J.string(setup.project).boundedIdentifier,
                  setup.project != project, setup.runtimeTask.map({ J.string($0).boundedIdentifier }) ?? true
            else { throw DesktopError.storage }
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        var bytes = Self.marker
        bytes.append(try encoder.encode(self))
        guard bytes.count <= Self.size else { throw DesktopError.storage }
        bytes.append(Data(count: Self.size - bytes.count))
        return bytes
    }

    static func decode(_ bytes: Data) throws -> Self {
        guard bytes.count == size, let end = bytes.lastIndex(where: { $0 != 0 }),
              let value = try? JSONDecoder().decode(Self.self, from: bytes.prefix(through: end).dropFirst(marker.count)),
              try value.encoded() == bytes else { throw DesktopError.storage }
        return value
    }

    static func setupOwner(_ owner: AgentSession) -> Setup? {
        guard owner.isSetup else { return nil }
        return Setup(operation: owner.session["setup_operation_id"].text, project: owner.project.id,
                     runtimeTask: owner.ownerTaskID.isEmpty ? nil : owner.ownerTaskID)
    }

    private func currentRow(in snapshot: J, inspecting: Bool) -> J? {
        let row = snapshot.row("permission_requests", request)
        guard snapshot["incarnation"].matchesIdentifier(.string(identity.incarnation)),
              let current = Int64(snapshot["revision"].text), let original = Int64(revision), current >= original,
              row["id"].matchesIdentifier(.string(request)), row["project_id"].matchesIdentifier(.string(project)),
              row["task_id"].matchesIdentifier(.string(task)), row["attempt_id"].matchesIdentifier(.string(attempt)),
              row["session_id"].matchesIdentifier(.string(session)), row["role_generation_id"].matchesIdentifier(.string(generation)),
              let owner = snapshot.permissionOwner(row, inspecting: inspecting), setup == Self.setupOwner(owner),
              owner.session["transcript_epoch"].matchesIdentifier(.string(epoch)),
              let version = row["revision"].number, version >= reviewed else { return nil }
        return row
    }

    func matches(_ command: DesktopRequest, in snapshot: J) -> Bool {
        guard let body = command.body, command.operationID == operation, snapshot["revision"].text == revision,
              body["request_id"].matchesIdentifier(.string(request)), body["expected_revision"].number == reviewed,
              let row = currentRow(in: snapshot, inspecting: false) else { return false }
        return row["revision"] == body["expected_revision"]
    }

    func status(in snapshot: J) -> String {
        let unknown = "The original request can’t be verified. Check Needs you and History or refresh the service."
        guard let row = currentRow(in: snapshot, inspecting: true), let version = row["revision"].number else { return unknown }
        if !row["native_resolution"].isNull {
            guard row["state"] != "pending" || version == reviewed else { return unknown }
            return "The agent observed a native answer."
        }
        if row["actionable"].flag {
            guard version == reviewed, let deadline = row["deadline_at"].timestampDate else { return unknown }
            return deadline > Date() ? "The original request still awaits a decision." : "The decision deadline passed."
        }
        guard version > reviewed, row["state"] != "policy_denied", row["decided_at"].timestampDate != nil else { return unknown }
        let decision = row["state"] == "expired" ? "The decision expired." : "A decision was recorded."
        switch row["delivery_state"].text {
        case "not_reserved", "reserved", "deny_required": return decision + " Delivery is pending."
        case "unknown": return decision + " Delivery is unknown."
        case "delivered" where row["delivered_at"].timestampDate != nil:
            let response = row["reserved_behavior"] == "deny" ? "a denial" : "the response"
            return decision + " The service wrote and flushed \(response) to the local connection. " +
                "AgentPane can’t confirm that the agent received it."
        case "expired": return decision + " Delivery expired."
        case "not_delivered": return decision + " The response was not delivered."
        default: return unknown
        }
    }
}

// Inspect only envelope keys before decoding a request or repairing a form transition.
private struct JournalHeader: Decodable {
    enum Kind { case pending, forms }
    static let current = 6
    let kind: Kind
    let generation: Int

    private enum Legacy: String, CodingKey { case id, version }
    private struct Field: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { return nil }
    }

    init(from decoder: Decoder) throws {
        let count = try decoder.container(keyedBy: Field.self).allKeys.count
        let legacy = try decoder.container(keyedBy: Legacy.self)
        let pending = try decoder.container(keyedBy: SavedMutation.CodingKeys.self)
        if legacy.contains(.id) || pending.contains(.id) {
            kind = .pending
            if let data = try pending.decodeIfPresent(Data.self, forKey: .ticketReview), PermissionInspection.marked(data) {
                guard Set(pending.allKeys) == [.journalGeneration, .id, .savedAt, .identity, .revision, .projectID,
                                               .taskID, .operationID, .title, .detail, .ticketReview],
                      try pending.decode(Int.self, forKey: .journalGeneration) == Self.current else { throw DesktopError.storage }
            }
            if legacy.contains(.id) {
                guard count == pending.allKeys.count + 1, !pending.contains(.journalGeneration),
                      !pending.contains(.id), !pending.contains(.reviewerReplacement) else { throw DesktopError.storage }
                _ = try legacy.decode(UUID.self, forKey: .id)
                generation = 1
            } else {
                guard count == pending.allKeys.count else { throw DesktopError.storage }
                _ = try pending.decode(UUID.self, forKey: .id)
                generation = try pending.decode(Int.self, forKey: .journalGeneration)
                guard (3...Self.current).contains(generation) ||
                      (generation == 2 && !pending.contains(.reviewerReplacement))
                else { throw DesktopError.storage }
                if generation >= 3 {
                    guard try pending.allKeys.allSatisfy({ try !pending.decodeNil(forKey: $0) }),
                          pending.contains(.request) == pending.contains(.requestHash),
                          !pending.contains(.formPhase) || pending.contains(.formID),
                          !pending.contains(.formID) || pending.contains(.request) else { throw DesktopError.storage }
                    let identity = try pending.nestedContainer(keyedBy: Field.self, forKey: .identity)
                    guard Set(identity.allKeys.map(\.stringValue)) == ["instanceKey", "incarnation"] else {
                        throw DesktopError.storage
                    }
                    if pending.contains(.request) {
                        let request = try pending.nestedContainer(keyedBy: Field.self, forKey: .request)
                        guard Set(request.allKeys.map(\.stringValue)) == ["path", "body"] else { throw DesktopError.storage }
                    }
                }
            }
        } else {
            kind = .forms
            let forms = try decoder.container(keyedBy: DesktopForms.CodingKeys.self)
            if legacy.contains(.version) {
                guard count == 2, try legacy.decode(Int.self, forKey: .version) == 1 else { throw DesktopError.storage }
                generation = 1
            } else {
                generation = try forms.decode(Int.self, forKey: .journalGeneration)
                guard count == 3, (2...Self.current).contains(generation),
                      try forms.decode(Int.self, forKey: .version) == generation else { throw DesktopError.storage }
            }
            _ = try forms.nestedUnkeyedContainer(forKey: .records)
        }
    }

    func requireCurrent(_ expected: Kind) throws {
        guard kind == expected else { throw DesktopError.storage }
        guard generation == Self.current else { throw DesktopError.olderJournal }
    }
}

struct SavedMutation: Codable, Equatable {
    fileprivate enum CodingKeys: String, CodingKey {
        case journalGeneration, id = "mutationID", savedAt, formID, formPhase, identity, revision
        case projectID, taskID, operationID, title, detail, request, requestHash
        case draftVersion, schedulePaused, runtimeReview, ticketReview, paneGeneration, reviewerReplacement, deliveryScope
    }

    let journalGeneration: Int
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
    let deliveryScope: J?
    private let draftVersion: Int64?
    private let schedulePaused: Bool?
    private let runtimeReview: RuntimeReview?
    private let ticketReview: Data?
    let permissionInspection: PermissionInspection?
    private let paneGeneration: String?
    private let reviewerReplacement: J?

    fileprivate var planSource: J {
        guard let command = request?.ideaCommand else { return .null }
        if command["kind"] == "convert_chat_idea" { return command["source"] }
        guard command["kind"].oneOf("save_ideas", "delete_idea"), let ticketReview,
              (33...1024).contains(ticketReview.count),
              let source = try? JSONDecoder().decode(J.self, from: ticketReview.dropFirst(32)),
              source.validPlanSource else { return .null }
        return source
    }

    fileprivate var planThread: J? {
        if let command = request?.planCommand { return command["thread"] }
        let source = planSource
        return source.isNull ? nil : source["thread"]
    }

    fileprivate var hasDecisionPin: Bool { request?.decidesPlan == true && ticketReview?.count == 64 }

    fileprivate func matchesReviewedPlan(_ status: J) -> Bool {
        guard hasDecisionPin, let ticketReview, let pin = request?.decisionPin(status) else { return false }
        return pin == ticketReview.suffix(32)
    }

    init(from decoder: Decoder) throws {
        try JournalHeader(from: decoder).requireCurrent(.pending)
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        journalGeneration = JournalHeader.current
        id = try fields.decode(UUID.self, forKey: .id)
        savedAt = try fields.decodeIfPresent(Int64.self, forKey: .savedAt)
        formID = try fields.decodeIfPresent(UUID.self, forKey: .formID)
        formPhase = try fields.decodeIfPresent(FormJournalPhase.self, forKey: .formPhase)
        identity = try fields.decode(DesktopIdentity.self, forKey: .identity)
        revision = try fields.decode(String.self, forKey: .revision)
        projectID = try fields.decode(String.self, forKey: .projectID)
        taskID = try fields.decode(String.self, forKey: .taskID)
        operationID = try fields.decode(String.self, forKey: .operationID)
        title = try fields.decode(String.self, forKey: .title)
        detail = try fields.decode(String.self, forKey: .detail)
        request = try fields.decodeIfPresent(DesktopRequest.self, forKey: .request)
        guard request?.approvesWorkspace != true else { throw DesktopError.storage }
        requestHash = try fields.decodeIfPresent(Data.self, forKey: .requestHash)
        draftVersion = try fields.decodeIfPresent(Int64.self, forKey: .draftVersion)
        schedulePaused = try fields.decodeIfPresent(Bool.self, forKey: .schedulePaused)
        runtimeReview = try fields.decodeIfPresent(RuntimeReview.self, forKey: .runtimeReview)
        ticketReview = try fields.decodeIfPresent(Data.self, forKey: .ticketReview)
        paneGeneration = try fields.decodeIfPresent(String.self, forKey: .paneGeneration)
        reviewerReplacement = try fields.decodeIfPresent(J.self, forKey: .reviewerReplacement)
        deliveryScope = try fields.decodeIfPresent(J.self, forKey: .deliveryScope)
        guard request?.isPermissionDecision != true else { throw DesktopError.storage }
        if let ticketReview, PermissionInspection.marked(ticketReview) {
            let check = try PermissionInspection.decode(ticketReview)
            guard check.identity.instanceKey.utf8.elementsEqual(identity.instanceKey.utf8),
                  check.identity.incarnation.utf8.elementsEqual(identity.incarnation.utf8),
                  check.mutation == id, check.operation.utf8.elementsEqual(operationID.utf8), check.revision == revision,
                  check.selectedProject.utf8.elementsEqual(projectID.utf8), check.selectedTask.utf8.elementsEqual(taskID.utf8),
                  title == PermissionInspection.title, detail == PermissionInspection.detail, (savedAt ?? -1) >= 0
            else { throw DesktopError.storage }
            permissionInspection = check
        } else { permissionInspection = nil }
        if let deliveryScope {
            let target = deliveryScope["target"]
            if let prior = deliveryScope.fields["prior"] {
                guard deliveryScope["action"] == "cancel", prior.deliveryUUID,
                      UUID(uuidString: prior.text) != UUID(uuidString: operationID) else { throw DesktopError.storage }
            }
            guard deliveryScope.fields.count == (deliveryScope.fields["prior"] == nil ? 3 : 4),
                  deliveryScope["preview"].validWorkspaceKey,
                  DeliveryAction(rawValue: deliveryScope["action"].text) != nil, target.deliveryTargetValid,
                  target["task_id"].matchesIdentifier(.string(taskID)), target["project_id"].matchesIdentifier(.string(projectID)),
                  J.string(operationID).deliveryUUID, request == nil, requestHash == nil, formID == nil,
                  ticketReview?.count == 32 else { throw DesktopError.storage }
        }
        if request?.isDelivery == true { throw DesktopError.storage }
        if let request, request.isTargetReview {
            guard let body = request.body, body.validTargetReviewCommand,
                  body["target"]["task_id"].matchesIdentifier(.string(taskID)),
                  body["target"]["project_id"].matchesIdentifier(.string(projectID)), request.operationID == operationID,
                  ticketReview?.count == 32, requestHash?.count == 32, formID == nil, formPhase == nil,
                  draftVersion == nil, schedulePaused == nil, runtimeReview == nil, paneGeneration == nil,
                  !title.isEmpty, !detail.isEmpty else { throw DesktopError.storage }
        }
        if let request, request.chatCommand {
            guard request.closesChat, ticketReview?.count == 32, formID == nil, formPhase == nil,
                  draftVersion == nil, schedulePaused == nil, runtimeReview == nil, paneGeneration == nil
            else { throw DesktopError.storage }
        }
        if let request, request.setsCapacity {
            guard let body = request.body, body.validCapacityCommand, taskID.isEmpty,
                  body["project_id"].text.utf8.elementsEqual(projectID.utf8), body["operation_id"].text == operationID,
                  ticketReview?.count == 32, formID == nil, formPhase == nil, draftVersion == nil,
                  schedulePaused == nil, runtimeReview == nil, paneGeneration == nil else { throw DesktopError.storage }
        }
        if let request, request.resumesReviewCommit || request.cleansWorkspace {
            guard let command = request.body, request.cleansWorkspace ? command.validCleanupCommand : command.validReviewCommitCommand,
                  !projectID.isEmpty,
                  command["task_id"].matchesIdentifier(.string(taskID)), command["operation_id"].matchesIdentifier(.string(operationID)),
                  ticketReview?.count == 32, formID == nil, formPhase == nil, draftVersion == nil,
                  schedulePaused == nil, runtimeReview == nil, paneGeneration == nil else { throw DesktopError.storage }
        }
        if let request, request.setsStartingBranch || request.setsRepository {
            guard request.body?["project_id"].text == projectID, !projectID.isEmpty, taskID.isEmpty,
                  formID == nil, ticketReview?.count == 32 else { throw DesktopError.storage }
        }
        if let request, let command = request.planCommand {
            guard command.validPlanCommand, command["thread"]["project_id"].text == projectID, taskID.isEmpty,
                  request.operationID == operationID, formID == nil, ticketReview?.count == 32 || hasDecisionPin,
                  draftVersion == nil, schedulePaused == nil, runtimeReview == nil, paneGeneration == nil
            else { throw DesktopError.storage }
        }
        if let request, let command = request.ideaCommand {
            let saving = command["kind"] == "save_ideas"
            guard request.validIdeaCommand, taskID.isEmpty, saving == (formID != nil),
                  !saving || projectID.isEmpty, request.creationCommand == nil || !projectID.isEmpty,
                  ticketReview?.count == 32 || (request.creationCommand == nil && planSource.validPlanSource),
                  draftVersion == nil, schedulePaused == nil,
                  runtimeReview == nil, paneGeneration == nil else { throw DesktopError.storage }
            if let thread = planThread {
                let owner = saving ? (command["ideas"].items.first?["project_id"].text ?? "") : projectID
                guard thread["project_id"].text == owner,
                      !saving || command["ideas"].items.count == 1 else { throw DesktopError.storage }
            }
        }
        if let request, request.startAction != nil {
            guard !projectID.isEmpty, request.body?["task_id"].text == taskID, formID == nil,
                  ticketReview?.count == 32 || (request.startAction == .withdraw && ticketReview?.count == 64),
                  draftVersion == nil, schedulePaused == nil,
                  runtimeReview == nil, paneGeneration == nil else { throw DesktopError.storage }
        }
        if request?.kind == "replace_reviewer" {
            guard let reviewerReplacement, let command = request?.body, request?.path == "/api/command",
                  !projectID.isEmpty, command["task_id"].text == taskID, formID == nil,
                  draftVersion == nil, schedulePaused == nil, runtimeReview == nil, ticketReview == nil, paneGeneration == nil,
                  ReviewReplacement.matches(reviewerReplacement, command: command) else { throw DesktopError.storage }
        } else if reviewerReplacement != nil { throw DesktopError.storage }
        if request?.kind == "restart_resume" { _ = try restartRequest() }
    }

    fileprivate func restartRequest() throws -> DesktopRequest {
        guard let request, request.isRestartResume, request.operationID.utf8.elementsEqual(operationID.utf8),
              requestHash?.count == 32, formID == nil, formPhase == nil, ticketReview == nil,
              draftVersion == nil, schedulePaused == nil, runtimeReview == nil, paneGeneration == nil,
              reviewerReplacement == nil, deliveryScope == nil,
              let version = Int64(revision), version >= 0, String(version) == revision else { throw DesktopError.storage }
        try request.validateMutation()
        let envelope = try request.encoded(for: identity)
        guard requestHash == Data(SHA256.hash(data: envelope)) else { throw DesktopError.storage }
        return request
    }

    var recovery: DesktopRecovery {
        guard let request else { return .inspect }
        if request.decidesPlan && !hasDecisionPin { return .inspect }
        if request.needsWorkspaceSelection { return .inspect }
        if (request.ticketCommand != nil || request.draftIntake) && ticketReview == nil { return .inspect }
        if request.kind == "create_draft_from_recipe" && draftVersion == nil { return .inspect }
        if request.kind == "upsert_recipe_schedule" && schedulePaused == nil { return .inspect }
        if request.preparesProjectRuntime && runtimeReview == nil { return .inspect }
        if request.kind == "history_pane_open" && paneGeneration == nil { return .inspect }
        return request.recovery
    }

    init(identity: DesktopIdentity, revision: String, projectID: String, taskID: String,
         request: DesktopRequest, title: String, detail: String, snapshot: J = .null, paneGeneration: String? = nil,
         reviewedStatus: J? = nil, creationMode: DeliveryCreationMode? = nil) throws {
        guard !request.isCompatibilityChange else { throw DesktopError.unsupported }
        try request.validateMutation()
        if request.isRestartResume {
            guard let version = Int64(revision), version >= 0, String(version) == revision else { throw DesktopError.stale }
        }
        let payload = try request.encoded(for: identity)
        journalGeneration = JournalHeader.current
        id = UUID()
        savedAt = Int64(Date().timeIntervalSince1970)
        self.identity = identity
        self.revision = revision
        self.projectID = projectID
        self.taskID = taskID
        operationID = request.operationID
        if request.isPermissionDecision, let body = request.body {
            let row = snapshot.row("permission_requests", body["request_id"].text)
            guard snapshot["revision"].text == revision, snapshot["incarnation"].text == identity.incarnation,
                  row["id"].matchesIdentifier(body["request_id"]),
                  let reviewed = row["revision"].number, reviewed == body["expected_revision"].number,
                  let owner = snapshot.permissionOwner(row), paneGeneration == nil, reviewedStatus == nil, creationMode == nil
            else { throw DesktopError.stale }
            permissionInspection = PermissionInspection(
                version: 1, mutation: id, identity: identity, operation: operationID, revision: revision,
                selectedProject: projectID, selectedTask: taskID, request: row.id, reviewed: reviewed,
                project: row["project_id"].text, task: row["task_id"].text, attempt: row["attempt_id"].text,
                session: owner.id, generation: row["role_generation_id"].text, epoch: owner.session["transcript_epoch"].text,
                setup: PermissionInspection.setupOwner(owner))
        } else { permissionInspection = nil }
        if permissionInspection != nil {
            deliveryScope = nil
            self.title = PermissionInspection.title
            self.detail = PermissionInspection.detail
        } else if request.isDelivery, let body = request.body, let action = DeliveryAction(rawValue: body["action"].text) {
            guard let actionTitle = action.title(for: creationMode) else { throw DesktopError.stale }
            var scope: J = ["target": body["target"], "action": body["action"], "preview": body["preview"]]
            if action == .cancel { scope["prior"] = body["prior"] }
            deliveryScope = scope
            self.title = actionTitle
            if action == .cancel {
                self.detail = "Original operation · " + body["prior"].text + ". Check its outcome separately. This stop request cannot be resent."
            } else if creationMode == .pushOnly {
                self.detail = "Only the branch push was requested. Check request status before opening a pull request. This request cannot be resent."
            } else {
                self.detail = "Check the operation and accepted snapshot in Changes. This request cannot be resent."
            }
        } else {
            deliveryScope = nil
            self.title = title
            if request.chatCommand {
                self.detail = "Check request status and review Chat. This request cannot be resent."
            } else if request.setsStartingBranch, let branch = request.branchChoice {
                self.detail = "Starting branch · " + branch.text + "\nCheck the project default before making another request."
            } else if request.cleansWorkspace {
                self.detail = "Check task workspace storage and the original operation before deciding. Cleanup cannot be resent."
            } else if request.resumesReviewCommit {
                self.detail = "Check Local review commits on this task. The request cannot be resent."
            } else if request.approvesWorkspace {
                let branch = request.body?["starting_branch"].text ?? ""
                self.detail = (branch.isEmpty ? "" : "Starting branch · " + branch + "\n") +
                    "Check this task’s workspace setup and Start status before making another request."
            } else {
                self.detail = detail
            }
        }
        let retainRequest = request.recovery != .inspect || request.authorizesTaskAccess ||
            request.isRestartResume || request.setsRepository ||
            request.setsStartingBranch || request.resumesReviewCommit || request.cleansWorkspace || request.setsCapacity || request.isTargetReview
        self.request = retainRequest || request.closesChat ? request : nil
        requestHash = self.request == nil ? nil : Data(SHA256.hash(data: payload))
        let command = request.body ?? .null
        if request.kind == "replace_reviewer" {
            guard let binding = ReviewReplacement.reviewed(in: snapshot, projectID: projectID, taskID: taskID, command: command)
            else { throw DesktopError.stale }
            reviewerReplacement = binding
        } else { reviewerReplacement = nil }
        runtimeReview = request.preparesProjectRuntime ? try RuntimeReview(command: command, snapshot: snapshot) : nil
        var review = request.ticketReview(in: snapshot, projectID: projectID, taskID: taskID)
        if request.decidesPlan {
            // The wire command contains only the head. Pin the displayed content and ordered selection locally.
            guard let reviewedStatus, let pin = request.decisionPin(reviewedStatus) else { throw DesktopError.stale }
            review?.append(pin)
        }
        if request.startAction == .withdraw {
            // The Start row disappears on success. Keep an independent receipt pin after the full review digest.
            guard let pin = DesktopRequest.reviewDigest([command, .string(projectID), snapshot.startRequest(for: taskID)["start_id"]])
            else { throw DesktopError.stale }
            review?.append(pin)
        }
        if let permissionInspection {
            guard review == nil, self.request == nil, requestHash == nil else { throw DesktopError.storage }
            ticketReview = try permissionInspection.encoded()
        } else { ticketReview = review }
        if (request.startAction != nil || request.queuesTask || request.ideaCommand != nil || request.planCommand != nil || request.draftIntake ||
            request.endsTask || request.redirectsDependency || request.chatCommand || request.approvesWorkspace || request.isDelivery || request.isTargetReview ||
            request.setsCapacity || request.cleansWorkspace || request.resumesReviewCommit || request.setsRepository || request.branchChoice != nil ||
            request.kind == "remove_dependency") && ticketReview == nil {
            throw DesktopError.stale
        }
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

    fileprivate func matchesTaskScope(_ command: DesktopRequest, in snapshot: J) -> Bool {
        guard command.endsTask || command.redirectsDependency || command.approvesWorkspace || command.isDelivery || command.isTargetReview ||
                command.setsRepository || command.setsStartingBranch || command.resumesReviewCommit ||
                command.cleansWorkspace || command.setsCapacity, let ticketReview,
              command.operationID == operationID, snapshot["incarnation"].text == identity.incarnation else { return false }
        return command.ticketReview(in: snapshot, projectID: projectID, taskID: taskID) == ticketReview
    }

    fileprivate func matchingEnd(in snapshot: J, task: J) -> TaskEnd? {
        guard request == nil, requestHash == nil, ticketReview?.count == 32, deliveryScope == nil,
              formID == nil, formPhase == nil, draftVersion == nil, schedulePaused == nil,
              runtimeReview == nil, paneGeneration == nil,
              snapshot["incarnation"].matchesIdentifier(.string(identity.incarnation)),
              snapshot.row("projects", projectID)["id"].matchesIdentifier(.string(projectID)),
              task["id"].matchesIdentifier(.string(taskID)), task["project_id"].matchesIdentifier(.string(projectID)),
              let end = snapshot.taskEnd(for: task), end.row["end_id"].matchesIdentifier(.string(operationID))
        else { return nil }
        return end
    }

    fileprivate func matchesCapacityOwner(in snapshot: J) -> Bool {
        guard let request, request.setsCapacity, let body = request.body, let ticketReview,
              snapshot["incarnation"].text == identity.incarnation,
              let scope = snapshot.capacityReviewScope(body) else { return false }
        return DesktopRequest.reviewDigest(scope + [body]) == ticketReview
    }

    fileprivate func matchesTargetReviewOwner(in snapshot: J) -> Bool {
        guard let command = request?.body, request?.isTargetReview == true, let ticketReview else { return false }
        return DesktopRequest.reviewDigest(snapshot.targetReviewOwnerPins(command)) == ticketReview
    }

    fileprivate func matchesChatScope(_ command: DesktopRequest, in snapshot: J) -> Bool {
        guard command.chatCommand, let ticketReview, command.operationID == operationID,
              snapshot["incarnation"].text == identity.incarnation else { return false }
        return command.ticketReview(in: snapshot, projectID: projectID, taskID: taskID) == ticketReview
    }

    fileprivate func withdrawnDraft(in snapshot: J) -> Bool {
        guard let request, request.startAction == .withdraw, let body = request.body,
              ticketReview?.count == 64, body["operation_id"].text == operationID,
              snapshot["incarnation"].text == identity.incarnation, snapshot["start_requests"].isArray,
              snapshot.startRequest(for: taskID).isNull else { return false }
        let task = snapshot.row("tasks", taskID)
        return task["id"].matchesIdentifier(body["task_id"]) && task["project_id"].text == projectID &&
            task["version"].follows(body["expected_version"]) && task["lifecycle"] == "backlog" &&
            task["archived"] == false && task["workspace_mode"] == "isolated_worktree" &&
            task.fields["active_attempt"] == J.null && !snapshot.endBlocksWork(task)
    }

    fileprivate func ticketRetryBlock(in snapshot: J, replay: Bool = false) -> String? {
        guard let request, request.ticketCommand != nil || request.ideaCommand != nil || request.planCommand != nil || request.draftIntake else { return nil }
        guard let ticketReview else {
            return "We couldn’t verify the original task settings. Review the task before making a new request."
        }
        // A consumed version or tombstone permits only lookup by the original operation.
        if replay && planThread == nil && (request.ideaOutcomeVisible(in: snapshot) || withdrawnDraft(in: snapshot)) { return nil }
        if request.decidesPlan && !hasDecisionPin {
            return "The saved request lacks the original plan review. Check request status. It cannot be resent."
        }
        let expected = request.startAction == .withdraw || hasDecisionPin ? ticketReview.prefix(32) : ticketReview
        guard request.ticketReview(in: snapshot, projectID: projectID, taskID: taskID) == expected else {
            return "Task, project or queue settings changed. Check the task before making a new request."
        }
        return nil
    }

    fileprivate func replacementCurrent(in snapshot: J) -> Bool {
        guard let reviewerReplacement else { return true }
        guard let command = request?.body else { return false }
        return ReviewReplacement.reviewed(in: snapshot, projectID: projectID, taskID: taskID, command: command) == reviewerReplacement
    }

    // A file edit can change the root preview without advancing the service revision.
    fileprivate func teamGuidesCurrent(in snapshot: J) -> Bool {
        guard let request, request.kind == "trip", let body = request.body,
              body["action"].oneOf("save_setup_draft", "revise_setup_draft", "authorize_setup_probes", "adopt_installation")
        else { return true }
        let project = snapshot.row("projects", projectID)
        let adopting = body["action"] == "adopt_installation"
        let id = adopting ? project["trip"]["setup_operation_id"] : body["setup_operation_id"]
        let rows = snapshot["trip_setups"].items.filter {
            $0["project_id"].text == projectID && $0["setup_operation_id"] == id
        }
        if body["action"] == "authorize_setup_probes" {
            guard rows.count == 1, let setup = rows.first else { return false }
            return setup["proposal_hash"] == body["proposal_hash"] && !setup.hasStaleTeamGuides(in: project)
        }
        let proposal = body[adopting ? "configuration" : "proposal"]
        guard proposal.applicationTeamProposal else { return true }
        guard id.present, rows.count == 1, let setup = rows.first, project["version"] == body["expected_project_version"],
              proposal.matchesTeamRoot(setup["agents_file"]) else { return false }
        return !adopting || (setup["proposal"] == proposal && !setup.hasStaleTeamGuides(in: project))
    }

    fileprivate func writerActivationCurrent(in snapshot: J, reconciling: Bool = false) -> Bool {
        guard let command = request?.writerActivation else { return true }
        guard command["project_id"].text == projectID, command.has("admission_id", "probe_task_id", "attempt_id") else { return false }
        let execution = snapshot.workflowForProject(projectID)
        let rows = execution["admissions"].items.filter { $0["id"] == command["admission_id"] }
        guard rows.count == 1, let admission = rows.first, admission["state"].present,
              admission["probe_task_id"] == command["probe_task_id"] else { return false }
        // A committed activation can be reconciled only by its original receipt.
        guard admission["state"] == "pending" else { return reconciling }
        let probes = snapshot["tasks"].items.filter { $0["id"] == command["probe_task_id"] }
        let project = snapshot.row("projects", projectID)
        guard probes.count == 1, let probe = probes.first,
              case .current(let attempt) = PendingWriterAttempt(probe, admission: admission, project: project)
        else { return false }
        return attempt == command["attempt_id"]
    }

    fileprivate func localCheckCurrent(in snapshot: J, reconciling: Bool = false) -> Bool {
        guard let request, request.localCheck else { return true }
        let project = snapshot.row("projects", projectID)
        guard !project.id.isEmpty, !project["archived"].flag, let body = request.body else { return false }
        if request.kind == "workflow" {
            let command = body["command"]
            guard command["project_id"] == project["id"],
                  let execution = WriterScope.validatedExecution(snapshot, projectID: projectID) else { return false }
            let admission = execution.row("admissions", command["admission_id"].text)
            let pending = admission["state"] == "pending" && admission.fields["first_use_id"] == nil
            let activated = admission["state"] == "activated" && admission["first_use_id"].present
            guard pending || (reconciling && activated), admission.fields["probe_task_id"] == .null,
                  admission["prepared_scope_hash"].present,
                  execution["profiles"].items.contains(where: { $0["current_revision"]["id"] == admission["profile_revision_id"] }),
                  execution["configurations"].items.contains(where: { $0["id"] == admission["execution_config_revision_id"] })
            else { return false }
            if taskID.isEmpty { return execution["configurations"].items.first?["id"] == admission["execution_config_revision_id"] }
            let task = snapshot.row("tasks", taskID)
            return task["project_id"] == project["id"] && !task["archived"].flag && task["lifecycle"] == "backlog" &&
                task["workspace_mode"] == "isolated_worktree" && task["workflow"]["family"] == "single_agent" &&
                task["workflow"].matches(admission, "profile_revision_id", "execution_config_revision_id")
        }
        if body["action"] == "check_setup_locally" {
            let setups = snapshot["trip_setups"].items.filter {
                $0["project_id"] == project["id"] && $0["setup_operation_id"] == body["setup_operation_id"]
            }
            guard taskID.isEmpty, project["trip"]["setup_operation_id"] == body["setup_operation_id"],
                  setups.count == 1, let setup = setups.first else { return false }
            guard setup["proposal_hash"] == body["proposal_hash"], setup.fields["probe_attempt_id"] == .null else { return false }
            if setup["state"] == "draft" { return !setup.hasStaleTeamGuides(in: project) }
            return reconciling && setup["state"] == "preflight_complete" &&
                setupRoles.allSatisfy { setup.locallyCheckedRole($0) }
        }
        guard body["project_id"] == project["id"] else { return false }
        let role = body["role"].text
        if taskID.isEmpty { return body.fields["task_id"] == nil && project["version"] == body["expected_version"] }
        let task = snapshot.row("tasks", taskID)
        guard task["project_id"] == project["id"], !task["archived"].flag, !task["lifecycle"].oneOf("done", "cancelled"),
              task["workspace_mode"] == "isolated_worktree" else { return false }
        let setting = task.setting(role)
        if body.fields["task_id"] == nil {
            let chosen = TicketRole(setting["config"])
            return project["version"] == body["expected_version"] && chosen.complete &&
                chosen == TicketRole(project["settings"]["roles"][role])
        }
        return task["id"] == body["task_id"] && task["version"] == body["expected_version"] &&
            setting["revision"] == body["settings_revision"]
    }

    fileprivate func matchesDecision(_ receipt: J) -> Bool {
        guard let request, let command = request.body, receipt["decision"] == command,
              receipt["actor"] == "human_control" else { return false }
        guard let reviewerReplacement else { return request.kind == "progression" }
        let effect = receipt["effect"]
        return effect["replacement"] == reviewerReplacement && ReviewReplacement.matchesEffect(effect, command: command)
    }

    fileprivate func matchesReviewedResult(_ result: J, snapshot: J, replay: Bool) -> Bool {
        if let request, request.startAction == .withdraw, let body = request.body {
            let start = result["detail"]["start_id"]
            if let ticketReview, ticketReview.count == 64 {
                guard let pin = DesktopRequest.reviewDigest([body, .string(projectID), start]),
                      pin == ticketReview.suffix(32) else { return false }
                if replay && withdrawnDraft(in: snapshot) { return true }
            }
            return start.matchesIdentifier(snapshot.startRequest(for: taskID)["start_id"])
        }
        if let request, request.kind == "trip", let body = request.body, body["action"] == "revise_setup_draft" {
            return result.matchesSetupRevision(body["setup_operation_id"], projectID: projectID, in: snapshot, replay: replay)
        }
        if let request, request.localCheck, let body = request.body {
            if request.kind == "workflow" {
                let admission = snapshot.workflowForProject(projectID).row("admissions", body["command"]["admission_id"].text)
                return admission["state"] == "pending" || admission["first_use_id"] == result["detail"]["first_use_id"]
            }
            if body["action"] == "check_setup_locally" {
                guard let setup = snapshot["trip_setups"].items.first(where: {
                    $0["project_id"].text == projectID && $0["setup_operation_id"] == body["setup_operation_id"]
                }) else { return false }
                if setup["state"] == "draft" { return true }
                return result["detail"]["roles"].items.allSatisfy {
                    setup.selection($0["role"].text)["first_use_id"] == $0["first_use_id"]
                }
            }
        }
        if let reviewerReplacement { return result["detail"]["effect"]["replacement"] == reviewerReplacement }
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
}

enum DesktopFormKind: String, Codable {
    case ticket, setup, checkSuite, review, idea

    // Persist editable values only. Rebuild service evidence and consent from the live workspace.
    fileprivate func accepts(_ fields: J) -> Bool {
        guard !fields.fields.isEmpty, !fields.containsCredentials else { return false }
        if self == .review { return ReviewDraft(fields) != nil }
        if self == .idea { return fields.validIdeaForm }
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
            case (.ticket, "startingBranch"):
                guard fields["edit"] == "create", value.validStartingBranch else { return false }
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
            return "Draft saved in the project. Review the folder and starting commit before queueing. For separate work, open Workspace setup to check local commits."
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

    fileprivate var uncheckedIdeas: DesktopForm? {
        guard scope.kind == .idea else { return nil }
        let remaining = fields["rows"].items.filter { !$0["selected"].flag }
        guard !remaining.isEmpty else { return nil }
        var copy = self
        copy.intent = nil
        copy.fields = ["rows": .array(remaining)]
        return copy
    }

    fileprivate func hasTaskEdits(project: String, task: String, version: Int64?) -> Bool {
        scope.kind == .ticket && scope.projectID == project && !task.isEmpty && scope.taskID == task &&
            (intent != nil || (!fields.isNull && scope.taskVersion == version))
    }

    fileprivate func matches(_ request: DesktopRequest) -> Bool {
        guard let body = request.body, request.recovery == .resend else { return false }
        let command = request.kind == "workflow" ? body["command"] : body
        let project = command["project_id"].text == scope.projectID
        switch scope.kind {
        case .idea:
            return request.validIdeaCommand && command["kind"] == "save_ideas" &&
                command["ideas"] == .array(fields.selectedIdeas)
        case .ticket:
            if command["kind"].oneOf("create_task", "set_task_workflow") {
                guard command["selection"]["allow_parallel"].flag == fields["parallel"].flag,
                      !fields["main"].flag || !fields["parallel"].flag else { return false }
            }
            if scope.taskID.isEmpty {
                guard project, command["kind"] == "create_task" else { return false }
                if fields["main"].flag {
                    return command["selection"]["workspace_mode"] == "main_checkout" && command.fields["starting_branch"] == nil
                }
                guard command["selection"]["workspace_mode"] != "main_checkout" else { return false }
                if let branch = fields.fields["startingBranch"] { return branch.sameBranch(command["starting_branch"]) }
                return command.fields["starting_branch"] == nil
            }
            return command["task_id"].text == scope.taskID && command["expected_version"].number == scope.taskVersion
                && command["kind"].oneOf("update_task", "set_task_workflow", "set_role_settings", "add_dependency")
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
    enum CodingKeys: String, CodingKey {
        case journalGeneration, version = "formsVersion", records
    }

    let journalGeneration: Int
    let version: Int
    var records: [DesktopForm] = []

    init() {
        journalGeneration = JournalHeader.current
        version = JournalHeader.current
    }

    init(from decoder: Decoder) throws {
        try JournalHeader(from: decoder).requireCurrent(.forms)
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        journalGeneration = JournalHeader.current
        version = JournalHeader.current
        records = try fields.decode([DesktopForm].self, forKey: .records)
    }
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

    func load(_ key: String, checkForms: Bool = false, finishTransitions: Bool = true) async throws -> SavedMutation? {
        try await access(key) { directory in
            let files = try self.journalFiles(in: directory)
            guard files.retainedGeneration == nil else { throw DesktopError.olderJournal }
            let record = try files.pending.map { try self.decodeRequest($0, key: key) }
            if checkForms, let forms = files.forms { _ = try self.decodeForms(forms, in: directory) }
            if finishTransitions, let record, record.formPhase != nil {
                // A prior rename may have succeeded just before a failed sync.
                try self.sync(directory)
                try self.finishFormTransition(record, in: directory)
                return nil
            }
            return record
        }
    }

    func save(_ record: SavedMutation, form: DesktopForm? = nil, accessVersion reviewedTaskVersion: Int64? = nil) async throws {
        if let inspection = record.permissionInspection {
            guard form == nil, record.formID == nil, inspection.revision == record.revision else { throw DesktopError.storage }
        }
        try await access(record.identity.instanceKey) { directory in
            guard try self.current(directory, key: record.identity.instanceKey) == nil else { throw DesktopError.pending }
            guard record.formID == form?.id, record.formPhase == nil else { throw DesktopError.storage }
            let forms = try self.forms(in: directory)
            if record.planThread != nil, let command = record.request?.ideaCommand, command["idea_id"].present {
                guard !forms.records.contains(where: { $0.containsIdea(command["idea_id"].text) }) else {
                    throw DesktopError.stale
                }
            }
            // Inspection-only commands omit their payload. Check their reviewed version under the same lock as the forms.
            let queuesSaved = record.request?.kind == "make_ready" || record.request?.startAction == .start
            if let version = queuesSaved ? record.request?.body?["expected_version"].number : reviewedTaskVersion {
                guard !forms.records.contains(where: {
                    $0.hasTaskEdits(project: record.projectID, task: record.taskID, version: version)
                }) else { throw DesktopError.stale }
            }
            if var marked = form {
                guard marked.intent == nil, marked.scope.identity == record.identity,
                      marked.scope.projectID == record.projectID,
                      let request = record.request, marked.matches(request),
                      forms.records.contains(marked) else { throw DesktopError.stale }
                // Only the final replacement publishes a sendable request. A
                // preparing record proves the sender never left this lock.
                var preparing = record
                preparing.formPhase = .preparing
                try self.write(preparing, directory: directory)
                marked.intent = record.id
                try self.replaceForm(in: directory, previous: form, next: marked)
            }
            try self.write(record, directory: directory)
        }
    }

    private func write(_ record: SavedMutation, directory: URL) throws {
        try writeFile(record, directory: directory, name: "pending.json")
        guard try current(directory, key: record.identity.instanceKey) == record else { throw DesktopError.storage }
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
              request.recovery == .resend else { throw DesktopError.storage }
        let linked = try forms(in: directory).records.first { $0.id == id }
        if var form = linked, form.intent == record.id {
            guard form.scope.identity == record.identity, form.scope.projectID == record.projectID,
                  form.matches(request) else { throw DesktopError.storage }
            form.intent = nil
            try replaceForm(in: directory, previous: linked, next: phase == .confirmed ? form.uncheckedIdeas : form)
        } else {
            // The form write may already have finished before an interruption.
            let remainder = linked?.scope.kind == .idea && linked?.intent == nil && linked?.fields.selectedIdeas.isEmpty == true &&
                linked?.scope.identity == record.identity && request.ideaCommand?["kind"] == "save_ideas"
            guard (phase == .confirmed ? linked == nil || remainder : linked?.intent == nil) else { throw DesktopError.storage }
        }
        try unlinkPending(in: directory)
    }

    private func unlinkPending(in directory: URL) throws {
        guard Darwin.unlink(directory.appendingPathComponent("pending.json").path) == 0 else { throw DesktopError.storage }
        try sync(directory)
    }

    func remove(_ record: SavedMutation, resolution: Resolution = .unknown) async throws {
        try await access(record.identity.instanceKey) { directory in
            let key = record.identity.instanceKey
            guard try self.current(directory, key: key) == record else { throw DesktopError.storage }
            let forms = try self.forms(in: directory)
            if let id = record.formID, resolution != .unknown {
                let linked = forms.records.first { $0.id == id }
                guard linked?.intent == record.id, linked?.scope.identity == record.identity,
                      let request = record.request, linked?.matches(request) == true else { throw DesktopError.storage }
                var resolved = record
                resolved.formPhase = resolution == .confirmed ? .confirmed : .refused
                try self.write(resolved, directory: directory)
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

    private func journalFiles(in directory: URL) throws -> (pending: Data?, forms: Data?, retainedGeneration: Int?) {
        let pending = try readFile(directory, name: "pending.json")
        let forms = try readFile(directory, name: "forms.json")
        let decoder = JSONDecoder()
        let request = try pending.map { try decoder.decode(JournalHeader.self, from: $0) }
        let drafts = try forms.map { try decoder.decode(JournalHeader.self, from: $0) }
        guard request?.kind != .forms, drafts?.kind != .pending else { throw DesktopError.storage }
        if let request, let drafts, request.generation != drafts.generation {
            throw DesktopError.storage
        }
        let generation = request?.generation ?? drafts?.generation
        return (pending, forms, generation == JournalHeader.current ? nil : generation)
    }

    private func current(_ directory: URL, key: String) throws -> SavedMutation? {
        guard let bytes = try readFile(directory, name: "pending.json") else { return nil }
        return try decodeRequest(bytes, key: key)
    }

    private func decodeRequest(_ bytes: Data, key: String) throws -> SavedMutation {
        let saved = try JSONDecoder().decode(SavedMutation.self, from: bytes)
        guard saved.identity.instanceKey == key, !saved.identity.incarnation.isEmpty,
              (saved.request == nil) == (saved.requestHash == nil) else { throw DesktopError.storage }
        if saved.permissionInspection != nil, !DesktopRequest.targetReviewIntegers(bytes) { throw DesktopError.storage }
        if let request = saved.request {
            if request.isTargetReview, !DesktopRequest.targetReviewIntegers(bytes) { throw DesktopError.storage }
            if request.historicalDelivery {
                guard request.body?["target"]["project_id"].text == saved.projectID,
                      request.body?["target"]["task_id"].text == saved.taskID else { throw DesktopError.storage }
            } else if let command = request.writerActivation, request.recovery == .inspect {
                // An earlier journal may identify only the admission. Never fill in a newer result.
                guard request.body?.fields.count == 2, command.fields.count == 4,
                      command.has("operation_id", "admission_id", "project_id"), request.operationID.utf8.count <= 128,
                      command["project_id"].text == saved.projectID else { throw DesktopError.storage }
            } else {
                try request.validateMutation()
            }
            let payload = try request.encoded(for: saved.identity)
            guard request.operationID == saved.operationID, request.body?.containsCredentials == false,
                  saved.requestHash == Data(SHA256.hash(data: payload)) else { throw DesktopError.storage }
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
        if let pending = try readFile(directory, name: "pending.json") {
            try JSONDecoder().decode(JournalHeader.self, from: pending).requireCurrent(.pending)
        }
        guard let bytes = try readFile(directory, name: "forms.json") else { return DesktopForms() }
        return try decodeForms(bytes, in: directory)
    }

    private func decodeForms(_ bytes: Data, in directory: URL) throws -> DesktopForms {
        let file = try JSONDecoder().decode(DesktopForms.self, from: bytes)
        var ids = Set<UUID>()
        guard file.records.count <= 100, file.records.allSatisfy({ form in
            let scope = form.scope
            let validOwner = scope.kind == .idea
                ? scope == DesktopForm.Scope.ideas(scope.identity)
                : !scope.projectID.isEmpty && !scope.repository.isEmpty && !scope.path.isEmpty
            return ids.insert(form.id).inserted && scope.identity.instanceKey == directory.lastPathComponent
                && !scope.identity.incarnation.isEmpty && validOwner && scope.projectVersion >= 0 && scope.kind.accepts(form.fields)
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

    // Preview cannot create a journal or lock. The service rechecks both byte digests under its lock.
    func workspaceJournals(_ key: String, expected: SavedMutation?, checkRequest: Bool) throws -> WorkspaceJournals {
        try Self.queue.sync {
            let directory = try menuDirectory(for: key, create: false)
            let (pending, forms, retainedGeneration) = try journalFiles(in: directory)
            if retainedGeneration == nil {
                let saved = try pending.map { try decodeRequest($0, key: key) }
                if checkRequest && (saved != expected || saved?.formPhase != nil) { throw DesktopError.pending }
                if let forms { _ = try decodeForms(forms, in: directory) }
            } else if checkRequest {
                throw DesktopError.olderJournal
            }
            func digest(_ bytes: Data?) -> String {
                guard let bytes else { return "absent" }
                return SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
            }
            return WorkspaceJournals(pending: digest(pending), forms: digest(forms),
                                     retainedGeneration: retainedGeneration)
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

    func menuDirectory(for key: String, create: Bool = true) throws -> URL {
        guard key.utf8.count == 64, key.allSatisfy({ $0.isHexDigit }) else { throw DesktopError.storage }
        var directory = self.root
        var parent = stat()
        guard lstat(directory.path, &parent) == 0, parent.st_mode & S_IFMT == S_IFDIR,
              parent.st_uid == getuid() else { throw DesktopError.storage }
        for component in ["AgentPane", "Menu", key] {
            directory.appendPathComponent(component, isDirectory: true)
            if create && Darwin.mkdir(directory.path, 0o700) != 0 && errno != EEXIST { throw DesktopError.storage }
            var info = stat()
            // The host shares AgentPane with Instances and Services. Menu and its journals are private.
            let forbidden: mode_t = component == "AgentPane" ? 0o022 : 0o077
            let found = lstat(directory.path, &info)
            if !create, found != 0, errno == ENOENT { continue }
            guard found == 0, info.st_mode & S_IFMT == S_IFDIR,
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
    var navigation: UUID? = nil

    static func fingerprint(_ target: J) -> String? {
        guard target.destination != nil else { return nil }
        return digest(target)
    }

    static func digest(_ target: J) -> String? {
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
    var attentionID: String?
    var queue: QueueFocus?
}

@MainActor
final class ActiveDeliveryStop: ObservableObject {
    enum Phase {
        case available(String), checking, confirm(J), sent(String)
    }

    @Published private(set) var phase = Phase.available("")
    let delivery: DeliveryReview
    let saved: SavedMutation
    private let binding: DesktopBinding

    fileprivate init(delivery: DeliveryReview, saved: SavedMutation, binding: DesktopBinding) {
        self.delivery = delivery
        self.saved = saved
        self.binding = binding
    }

    func current(_ model: DesktopModel) -> Bool {
        guard model.activeDeliveryStop === self, model.busy, model.pending == saved,
              model.binding == binding, model.deliveryClient?.identity == saved.identity,
              model.confirmation == nil, let scope = saved.deliveryScope,
              scope["action"].text == delivery.action.rawValue, scope["preview"] == delivery.preview["preview"],
              scope["target"].sameDeliveryTarget(delivery.preview["target"]),
              saved.operationID == delivery.command["operation_id"].text else { return false }
        return delivery.matches(delivery.command, model: model)
    }

    func keepRunning() {
        if case .confirm = phase { phase = .available("") }
    }

    func check(_ model: DesktopModel, confirming: Bool) {
        guard current(model), let client = model.deliveryClient else { return }
        if confirming, let event = NSApp?.currentEvent, event.type == .keyDown || event.type == .keyUp,
           event.keyCode == 36 || event.keyCode == 76 { return }
        let reviewed: J?
        switch phase {
        case .available where !confirming: reviewed = nil
        case .confirm(let preview) where confirming: reviewed = preview
        default: return
        }
        phase = .checking
        Task {
            let target = delivery.preview["target"]
            var query = target.localDeliveryQuery
            query["live"] = true
            do {
                guard current(model) else { return }
                let active = try await client.read("/api/delivery/preview", body: query)
                guard current(model), !Task.isCancelled else { return }
                let stop = DeliveryReview(comparison: delivery.comparison, draft: delivery.draft,
                                          preview: active, action: .cancel).command
                guard active["operation_id"].text == saved.operationID, active["actions"] == ["cancel"],
                      active["selected_input"] == delivery.preview["selected_input"],
                      ["repository", "branch", "target_branch", "base", "head"].allSatisfy({ key in
                          active[key].isNull || active[key].text.utf8.elementsEqual(delivery.preview[key].text.utf8)
                      }),
                      active.permitsDelivery(stop), active.excludesPrivateInputs(of: model.state.workspacePlan(for: model.task))
                else { throw DesktopError.stale }
                guard var expected = reviewed else {
                    phase = .confirm(active)
                    return
                }
                expected["progress"] = active["progress"]
                guard let digest = DesktopRequest.reviewDigest([expected]), DesktopRequest.reviewDigest([active]) == digest
                else { throw DesktopError.stale }
                // The original operation owns the journal and final refresh. Never retry a stop.
                phase = .sent("Requesting stop…")
                let receipt = try? await client.send(DesktopRequest(path: "/api/delivery/command", body: stop))
                guard current(model), !Task.isCancelled else { return }
                let note = receipt == nil ? "Stop request unconfirmed." : "Stop requested. Work may have continued."
                phase = .sent(note)
                let snapshot = try? await client.read("/api/state")
                guard current(model), !Task.isCancelled, let snapshot,
                      snapshot["incarnation"].text == saved.identity.incarnation,
                      snapshot.row("projects", saved.projectID).matches(model.project, "repository_identity", "repository_path")
                else { return }
                let status = snapshot.delivery(for: target)
                guard status["operation_id"].text == saved.operationID else { return }
                phase = .sent(note + " Original operation · " + status.deliveryLabel)
            } catch {
                guard current(model), !Task.isCancelled else { return }
                phase = .available("Couldn’t verify that this operation can still stop. No stop request was sent.")
            }
        }
    }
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
    fileprivate var stopRecovery: StopRecovery?
    fileprivate var chatPreview: J?
    fileprivate var workspacePreview: J?
    fileprivate var commitPreview: J?
    fileprivate var cleanupPreview: J?
    fileprivate var delivery: DeliveryReview?
    fileprivate var targetOffer: Data?
    fileprivate var replacementRemoteRetry: J?

    var approvesWorkspace: Bool { workspacePreview != nil }
    var reviewsStartingBranch: Bool {
        switch action {
        case .send(let request, _, _, _, _): return request.branchChoice != nil
        case .recover(let saved): return saved.request?.branchChoice != nil
        default: return false
        }
    }
    var requiresExplicitConfirmation: Bool {
        if case .remove(let saved) = action, saved.request?.cleansWorkspace == true || saved.planThread != nil { return true }
        if authorizesReviewerReplacement || chatDestructive || forceStop || approvesWorkspace || replacementRemoteRetry != nil ||
            cleanupPreview != nil || commitPreview != nil || reviewsStartingBranch || reviewsDelivery || authorizesTaskAccess { return true }
        switch action {
        case .send(let request, let saved, _, _, _):
            return saved.planThread != nil || request.setsCapacity || request.setsRepository || request.kind == "make_ready" ||
                request.kind == "set_queue_paused"
        case .recover(let saved):
            return saved.planThread != nil || saved.request?.startAction == .start || saved.request?.queuesTask == true ||
                saved.request?.kind == "set_queue_paused"
        default: return false
        }
    }
    var reviewsDelivery: Bool {
        if case .remove(let saved) = action { return saved.deliveryInspectionTarget != nil || saved.request?.isTargetReview == true }
        if case .stopTarget = action { return true }
        return delivery != nil || targetOffer != nil
    }

    fileprivate mutating func rebindWriter(to revision: String) {
        guard writerControl != nil, case .send(let request, var saved, nil, let validate, let success) = action else { return }
        saved.revision = revision
        binding.revision = revision
        action = .send(request, saved, nil, validate, success)
    }

    var isDestructive: Bool {
        switch action {
        case .discardDraft, .remove, .stopTarget: return true
        case .send(let request, let saved, _, _, _):
            return (saved.planThread != nil && request.ideaCommand?["kind"] == "delete_idea") ||
                request.cleansWorkspace || request.endsTask || changesDependency || chatDestructive || request.ticketCommand?["kind"] == "delete_draft_task"
                || ["cmux_discard_unknown", "force_stop_exact_process"].contains(request.kind)
                || (request.path == "/api/ledger/memory" && request.body?["change"]["action"] == "clear")
                || request.isDelivery || request.isTargetReview
        case .recover: return false
        }
    }

    var authorizesTaskAccess: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.authorizesTaskAccess
    }

    var endsTask: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.endsTask
    }

    var changesDependency: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.redirectsDependency || request.kind == "remove_dependency"
    }

    var chatDestructive: Bool {
        guard case .send(let request, _, _, _, _) = action, request.chatCommand, let body = request.body else { return false }
        return body["kind"].oneOf("close", "delete_recording") || body["trim_key"].present
    }

    var forceStop: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.kind == "force_stop_exact_process"
    }

    var retryingEnd: Bool {
        guard case .send(let request, _, _, _, _) = action else { return false }
        return request.kind == "retry_end_task"
    }

    var authorizesReviewerReplacement: Bool {
        switch action {
        case .send(let request, _, _, _, _): return request.kind == "replace_reviewer"
        case .recover(let saved): return saved.request?.kind == "replace_reviewer"
        default: return false
        }
    }

    fileprivate enum Action {
        case stopTarget(SavedMutation, J)
        case send(DesktopRequest, SavedMutation, DesktopForm?, ((J) -> Bool)?, ((J) -> Void)?)
        case recover(SavedMutation)
        case remove(SavedMutation)
        case discardDraft
    }
}

enum DesktopProviderTab: String, CaseIterable {
    case overview = "Overview"
    case usage = "Usage"
}

struct TicketFilters {
    var queue = QueueFilters()
    var taskList = TaskListSection.board
    var automation = AutomationSection.notes
    var taskTab = TaskTab.overview
    var settingsTab: String?
    var boardSearch = ""
    var globalSearch = ""
    var draftSearch = ""
    var needsAttention = false
    var workflow = ""
    var highPriority = false

    var showsWholeBoard: Bool { taskList == .board && workflow.isEmpty && !highPriority && boardSearch.isEmpty && !needsAttention }

    func showsSameBoard(as other: TicketFilters) -> Bool {
        taskList == other.taskList && workflow == other.workflow && highPriority == other.highPriority &&
            boardSearch == other.boardSearch && needsAttention == other.needsAttention
    }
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
    let settings: FocusSettingsSection
    let identity: DesktopIdentity?
    let binding: DesktopBinding
    let workspaceProject, repository: String
    let queueRepository, queueAttempt: J?
    let session: J
    let providerTab: DesktopProviderTab
    let history: HistorySelection
    let diagnostics: DiagnosticsView.Section?
    let sessionTab: Int?
    let projectPanel: String
}

struct RestartRequestStatus: Equatable {
    fileprivate let mutationID: UUID
    fileprivate let requestHash: Data?
    let operationID: String
    let sessionIDs: [String]
    let historical: Bool
    let result: J

    fileprivate init(_ saved: SavedMutation, reader: DesktopIdentity?, result: J = .null) {
        mutationID = saved.id
        requestHash = saved.requestHash
        operationID = saved.operationID
        sessionIDs = saved.request?.body?["session_ids"].items.map(\.text) ?? []
        historical = reader != nil && reader != saved.identity
        self.result = result
    }

    var outcomes: [J] {
        if result.isNull { return sessionIDs.map { ["session_id": .string($0), "state": "unconfirmed"] } }
        return result["outcomes"].items
    }

    var unresolvedIDs: [String] {
        if result.isNull || historical { return sessionIDs }
        return outcomes.filter {
            $0["state"].oneOf("admitting", "stale_outcome_ignored") || $0["delivery"] == "uncertain_or_delivered"
        }.map { $0["session_id"].text }
    }

    var confirmed: Bool { !historical && !result.isNull && unresolvedIDs.isEmpty }
}

@MainActor
final class DesktopModel: ObservableObject {
    @Published private(set) var savedProgress: [RunProgress] = []
    @Published private(set) var progressUnavailable = false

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
    var preparingCreation: (origin: DesktopIdentity, project: String, task: String, version: J,
                            selection: J, startingBranch: J?, fullAccess: Bool, choices: TaskChoices?, savesOnly: Bool)?
    @Published var folderReview: TicketFolderReview?
    @Published private(set) var workspaceSetup: WorkspaceSetupDraft?
    @Published var pendingTeamRole: (project: String, role: String, configuration: J)?
    @Published private(set) var state: J = .null {
        didSet { workspaceIndex = WorkspaceIndex(state) }
    }
    private(set) var workspaceIndex = WorkspaceIndex(.null)
    @Published private(set) var workspaceProjectID = "" {
        didSet { if workspaceProjectID != oldValue { selectionChanged() } }
    }
    @Published var ticketFilters = TicketFilters() {
        didSet { if !ticketFilters.showsSameBoard(as: oldValue) { selectionChanged() } }
    }
    private var boardVisibility = BoardVisibility()
    @Published private(set) var boardConfirmation: BoardConfirmation?
    // The newest revision known to exist, including one confirmed without replacing the full state.
    private var boardFloor: Int64 = 0
    private var boardTask: Task<Void, Never>?
    private var boardToken: String?
    private var nextBoardNotice: BoardNotice?
    private var boardOpening: BoardOpening?
    private var boardUnsupported = false
    private var latestRequirement: BoardRequirement?
    private var loadingRequirement: BoardRequirement?
    private var invalidations = 0
    // The click or alert already passed to a second read, which must settle it.
    private var handedOverRequest: UUID?
    private var retriedFailure = false
    private var stampRecheck: BoardStampRecheck?
    private(set) var fullLoad: (uptime: TimeInterval, time: Date)?
    // Bindings compare values, so they cannot detect a selection that left and came back.
    private(set) var selectionEpoch = UUID()
    // Loading or clearing state can move the selection. Only a person's navigation outranks an alert.
    private(set) var navigationID = UUID()
    private var followsService = false
    var managedDataDirectory: String?
    weak var chatKeyboard: ChatTerminal?
    var mobileClient: NativeClient? {
        guard !readOnly, problem == nil, !state.isNull else { return nil }
        return client
    }
    // Keep acknowledged turns pending across view switches, without retaining the message.
    var chatReplyCursors: [ChatTarget: Int64] = [:]
    var chatPlanEdits: [String: J] = [:]
    let chatWorkspace = ChatWorkspaceReview()
    var planClient: NativeClient? { state.planSupported && !reconnecting && !readOnly ? client : nil }
    @Published var chatTarget: ChatTarget? {
        willSet { if newValue != chatTarget { chatKeyboard?.handBack() } }
    }
    var chatClient: NativeClient? {
        guard !readOnly, !state["chat"].isNull, !reconnecting else { return nil }
        return client
    }
    var deliveryClient: NativeClient? {
        guard !readOnly, !reconnecting, state["deliveries"].isArray else { return nil }
        return client
    }
    private var keyboardWarning: String {
        page == .chat ? "Disconnect the terminal before leaving this chat." : "Choose Finish typing before leaving this session."
    }
    @Published var terminalOwner = "" {
        didSet {
            if !terminalOwner.isEmpty { queueFind = nil }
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
    @Published var requestedDraftList: String?
    @Published var requestedAutomationSection: AutomationSection?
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
    @Published private(set) var queueFocus: QueueFocus? {
        didSet {
            queueFind = nil
            selectInitialRequest = false
            if queueFocus != oldValue { selectionChanged() }
        }
    }
    @Published var queueFind: QueueFindRequest?
    var selectInitialRequest = false
    @Published private(set) var settingsSection = FocusSettingsSection.service
    var returnPage: DesktopPage? { returnRoutes.last?.binding.page }
    var watchingTask: Bool {
        guard page == .sessions, let previous = returnRoutes.last?.binding, previous.queue == nil else { return false }
        return previous.page == .inbox && !taskID.isEmpty && previous.task == taskID && previous.project == projectID
    }

    var visibleProjectID: String {
        switch page {
        case .board: return workspaceProjectID
        case .inbox where queueFocus != nil: return workspaceProjectID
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
            return WorkspaceTicket(task: task, project: project, sessions: sessions, action: .null,
                                   end: state.taskEnd(for: task), deliveries: state["deliveries"].items)
        }
        return workspaceIndex.byProject[projectID]?.first { $0.id == taskID }
    }

    @Published private(set) var busy = false
    @Published private(set) var refreshing = false
    @Published private(set) var showingRefresh = false
    @Published private(set) var page = DesktopPage.overview {
        didSet {
            if oldValue != page {
                if oldValue == .chat { chatTarget = nil }
                if oldValue == .inbox { queueFocus = nil }
                if oldValue == .overview { settingsSection = .service }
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
                if oldValue == .automation {
                    requestedAutomationSection = nil
                    ticketFilters.automation = .notes
                }
                if oldValue == .diagnostics { diagnosticSection = nil }
                if oldValue == .tickets {
                    ticketFilters.settingsTab = nil
                    choosingTaskProject = false
                    requestedDraftList = nil
                    ledgerCitation = nil
                    editingTicketID = nil
                }
                selectionChanged()
            }
        }
    }
    @Published private(set) var target: J = .null {
        didSet { if target != oldValue { selectionChanged() } }
    }
    @Published private(set) var pending: SavedMutation?
    @Published private(set) var lastResumeRequest: RestartRequestStatus?
    var pendingRestart: RestartRequestStatus? {
        guard let pending, pending.request?.isRestartResume == true else { return nil }
        if let lastResumeRequest, lastResumeRequest.mutationID == pending.id,
           lastResumeRequest.requestHash == pending.requestHash { return lastResumeRequest }
        return RestartRequestStatus(pending, reader: identity)
    }
    @Published private(set) var activeDeliveryStop: ActiveDeliveryStop?
    private var targetOffer: (route: DesktopBinding, identity: DesktopIdentity, pins: Data, digest: Data)?
    private var targetReadID = UUID()
    @Published private var stoppingTarget: UUID?
    @Published private var runningTarget: UUID?
    private struct DeferredResolution: Equatable {
        let saved: SavedMutation
        let outcome: DesktopJournal.Resolution
        let creation: TicketCreation?
    }
    private var deferredResolution: DeferredResolution?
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
    @Published private(set) var hasOlderJournal = false
    @Published private(set) var formsAvailable = false
    @Published private(set) var confirmedForm: DesktopForm.Confirmation?
    @Published private var localForms: [DesktopForm] = []
    @Published private(set) var editingIdeaID: UUID?
    var newIdeaRowID: String?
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
            if page == .chat { chatTarget = nil }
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
            selectionChanged()
        }
    }
    @Published var taskID = "" {
        didSet {
            guard taskID != oldValue else { return }
            targetOffer = nil
            if page == .history { history.selectTask(taskID) }
            if page == .tickets { ticketFilters.settingsTab = nil }
            clearLessonNavigation()
            clearReceipt()
            clearTarget()
            sessionID = ""
            if task["project_id"].present && projectID != task["project_id"].text { projectID = task["project_id"].text }
            selectionChanged()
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
                selectionChanged()
            }
        }
    }

    var task: J { state.row("tasks", taskID) }
    var project: J { state.row("projects", projectID) }
    var hasDraft: Bool { workspaceSetup != nil || editingIdeaID != nil || ticketHasEdits || editedForm != nil || !dirtyForms.isEmpty }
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
        if let pending, pending.recovery == .resend, let request = pending.request,
           request.blocksWorkspaceEffect(in: state, taskID: pending.taskID, projectID: pending.projectID) {
            return request.workspaceResendNotice(in: state)
        }
        if let pending, let thread = pending.planThread {
            guard planClient != nil, !workspaceIndex.restoreHeld, formsAvailable, terminalOwner.isEmpty,
                  ChangesWindow.editing == nil, visibleProjectID.isEmpty || visibleProjectID == thread["project_id"].text else {
                return "Return to the original project and finish open work before resending."
            }
            return pending.ticketRetryBlock(in: state)
        }
        if let pending, pending.request?.ideaCommand != nil {
            if !formsAvailable || !terminalOwner.isEmpty || ChangesWindow.editing != nil {
                return "Finish open work and check local storage before resending."
            }
            return pending.ticketRetryBlock(in: state, replay: true)
        }
        if let pending, pending.request?.ticketCommand != nil || pending.request?.draftIntake == true {
            guard pending.projectID == projectID else { return "Select the original project to review this request." }
            if let action = pending.request?.startAction {
                guard taskID == pending.taskID, task["project_id"].text == projectID else {
                    return "Select the original task to review this request."
                }
                if let issue = taskStartBlock(action, recovering: true) { return issue }
            }
            if let block = pending.ticketRetryBlock(in: state, replay: true) { return block }
        }
        guard let pending, pending.recovery == .resend, let request = pending.request else { return nil }
        if request.conflictsWithEnd(in: state) { return "This task is ending or has ended. Check its history before removing the saved request." }
        if !pending.writerActivationCurrent(in: state, reconciling: true) {
            return "The saved approval no longer matches the agent check or starting commit. Check History and review the current result in Project setup."
        }
        if request.localCheck {
            guard pending.projectID == projectID, pending.taskID.isEmpty || pending.taskID == taskID else {
                return "Select the original project and task to review this local check."
            }
            guard pending.localCheckCurrent(in: state, reconciling: true) else {
                return "The saved check no longer matches the current settings. Review Project setup and History before starting another check."
            }
        }
        if request.kind == "progression" || request.kind == "replace_reviewer" {
            guard pending.projectID == projectID, pending.taskID == taskID, task["project_id"].text == projectID else {
                return "Select the original project and task to check this decision."
            }
            let decisions = task["active_attempt"]["progression"]["decisions"].items
            if request.kind == "replace_reviewer" {
                if decisions.contains(where: pending.matchesDecision) {
                    return "The replacement was reserved. Check review history before clearing the saved request."
                }
                guard page == .decisions, DecisionContext(self).targetMatches else {
                    return "Open Decisions for this task before reviewing the saved replacement."
                }
                guard pending.replacementCurrent(in: state) else {
                    return "This reviewer or handoff changed. Check review history and inspect the current offer before consenting again."
                }
            }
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
            if scope.kind == .ticket && form.fields["main"].flag { return retiredCheckoutNotice }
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
    private var alertRequest: UUID?
    private var declinedAlert = false
    private(set) var targetAttentionID: String?
    var preparationRoute: DesktopBinding {
        var route = binding
        route.revision = ""
        return route
    }

    var binding: DesktopBinding {
        DesktopBinding(generation: generation, freshness: freshness, revision: state["revision"].text, page: page,
                       project: projectID, task: taskID, session: sessionID, target: target,
                       attentionID: targetAttentionID, queue: queueFocus)
    }

    init(journal: DesktopJournal = DesktopJournal()) { self.journal = journal }

    private func formScope(_ kind: DesktopFormKind, taskID: String) -> DesktopForm.Scope? {
        if kind == .idea {
            guard let identity, !readOnly, taskID.isEmpty, state["incarnation"].text == identity.incarnation else { return nil }
            return .ideas(identity)
        }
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

    var ideaForms: [DesktopForm] {
        localForms.filter { $0.scope.kind == .idea && $0.scope.identity.instanceKey == identity?.instanceKey }
    }

    var editingIdea: DesktopForm? { ideaForms.first { $0.id == editingIdeaID } }

    func openIdea(_ fields: J, resuming form: DesktopForm? = nil, newRow: Bool = false) {
        if let issue = quickAddBlock { showError(issue); return }
        guard fields.validIdeaForm, form == nil || (form?.fields == fields && ideaForms.contains(where: { $0 == form }))
        else { showError(DesktopError.stale.localizedDescription); return }
        let owner = visibleProjectID
        guard select(.board, project: owner, task: "", session: "") else { return }
        workspaceProjectID = owner
        ticketFilters.taskList = .ideas
        ticketFilters.needsAttention = false
        guard let active = form ?? makeForm(.idea) else { return }
        newIdeaRowID = newRow && form == nil ? fields["rows"].items.first?.id : nil
        editingIdeaID = active.id
        if form == nil { saveForm(active, fields: fields) }
    }

    func closeIdea(_ id: UUID, discard: Bool = false, converting: Bool = false) {
        guard !busy, confirmation == nil, let form = editingIdea, form.id == id else { return }
        if discard {
            guard discardForm(form) else { return }
        } else if !readOnly, pending == nil, form.intent == nil, form.scope.identity == identity,
                  converting || form.fields["rows"].items.first?.fields["startingBranch"] == nil,
                  form.fields.unchangedIdea(in: state) != nil {
            do { try removeDraft(form) }
            catch { showError("Couldn’t close this local copy. Check storage and try again."); return }
        } else if !flushForms() { return }
        editingIdeaID = nil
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
              form.fields["edit"] == "create",
              form.fields["ledgerReference"].isNull, form.scope.repository == project["repository_identity"].text,
              form.scope.path == project["repository_path"].text, formStatus(form) == .stale else { return false }
        return forms(.ticket).contains(form) && ["title", "description", "criteria"].contains { form.fields[$0].present }
    }

    func verifyTaskTextCopy(_ form: DesktopForm) -> Bool {
        guard !readOnly, !busy, confirmation == nil, pending == nil, formsAvailable,
              ledgerCitation == nil, flushForms(), canCopyTaskText(form) else { return false }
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
              form.scope.projectID == projectID || form.scope.kind == .review || form.scope.kind == .idea,
              !draftDetached, confirmation == nil,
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

    func closeUnchangedTaskForm(_ form: DesktopForm) -> Bool {
        guard page == .tickets, form.id == editingTicketID, form.scope.kind == .ticket, form.scope.taskID == taskID,
              form.fields.matchesUnchangedTaskFields(task), pending == nil, queueFocus == nil, terminalOwner.isEmpty,
              preparingCreation == nil, resumeForm(form) != nil,
              !forms(.ticket).contains(where: {
                  $0.id != form.id && $0.hasTaskEdits(project: projectID, task: taskID, version: task["version"].number)
              }) else { return false }
        do {
            try removeDraft(form)
            return true
        } catch { return false }
    }

    func discardForm(_ form: DesktopForm) -> Bool {
        guard !busy, confirmation == nil, pending?.formID != form.id,
              form.scope.projectID == projectID || form.scope.kind == .review || form.scope.kind == .idea,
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

    var workspaceSwitchBlock: String? {
        if busy || confirmation != nil { return "Finish the open action first." }
        if !terminalOwner.isEmpty { return page == .chat ? keyboardWarning : "Choose Finish typing first." }
        if hasOpenWork || ChangesWindow.editing != nil { return "Save or discard open edits first." }
        let offlineRecovery = client == nil && hasOlderJournal
        if deferredResolution != nil || (!storageAvailable && !offlineRecovery) {
            return "Check the connection to verify saved requests first."
        }
        return nil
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

    func connect(_ client: NativeClient, revision: String, force: Bool = false,
                 targetObservation: TargetObservation? = nil, displayStamp: String? = nil) {
        guard !draftDetached || !hasOpenWork else { return }
        if draftDetached || identity != client.identity {
            if hasOpenWork { suspend(changed: true); return }
            disconnect()
        }
        self.client = client
        awaitingServicePoll = false
        // An in-flight read may already include the move. The next poll compares against what was applied.
        let targetChanged = !refreshing && targetObservation?.needsRefresh(in: state) == true
        let notice = BoardNotice(revision: revision, stamp: displayStamp)
        if force { invalidations += 1 }
        let requirement = BoardRequirement(revision: Int64(revision), notice: notice, targetDigest: targetObservation?.digest,
                                           invalidation: invalidations)
        latestRequirement = requirement
        if let notice, notice.stamp == state["display_stamp"].text { stampRecheck = nil }
        if refreshing, problem == nil {
            // Repeating the poll this read already answers must not queue another read behind it.
            if requirement != loadingRequirement { refresh(feedback: force || state.isNull) }
            return
        }
        if force || problem != nil || state.isNull || targetChanged || fullLoadIsDue ||
            page == .chat || (page == .overview && settingsSection == .chats) || state["chat"].chatActiveCount > 0 {
            refresh(feedback: force || problem != nil || state.isNull)
        } else if state["revision"].text != revision {
            if let notice, permitsBoardCheck(notice), let baseline = boardBaseline {
                checkBoard(notice, baseline: baseline)
            } else {
                refresh(feedback: false)
            }
        } else if needsStampReconciliation(notice, visible: targetObservation != nil) {
            refresh(feedback: false)
        }
    }

    private func needsStampReconciliation(_ notice: BoardNotice?, visible: Bool) -> Bool {
        let loaded = state["display_stamp"]
        // Readiness can change again without a new revision or a stamp. Only a poll asks, so reads can't trigger reads.
        guard let notice, loaded.validBoardStamp else { return visible && page == .board }
        // Two projections that keep disagreeing must not cause a full read on every poll.
        return notice.stamp != loaded.text && stampRecheck?.covers(notice, state: state) != true
    }

    private var fullLoadIsDue: Bool {
        guard !refreshing, let fullLoad else { return false }
        return ProcessInfo.processInfo.systemUptime - fullLoad.uptime >= 30
    }

    private var boardIsBehind: Bool { !state.isNull && boardFloor > (Int64(state["revision"].text) ?? 0) }

    private func permitsBoardCheck(_ notice: BoardNotice) -> Bool {
        guard let loaded = Int64(state["revision"].text) else { return false }
        return !boardUnsupported && state["display_stamp"].text == notice.stamp && notice.revision > loaded
    }

    // Scrolling only withdraws a claim about cards it never covered. The next poll checks the settled set.
    func boardCardAppeared(_ id: String) {
        boardVisibility.appeared(id)
        if let boardConfirmation, !boardConfirmation.baseline.rows.contains(where: { $0.id == id }) { self.boardConfirmation = nil }
    }

    func boardCardDisappeared(_ id: String) { boardVisibility.disappeared(id) }

    private var boardBaseline: BoardBaseline? {
        guard let identity, page == .board, !workspaceProjectID.isEmpty, ticketFilters.showsWholeBoard,
              problem == nil, storageAvailable, !hasOpenWork, !busy, !refreshing,
              confirmation == nil, pending == nil, target.isNull, terminalOwner.isEmpty,
              preparation == nil, preparingCreation == nil,
              activation == nil, alertRequest == nil, boardOpening == nil else { return nil }
        return BoardBaseline(incarnation: identity.incarnation, project: state.row("projects", workspaceProjectID),
                             tickets: workspaceTickets, visible: boardVisibility)
    }

    private func checkBoard(_ notice: BoardNotice, baseline: BoardBaseline) {
        if let boardConfirmation, boardConfirmation.baseline.covers(baseline), boardConfirmation.revision >= notice.revision { return }
        boardFloor = max(boardFloor, notice.revision)
        guard boardTask == nil else { nextBoardNotice = notice; return }
        guard let client else { return }
        let token = UUID().uuidString.lowercased(), floor = boardFloor
        boardToken = token
        boardTask = Task {
            let outcome: Result<Int64?, Error>
            do { outcome = .success(try await client.confirmBoard(baseline, token: token, minimumRevision: floor)) }
            catch { outcome = .failure(error) }
            guard self.boardToken == token else { return }
            let next = self.nextBoardNotice
            self.endBoardCheck()
            self.finishBoardCheck(outcome, baseline: baseline, next: next)
        }
    }

    private func finishBoardCheck(_ outcome: Result<Int64?, Error>, baseline: BoardBaseline, next: BoardNotice?) {
        switch outcome {
        case .success(let revision?):
            guard let current = boardBaseline else { return }
            if baseline.covers(current), revision >= boardFloor {
                boardFloor = revision
                boardConfirmation = BoardConfirmation(baseline: baseline, revision: revision, time: Date())
            }
            if let next, next.stamp == state["display_stamp"].text { checkBoard(next, baseline: current) }
        case .failure(DesktopError.changed):
            readFailed(.changed)
        case .failure(DesktopError.unsupported):
            boardUnsupported = true
            refresh(feedback: false)
        case .success(nil), .failure:
            refresh(feedback: false)
        }
    }

    private func endBoardCheck() {
        boardTask?.cancel()
        boardTask = nil
        boardToken = nil
        nextBoardNotice = nil
        if boardConfirmation != nil { boardConfirmation = nil }
    }

    private func boardScopeChanged() {
        endBoardCheck()
        boardOpening = nil
        if boardIsBehind, problem == nil, !refreshing { refresh(feedback: false) }
    }

    private func selectionChanged() {
        selectionEpoch = UUID()
        if !followsService { outrankAlert() }
        boardScopeChanged()
    }

    private func outrankAlert() {
        navigationID = UUID()
        if activation != nil { declineAlert() }
        else if !declinedAlert { alertRequest = nil }
    }

    // Leaving the workspace withdraws a waiting click or alert, even when open edits keep the connection's view.
    func dismissWorkspace() {
        selectionEpoch = UUID()
        endBoardCheck()
        boardOpening = nil
        activation = nil
        outrankAlert()
    }

    private var pendingRequest: UUID? { boardOpening?.id ?? (activation == nil ? nil : alertRequest) }

    private func canHandOver(_ request: UUID?) -> Bool {
        guard handedOverRequest != request else { return false }
        handedOverRequest = request
        return true
    }

    private func declineRequest() {
        guard boardOpening != nil else { declineAlert(); return }
        boardOpening = nil
        showError("The board changed while this task was opening. Review it and choose the task again.")
    }

    private func followingService<Value>(_ change: () throws -> Value) rethrows -> Value {
        let outer = followsService
        followsService = true
        defer { followsService = outer }
        return try change()
    }

    private func selectionWasReplaced(in snapshot: J) -> Bool {
        func replaced(_ list: String, _ id: String, _ keys: String...) -> Bool {
            let old = state.row(list, id), new = snapshot.row(list, id)
            return !old.isNull && keys.contains { old[$0] != new[$0] }
        }
        return Set([projectID, workspaceProjectID]).contains { replaced("projects", $0, "repository_identity", "repository_path") } ||
            replaced("active_sessions", sessionID, "role_generation_id", "transcript_epoch", "process_identity") ||
            task["active_attempt"]["id"] != snapshot.row("tasks", taskID)["active_attempt"]["id"]
    }

    private func finishBoardOpening(_ opening: BoardOpening) {
        boardOpening = nil
        guard page == .board, opening.window?.isVisible != false else { return }
        guard opening.matches(state), let ticket = workspaceTickets.first(where: { $0.id == opening.task.id }) else {
            showError("This task changed. Review the board and choose it again.")
            return
        }
        showBoardTicket(ticket)
    }

    func disconnect() { suspend() }

    func suspend(changed: Bool = false) { followingService { suspendConnection(changed: changed) } }

    private func suspendConnection(changed: Bool) {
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
        if editedForm == nil && ticketHasEdits { page = .tickets }
        if draftDetached { clearTarget() }
        problem = draftDetached ? .changed : .unavailable
    }

    private func invalidateConnection() {
        chatKeyboard?.handBack()
        chatReplyCursors.removeAll()
        chatTarget = nil
        leaveLiveQueue()
        clearLessonNavigation()
        ledgerCitation = nil
        preparation?.cancel()
        preparation = nil
        preparingCreation = nil
        creatingTicket = false
        generation = UUID()
        endBoardCheck()
        boardFloor = 0
        boardOpening = nil
        boardUnsupported = false
        latestRequirement = nil
        loadingRequirement = nil
        stampRecheck = nil
        fullLoad = nil
        refreshTask?.cancel()
        mutationTask?.cancel()
        activeDeliveryStop = nil
        targetOffer = nil
        stoppingTarget = nil
        runningTarget = nil
        refreshTask = nil
        mutationTask = nil
        client = nil
        refreshQueued = false
        awaitingServicePoll = false
        refreshing = false
        showingRefresh = false
        busy = false
        if activation != nil { declineAlert() }
        checkedRequest = nil
        checkedRevision = ""
        formsAvailable = false
        confirmedForm = nil
        confirmation = nil
        pending = nil
        lastResumeRequest = nil
        storageAvailable = false
        hasOlderJournal = false
        message = declinedAlert ? Self.alertGuidance : ""
    }

    // The background status/attention/workspace read timed out. A completion
    // from a concurrent request must not make the old service writable again.
    func pollInterrupted() {
        guard client != nil else { return }
        awaitingServicePoll = true
        readFailed()
    }

    func readFailed(_ error: DesktopError = .unavailable) { followingService { recordReadFailure(error) } }

    private func recordReadFailure(_ error: DesktopError) {
        chatKeyboard?.handBack()
        endBoardCheck()
        boardOpening = nil
        leaveLiveQueue()
        refreshTask?.cancel()
        if activation != nil { declineAlert() }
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
        if let confirmation, preparation?.requestID == confirmation.id { preparation?.requestID = nil }
        confirmation = nil
        problem = draftDetached ? .changed : error
        if case .unavailable = error, !draftDetached, pending == nil {
            preparation?.pauseForRefresh(missedPoll: true)
        } else {
            preparation?.pauseForRefresh()
        }
    }

    private func clearState(_ error: DesktopError?) {
        // Resetting the selection below must not start a read for the discarded state.
        boardFloor = 0
        fullLoad = nil
        workspaceSetup = nil
        queueFocus = nil
        settingsSection = .service
        recipeSetupReturn = [:]
        folderReview = nil
        pendingTeamRole = nil
        ledgerCitation = nil
        requestedDraftList = nil
        editingIdeaID = nil
        taskSettingsDestination = nil
        draftIdentity = nil
        draftDetached = false
        confirmedForm = nil
        confirmation = nil
        clearTarget()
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
        let record = try await journal.load(key, checkForms: client == nil)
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
                hasOlderJournal = false
                storageAvailable = true
            } catch DesktopError.olderJournal {
                guard origin == generation, client == nil else { return }
                pending = nil
                storageAvailable = false
                hasOlderJournal = true
            } catch {
                guard origin == generation, client == nil else { return }
                pending = nil
                hasOlderJournal = false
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
                return (form.id == editingIdeaID || (hasDraft && form.scope.projectID == projectID)) &&
                    loaded[form.id]?.stamp != form.stamp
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
            if case DesktopError.olderJournal = error {
                showError(DesktopError.olderJournal.localizedDescription)
            } else {
                showError("Couldn’t read local drafts. Check storage and refresh before creating a task.")
            }
        }
    }

    func refresh() { refresh(feedback: true) }

    func recheckFolder(_ row: J) {
        guard page == .chat, !busy, !refreshing, chatTarget == ChatTarget(row),
              ChatTarget(row).row(in: state) == row, row["folder_unverified"].flag else { return }
        refresh(feedback: true, folder: row)
    }

    private func refresh(feedback: Bool, folder: J? = nil) {
        guard let client, !awaitingServicePoll else { return }
        endBoardCheck()
        if feedback && !showingRefresh { showingRefresh = true }
        guard !busy, !refreshing else { refreshQueued = true; return }
        refreshQueued = false
        refreshing = true
        let started = ProcessInfo.processInfo.systemUptime
        let generation = self.generation
        let activation = self.activation
        let alert = alertRequest
        let requirement = latestRequirement
        loadingRequirement = requirement
        // Only a read that starts after the click can verify the card.
        let opening = boardOpening
        let request = pendingRequest
        // A click or alert made during this read is answered by its own.
        func hasNewerRequest() -> Bool { pendingRequest != nil && pendingRequest != request }
        func isSuperseded(_ snapshot: J) -> Bool {
            latestRequirement?.isMet(by: snapshot, startedUnder: requirement) == false
        }
        refreshTask = Task {
            // A newer poll can outdate this read. Its successor then owns the click and the alert.
            var handsOver = false
            defer {
                if generation == self.generation {
                    if handsOver { self.refreshQueued = true }
                    else {
                        if let opening, opening.id == self.boardOpening?.id { self.boardOpening = nil }
                        if activation != nil, alert == self.alertRequest { self.declineAlert() }
                    }
                    self.loadingRequirement = nil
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
                self.retriedFailure = false
                if !self.storageAvailable || self.pending != nil {
                    do {
                        let record = try await self.loadRequest(client.identity.instanceKey)
                        guard self.generation == generation, !self.busy else { return }
                        if self.pending != record { self.checkedRequest = nil }
                        if self.pending?.formID != record?.formID { self.formsAvailable = false }
                        self.pending = record
                        self.hasOlderJournal = false
                        self.storageAvailable = true
                    } catch {
                        guard self.generation == generation else { return }
                        self.checkedRequest = nil
                        self.formsAvailable = false
                        if case DesktopError.olderJournal = error {
                            self.hasOlderJournal = true
                            self.pending = nil
                        } else {
                            self.hasOlderJournal = false
                        }
                        self.storageAvailable = false
                        self.showError((error as? DesktopError ?? .storage).localizedDescription)
                    }
                }
                if self.storageAvailable {
                    await self.loadLocalForms(client.identity.instanceKey, generation: generation)
                }
                guard self.generation == generation, !Task.isCancelled, !self.busy else { return }
                if let folder {
                    let target = ChatTarget(folder)
                    guard self.page == .chat, self.chatTarget == target,
                          target.row(in: self.state) == folder,
                          target.row(in: snapshot).matches(folder, "version", "folder", "project_id", "state")
                    else { return }
                }
                // Applying this snapshot could clear a vanished selection and the newer click with it.
                if hasNewerRequest() { handsOver = true; return }
                if request != nil, request == self.pendingRequest, isSuperseded(snapshot) {
                    if self.canHandOver(request) { handsOver = true; return }
                    // Once declined, nothing can navigate from this snapshot, so the board may still advance to it.
                    self.declineRequest()
                }
                // Applying can clear a vanished selection, which must still refuse the click visibly.
                let stillOpening = opening != nil && opening?.id == self.boardOpening?.id
                try self.apply(snapshot, selectInitial: activation == nil && self.alertRequest == nil)
                self.fullLoad = (started, Date())
                self.stampRecheck = BoardStampRecheck(requirement?.notice, state: snapshot)
                if let opening, stillOpening { self.finishBoardOpening(opening) }
                if self.declinedAlert {
                    self.showError(Self.alertGuidance)
                    self.declinedAlert = false
                    self.alertRequest = nil
                }
                if let activation {
                    guard self.alertRequest == alert else { return }
                    let origin = self.binding
                    do {
                        let destination = try await activation.resolve(client, in: snapshot)
                        guard self.alertRequest == alert, !Task.isCancelled else { return }
                        guard origin == self.binding, !self.busy else { self.declineAlert(); return }
                        if isSuperseded(snapshot) {
                            if self.canHandOver(alert) { handsOver = true } else { self.declineAlert() }
                            return
                        }
                        self.alertRequest = nil
                        self.activation = nil
                        self.followingService { self.openAttention(destination, id: activation.attentionID) }
                    } catch {
                        guard self.alertRequest == alert, self.generation == generation, !Task.isCancelled else { return }
                        if case DesktopError.changed = error {} else if isSuperseded(snapshot), !self.busy, self.canHandOver(alert) {
                            handsOver = true
                            return
                        }
                        self.declineAlert()
                        if case DesktopError.changed = error { throw error }
                    }
                }
            } catch {
                guard self.generation == generation, !Task.isCancelled, !self.busy else { return }
                if case DesktopError.changed = error {} else {
                    if hasNewerRequest() { handsOver = true; return }
                    let pending = self.pendingRequest
                    if self.latestRequirement != requirement {
                        // A newer poll outranks one failed read. A second failure in a row is a real one.
                        let mayRetry = !self.retriedFailure
                        self.retriedFailure = true
                        if pending != nil {
                            if self.canHandOver(pending) { handsOver = true; return }
                            self.declineRequest()
                        }
                        if mayRetry { handsOver = true; return }
                    }
                }
                self.readFailed(error as? DesktopError ?? .unavailable)
            }
        }
    }

    private func apply(_ snapshot: J, selectInitial: Bool) throws {
        try followingService { try applyState(snapshot, selectInitial: selectInitial) }
    }

    private func applyState(_ snapshot: J, selectInitial: Bool) throws {
        if let previous = Int64(state["revision"].text), let current = Int64(snapshot["revision"].text),
           current < max(previous, boardFloor) { throw DesktopError.changed }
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
        endBoardCheck()
        if selectionWasReplaced(in: snapshot) { selectionEpoch = UUID() }
        state = snapshot
        if let chatTarget, chatTarget.row(in: snapshot).isNull ||
            (!projectID.isEmpty && chatTarget.row(in: snapshot)["project_id"].text != projectID) {
            self.chatTarget = nil
            if !busy { showError("The selected chat changed or is no longer available. Choose a chat again. Nothing was resent.") }
        }
        chatReplyCursors = chatReplyCursors.filter { $0.key.row(in: snapshot)["state"] == "open" }
        chatKeyboard?.validateContact()
        if first || reconnecting || changed {
            let updates = RunProgress.live(in: snapshot)
            if first || reconnecting || RunProgress.merge(updates, into: savedProgress) != savedProgress {
                saveProgress(updates)
            }
        }
        if first {
            if page != .diagnostics {
                page = .inbox
                queueFocus = .list
                selectInitialRequest = selectInitial && activation == nil
            }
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
            if queueFocus != nil {
                queueFocus = .list
            } else if !hasDraft && terminalOwner.isEmpty && (page == .tickets || page == .inbox) {
                page = .board
                workspaceProjectID = projectID
            }
        }
        if case .live? = queueFocus, queueWatchTaskID == nil { leaveLiveQueue() }
        if changed { returnRoutes.removeAll { !isCurrentRoute($0) } }
        // Keep an explicit Watch pinned. Clearing its session would select
        // every running agent under the current task.
        if !sessionID.isEmpty {
            let current = state.row("active_sessions", sessionID)
            let pinned = showsSessionWorkspace && (requestedWatch != nil || sessionTab == 0 || watchInvalidated)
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
            let owner = snapshot.permissionOwner(request, inspecting: true)
            let answered = page == .sessions && target["kind"] == "permission_request" &&
                !sessionID.isEmpty && sessionID == target["session_id"].text &&
                projectID == (owner?.project.id ?? target["project_id"].text) &&
                taskID == (owner?.ownerTaskID ?? target["task_id"].text) &&
                request.matches(target, "project_id", "task_id", "session_id", "attempt_id") &&
                owner != nil && request["actionable"] == false
            // Completing the exact review removes its attention item. Keep the
            // ticket open for the verified receipt, never for a different run.
            let accepted = page == .decisions && target["kind"] == "attempt" &&
                target["project_id"].text == projectID && target["task_id"].text == taskID &&
                target["attempt_id"] == task["active_attempt"]["id"] && target["candidate_hash"].present &&
                target["candidate_hash"] == task["active_attempt"]["candidate_hash"] && DecisionContext(self).acceptedResult
            let returned = page == .decisions && target["project_id"].text == projectID &&
                target["task_id"].text == taskID && task["lifecycle"] == "backlog" &&
                snapshot.workspacePlan(for: task)["fresh_plan_parent"].matchesIdentifier(target["attempt_id"])
            clearTarget()
            if !answered && !accepted {
                if !hasDraft && terminalOwner.isEmpty {
                    let fromQueue = returnRoutes.last?.binding.queue != nil
                    if fromQueue, let route = returnRoutes.popLast() {
                        workspaceProjectID = route.workspaceProject
                        ticketFilters = route.filters
                        projectID = workspaceProjectID
                    }
                    page = fromQueue ? .inbox : .board
                    queueFocus = fromQueue ? .list : nil
                    taskID = ""
                    sessionID = ""
                }
                if returned {
                    receipt("The task is back in Drafts. Review it before choosing Queue task.")
                } else {
                    showError("The item you opened changed. Review the current list before continuing.")
                }
            }
        }
        if let confirmation, case .send(let request, let saved, _, _, _) = confirmation.action,
           request.setsCapacity && !saved.matchesTaskScope(request, in: snapshot) {
            self.confirmation = nil
            showError("Task limits, session limits or the project changed. Review the latest settings. No change was sent.")
        } else if !snapshot["chat"]["available"].flag, let confirmation, case .send(let request, _, _, _, _) = confirmation.action,
           request.chatCommand, request.kind == "open" {
            self.confirmation = nil
        } else if let retainedReview, retainedReview.id == confirmation?.id, retainedReview.binding == binding {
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

    nonisolated func restartHistory(_ query: J, excluding earlierIDs: Set<String> = []) async throws -> J {
        let page = try await read("/api/history/restarts", body: query)
        try Task.checkCancellation()
        guard page["rows"].items.allSatisfy({ !earlierIDs.contains($0.id) }) else { throw DesktopError.stale }
        return page
    }

    // Read access decisions never enter the saved request journal.
    func applicationReads(_ request: ApplicationReadRequest, project reviewed: J) async throws -> ApplicationReadReply {
        guard let client, !state.isNull, !readOnly, project.matches(reviewed, "id", "version") else {
            throw ApplicationReadRefusal(message: "Nothing was sent because the project or service changed. Refresh and review it again.")
        }
        let origin = generation, epoch = selectionEpoch
        func stillCurrent() -> Bool {
            generation == origin && selectionEpoch == epoch && self.client?.identity == client.identity && !readOnly &&
                project.matches(reviewed, "id", "version") && !Task.isCancelled
        }
        do {
            let reply = try await client.applicationReads(request)
            guard stillCurrent() else { throw CancellationError() }
            return reply
        } catch {
            guard stillCurrent() else { throw CancellationError() }
            throw error
        }
    }

    func read(_ path: String, body: J? = nil) async throws -> J {
        guard let client, !state.isNull, !readOnly else { throw DesktopError.unavailable }
        let origin = binding
        if path == "/api/history/restarts" {
            guard let body, body["revision"].text == origin.revision,
                  body["all_projects"].flag || body["project_id"].text == origin.project else { throw DesktopError.stale }
        }
        let instance = generation
        // A CLI inspection reads this installation, independent of incoming
        // session output. Keep all selection and instance guards in force.
        let inspectingCLI = (path == "/api/operation" && body?["kind"] == "provider_validation_preview") ||
            (path == "/api/providers/agy/installation" && body == nil)
        let scoped = ["/api/ledger/lessons", "/api/ledger/read", "/api/knowledge/read", "/api/knowledge/preview"].contains(path)
        let selection = lessonGeneration
        let epoch = selectionEpoch
        func stillCurrent() -> Bool {
            var current = binding
            if inspectingCLI { current.revision = origin.revision }
            return current == origin && generation == instance && !readOnly && epoch == selectionEpoch &&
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
              !busy, !readOnly, pending == nil, confirmation == nil, lessonDraft == nil,
              sources.allSatisfy({ $0.lessonDetail && $0["availability"] == "available" }),
              J.array(identities).validLessonSelection, guide ? identities.count >= 2 : identities.count == 1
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
        guard !Task.isCancelled, lessonDraft == request, page == .automation, projectID == request.projectID
        else { throw CancellationError() }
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

    private func readSavedChange(_ target: ChangeTarget, path: String, body: J) async throws -> J {
        if target.inspectionOnly {
            guard path == "/api/snapshot-diff",
                  body.fields["review_snapshot_id"] == target.roundComparison?.previous.map(J.string)
            else { throw DesktopError.invalid }
        }
        guard let client, target.isCurrent(self) else { throw DesktopError.stale }
        let origin = generation
        do {
            let result = try await client.read(path, body: body)
            guard generation == origin, target.isCurrent(self) else { throw DesktopError.stale }
            let plan = state.workspacePlan(for: state.row("tasks", target.request["task_id"].text))
            if plan["task_branch"].validTaskBranch {
                let baseline = body.fields["review_snapshot_id"] ?? plan["reserved_base"]
                let changes: [J]
                if path == "/api/accepted-files" { changes = result["entries"].items }
                else if body["index"].isNull { changes = result["files"].items }
                else { changes = [result["file"]] }
                guard plan["reserved_base"].validWorkspaceCommit, plan.excludesSetupCopies(changes),
                      result["baseline"].text.utf8.elementsEqual(baseline.text.utf8),
                      ["task_id", "attempt_id", "snapshot_id", "candidate_hash"].allSatisfy({
                          result[$0].text.utf8.elementsEqual(target.request[$0].text.utf8)
                      }) else { throw DesktopError.invalid }
            }
            return result
        } catch DesktopError.changed {
            if generation == origin, !Task.isCancelled { readFailed(.changed) }
            throw DesktopError.changed
        }
    }

    private static let alertGuidance = "This alert changed or couldn’t be verified. Open Needs you to review current items."

    func beginAlert() {
        alertRequest = UUID()
        declinedAlert = false
        activation = nil
        boardOpening = nil
        selectInitialRequest = false
    }

    func declineAlert() {
        beginAlert()
        declinedAlert = true
        showError(Self.alertGuidance)
    }

    func activate(_ activation: DesktopActivation) {
        var activation = activation
        let navigation = activation.navigation ?? navigationID
        // An outranked alert no longer owns the message, the pending click or the selection.
        guard navigation == navigationID else { return }
        beginAlert()
        guard activation.identity == client?.identity, !busy, confirmation == nil else {
            declineAlert()
            return
        }
        activation.navigation = navigation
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
        let route = DesktopReturn(filters: ticketFilters, settings: settingsSection,
                                  identity: identity, binding: binding, workspaceProject: workspaceProjectID,
                                  repository: project["repository_identity"].text,
                                  queueRepository: queueFocus == nil ? nil : state.row("projects", workspaceProjectID).fields["repository_identity"],
                                  queueAttempt: queueAttempt,
                                  session: state.row("active_sessions", sessionID), providerTab: providerTab,
                                  history: history, diagnostics: diagnosticSection, sessionTab: sessionTab,
                                  projectPanel: currentProjectPanel)
        returnRoutes.append(route)
    }

    private func isCurrentRoute(_ route: DesktopReturn) -> Bool {
        let prior = route.binding
        let oldProject = state.row("projects", prior.project)
        let oldTask = state.row("tasks", prior.task)
        let workspace = state.row("projects", route.workspaceProject)
        let session = state.row("active_sessions", prior.session)
        guard route.identity == identity,
              prior.page != .chat || state["chat"].showsChat,
              prior.project.isEmpty || (!oldProject.isNull && oldProject["repository_identity"].text == route.repository),
              route.workspaceProject.isEmpty || (!workspace.isNull &&
                  (prior.queue == nil || workspace.fields["repository_identity"] == route.queueRepository)),
              prior.task.isEmpty || (!oldTask.isNull && oldTask["project_id"].text == prior.project)
                || (!prior.target.isNull && state.resolves(prior.target)),
              prior.session.isEmpty || (!session.isNull && session.matches(route.session, "role_generation_id", "transcript_epoch"))
                || (route.session.isNull && prior.revision == binding.revision),
              prior.target.isNull || (state.offers(prior.target, attentionID: prior.attentionID) && state.resolves(prior.target))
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
        targetAttentionID = prior.attentionID
        page = prior.page
        ticketFilters = route.filters
        queueFocus = prior.queue
        settingsSection = route.settings
        providerTab = route.providerTab
        history = route.history
        diagnosticSection = route.diagnostics
        sessionTab = route.sessionTab
        if let focus = prior.queue {
            if !canRestoreQueue(route, focus: focus) { showQueueList() }
            else if case .live = focus, queueWatchTaskID == nil { leaveLiveQueue() }
        }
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

    var showsSessionWorkspace: Bool { page == .sessions || queueWatchTaskID != nil }

    var selectedServiceCheck: J? {
        guard page == .decisions, target.isNull, let prior = returnRoutes.last?.binding,
              prior.project == projectID, prior.task == taskID, case .serviceCheck(let task, let check)? = prior.queue,
              task == taskID else { return nil }
        return check
    }

    var queueWatchTaskID: String? {
        guard page == .inbox, case .live(let run)? = queueFocus, target.isNull, targetAttentionID == nil,
              sessionID.isEmpty, requestedWatch == nil, !watchInvalidated, sessionTab == nil,
              !readOnly, identity == run.identity, state["incarnation"].text == run.identity.incarnation,
              projectID == run.project, !projectID.isEmpty, project["repository_identity"] == run.repository,
              taskID == run.task, !taskID.isEmpty, let ticket = selectedTask,
              !run.attempt.isEmpty, ticket.task["active_attempt"].id == run.attempt,
              workspaceProjectID.isEmpty || workspaceProjectID == projectID, hasQueueTerminal(ticket),
              ticketFilters.queue.matches(.live(ticket, identity: run.identity))
        else { return nil }
        return taskID
    }

    private func leaveLiveQueue() {
        guard case .live? = queueFocus else { return }
        showQueueList()
    }

    private var queueAttempt: J? {
        guard queueFocus != nil, !taskID.isEmpty else { return nil }
        return task.fields["active_attempt"] == .null ? J.null : task["active_attempt"].fields["id"]
    }

    // Pruning a resolved request earlier would lose its scope during stale-target recovery.
    private func canRestoreQueue(_ route: DesktopReturn, focus: QueueFocus) -> Bool {
        guard focus != .list, route.queueAttempt == queueAttempt else { return false }
        if case .request(let id, let destination) = focus, !destination.isNull {
            guard state.offers(destination, attentionID: id), state.resolves(destination) else { return false }
        }
        return queueEntries.contains {
            $0.identity == identity && $0.focus == focus && $0.taskID == route.binding.task && $0.projectID == route.binding.project &&
                $0.belongs(to: route.workspaceProject) && route.filters.queue.matches($0)
        }
    }

    private func showQueueList() {
        queueFocus = .list
        projectID = workspaceProjectID
        taskID = ""
        sessionID = ""
        clearTarget()
    }

    func clearQueueSelection() {
        guard page == .inbox, queueFocus != nil else { return }
        select(.inbox, project: workspaceProjectID, task: "", session: "", focus: .list)
    }

    func openQueue(project: String) {
        let entering = queueFocus == nil
        guard project.isEmpty || !state.row("projects", project).isNull,
              select(.inbox, project: project, task: "", session: "", focus: .list) else { return }
        if workspaceProjectID != project { ticketFilters = TicketFilters() }
        workspaceProjectID = project
        selectInitialRequest = entering && alertRequest == nil
        rememberProject(project)
    }

    func selectQueueEntry(_ entry: QueueEntry, revision: String) {
        guard page == .inbox, queueFocus != nil, revision == state["revision"].text,
              entry.identity == identity, entry.belongs(to: workspaceProjectID),
              entry.taskID.isEmpty || state.row("tasks", entry.taskID)["project_id"].text == entry.projectID else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        if case .request(let id, let target) = entry.focus {
            guard state.row("attention", id) == entry.item, entry.item["target"] == target else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
        }
        guard select(.inbox, project: entry.projectID, task: entry.taskID, session: "", focus: entry.focus) else { return }
        if case .live = entry.focus, queueWatchTaskID == nil {
            leaveLiveQueue()
            showError("Live output changed. Choose the task again or open Sessions for recorded output.")
        }
    }

    func openSettings(_ section: FocusSettingsSection) {
        if page == .overview, settingsSection == .chats, section.page == .overview,
           section != .chats, !canDiscardEdits() { return }
        guard select(section.page, project: visibleProjectID, task: "", session: "") else { return }
        if section.page == .overview { settingsSection = section }
    }

    func filterWorkspace(_ project: String, needsAttention: Bool = false, section: TaskListSection = .board) {
        guard project.isEmpty || !state.row("projects", project).isNull,
              select(.board, project: project, task: "", session: "") else { return }
        if workspaceProjectID != project { ticketFilters = TicketFilters() }
        ticketFilters.needsAttention = project.isEmpty && needsAttention
        ticketFilters.taskList = section
        workspaceProjectID = project
        rememberProject(project)
    }

    func openLocalDrafts(_ project: J, revision: String) {
        guard !project.id.isEmpty, project == state.row("projects", project.id), revision == state["revision"].text,
              visibleProjectID.isEmpty || visibleProjectID == project.id else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        guard select(.tickets, project: project.id, task: "", session: "") else { return }
        requestedDraftList = project.id
    }

    func openAutomation(_ section: AutomationSection) {
        if page != .automation {
            guard select(.automation, project: visibleProjectID, task: "", session: "") else { return }
        } else if !canLeave(.automation) { return }
        requestedAutomationSection = section
    }

    var quickAddBlock: String? {
        if !terminalOwner.isEmpty { return keyboardWarning }
        if state.isNull || readOnly { return "Connect to the service first." }
        if !formsAvailable || !storageAvailable { return "Check local draft storage and refresh." }
        if ticketHasEdits || composingTask { return "Finish the open task first." }
        if hasOpenWork || ChangesWindow.editing != nil { return "Save or discard open edits first." }
        if addProjectRequest != nil { return "Finish adding the project first." }
        if pending != nil { return "Check the saved request first." }
        if busy || confirmation != nil { return "Finish the current action first." }
        return nil
    }

    var newTicketBlock: String? {
        quickAddBlock ?? (canCreateHere ? nil : "Finish project setup first.")
    }

    var canCreateHere: Bool {
        if visibleProjectID.isEmpty { return !state.taskProjects.isEmpty }
        return state.canAddTask(to: visibleProjectID)
    }

    var backLabel: String {
        guard let route = returnRoutes.last(where: { isCurrentRoute($0) }) else { return "Back to board" }
        let prior = route.binding
        if prior.queue != nil { return "Back to Queue" }
        if prior.page == .board && route.filters.taskList != .board { return "Back to " + route.filters.taskList.rawValue }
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

    func openCurrentAttention(_ item: J, origin: DesktopBinding, identity: DesktopIdentity?, revision: String) {
        let target = item["target"]
        guard identity != nil, identity == self.identity, origin == binding, revision == binding.revision,
              !readOnly, state.row("attention", item.id) == item, state.offers(target, attentionID: item.id) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        if target["kind"] == "permission_request", !state.resolves(target) {
            showError("This request can’t be verified. Inspect Sessions, refresh, or check for a service update.")
            return
        }
        openAttention(target, id: item.id)
    }

    func openQueueDecision(_ item: J, revision: String) {
        let target = item["target"]
        guard !readOnly, page == .inbox, queueFocus == .request(item.id, target), state["revision"].text == revision,
              state.row("attention", item.id) == item, state.resolves(target) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        let question = item["action"]["kind"] == "answer_question" && target["kind"] == "session" &&
            task["active_attempt"]["id"] == target["attempt_id"]
        let controls = target["kind"] == "task" && (!task["active_attempt"].id.isEmpty ||
            item["category"] == "compatibility" || item["action"]["kind"] == "resolve_issue")
        if (question || controls), !taskID.isEmpty, taskID == target["task_id"].text, projectID == target["project_id"].text {
            select(.decisions, project: projectID, task: taskID, session: "", target: target, attentionID: item.id)
        } else {
            openAttention(target, id: item.id)
        }
    }

    func openAttention(_ target: J, id: String) {
        guard let page = target.destination, state.offers(target, attentionID: id), state.resolves(target) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        if id.hasPrefix("native_prompt:") {
            let session = state.row("active_sessions", target["session_id"].text)
            let prompt = session["native_prompt"]
            guard session.promptMatchesCurrentRun, session["status"] == "running", !prompt["dismissed"].flag,
                  prompt["hook_event_id"].present, id == "native_prompt:" + prompt["hook_event_id"].text else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
        }
        // A notification selects the exact request before opening the review.
        let action = state.row("attention", id)["action"]["kind"]
        let question = action == "answer_question" && target["kind"] == "session"
        if question || ((self.page != .inbox || taskID != target["task_id"].text) && page == .decisions &&
                        action.oneOf("review_plan", "review_result")) {
            let project = target["project_id"].text
            if question {
                let task = state.row("tasks", target["task_id"].text)
                guard task["active_attempt"]["id"].matchesIdentifier(target["attempt_id"]),
                      task["project_id"] == target["project_id"] else {
                    showError(DesktopError.stale.localizedDescription)
                    return
                }
            }
            guard select(.inbox, project: project, task: target["task_id"].text, session: "",
                         focus: .request(id, target)) else { return }
            if workspaceProjectID != project { workspaceProjectID = "" }
            ticketFilters.queue = QueueFilters()
            return
        }
        if target["kind"] == "session", id.hasPrefix("permission_request:") {
            let session = state.row("active_sessions", target["session_id"].text)
            let owner = SessionScope(self).agent(session)
            let requestID = String(id.dropFirst("permission_request:".count))
            let request = state.row("permission_requests", requestID)
            let project = owner.isSetup ? owner.setup["fixture_project_id"] : owner.project["id"]
            let exited = session["status"] == "exited" && !owner.isSetup &&
                owner.task["active_attempt"]["id"].matchesIdentifier(target["attempt_id"])
            guard let identity, state["incarnation"].matchesIdentifier(.string(identity.incarnation)),
                  action == "open_agent_output", owner.project["id"].matchesIdentifier(target["project_id"]),
                  session["id"].matchesIdentifier(target["session_id"]), session["transcript_epoch"].boundedIdentifier,
                  request["id"].matchesIdentifier(.string(requestID)), request["project_id"].matchesIdentifier(project),
                  request.matches(target, "task_id", "attempt_id", "session_id", "role_generation_id"),
                  request["actionable"].flag, exited || owner.live else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
            guard select(.sessions, project: owner.project.id, task: owner.isSetup ? "" : owner.ownerTaskID,
                         session: owner.id, target: target, attentionID: id) else { return }
            sessionTab = 1
            if !exited {
                showError("Inspect this session and refresh. The service couldn’t verify this permission request.")
            }
            return
        }
        let owner = target["kind"] == "permission_request" ?
            state.setupAgent(for: state.row("permission_requests", target["request_id"].text)) : nil
        select(page, project: owner?.project.id ?? target["project_id"].text, task: owner?.ownerTaskID ?? target["task_id"].text,
               session: target["session_id"].text, target: target, attentionID: id)
    }

    // Another client may have changed the task since the last poll, so every click waits for its own full read.
    func openBoardTicket(_ ticket: WorkspaceTicket, revision: String) {
        guard page == .board, state["revision"].text == revision,
              client != nil, problem == nil, !awaitingServicePoll, !busy, confirmation == nil,
              workspaceTickets.contains(where: { $0.id == ticket.id && $0.task == ticket.task }) else {
            showError("This task changed. Refresh the board and choose it again.")
            return
        }
        outrankAlert()
        boardOpening = BoardOpening(project: ticket.project, task: ticket.task, window: NSApp?.mainWindow)
        refresh()
    }

    // A card selects the row on the board before leaving, so Back restores that card.
    private func showBoardTicket(_ ticket: WorkspaceTicket) {
        guard select(.board, project: ticket.project.id, task: ticket.id, session: "") else {
            showError("This task changed. Refresh the board and choose it again.")
            return
        }
        openOverview(.inbox, revision: state["revision"].text, project: ticket.project.id, task: ticket.id)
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
            ticketFilters.taskList = .board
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
        guard destination != .chat || state["chat"].showsChat else { return false }
        if workspaceSetup != nil {
            showError("Finish reviewing the workspace or close setup before leaving.")
            return false
        }
        if editingIdeaID != nil {
            showError("Choose Save for later or Finish later before leaving this idea.")
            return false
        }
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
                        target: J = .null, attentionID: String? = nil, focus: QueueFocus? = nil) -> Bool {
        guard canLeave(page) else { return false }
        guard !ticketHasEdits || page != self.page else {
            showError(ticketWarning)
            return false
        }
        let changingScope = page == .inbox && queueFocus != nil && focus == .list && workspaceProjectID != project
        if changingScope || page != self.page || projectID != project || self.target != target || taskID != task || sessionID != session ||
            focus != queueFocus || attentionID != targetAttentionID {
            guard canDiscardEdits() else { return false }
        }
        let changingTask = self.page == page && (changingScope || (page == .history && taskID != task) ||
            (page == .inbox && ((focus == nil) != (queueFocus == nil) || (focus == nil && taskID != task))))
        rememberReturn(to: page, changingTask: changingTask)
        if page == .providers { providerTab = .overview }
        projectID = project
        taskID = task
        sessionID = session
        self.target = target
        targetAttentionID = attentionID
        self.page = page
        queueFocus = focus
        return true
    }

    func showError(_ message: String) { self.message = message }

    var taskQueueEditIssue: String? {
        let version = task["version"].number
        guard forms(.ticket).contains(where: {
            $0.hasTaskEdits(project: projectID, task: taskID, version: version)
        }) else { return nil }
        return "Review this task’s edits in Drafts on this Mac before queueing or starting the saved version."
    }

    var deliveryBlock: String? {
        if !state.workspacePlan(for: task)["task_branch"].validTaskBranch {
            return "This earlier workspace is available for inspection only."
        }
        if deliveryClient == nil { return "Refresh to verify the current delivery status." }
        if pending != nil { return "Check the saved request in the workspace before taking another action." }
        if !terminalOwner.isEmpty { return "Finish typing in the terminal first." }
        if !storageAvailable || !formsAvailable { return "Check local request and draft storage first." }
        if hasOpenWork || ChangesWindow.editing != nil || taskQueueEditIssue != nil ||
            workspaceSetup != nil || preparation != nil || preparingCreation != nil || addProjectRequest != nil {
            return "Finish open edits and preparations before continuing."
        }
        return nil
    }

    var capacityBlock: String? {
        if readOnly || reconnecting { return "Reconnect and refresh before changing limits." }
        if workspaceIndex.restoreHeld { return "Review the restore hold in Diagnostics first." }
        if pending != nil { return "Check the saved request before changing limits." }
        if !storageAvailable || !formsAvailable { return "Check local request and draft storage first." }
        if !terminalOwner.isEmpty { return "Finish typing in the terminal first." }
        if hasOpenWork || preparation != nil || ChangesWindow.editing != nil {
            return "Finish open edits or preparation before changing limits."
        }
        return nil
    }

    func reviewProviderCapacity(_ provider: J, version: J, limit: Int64, managerLimit: Int64) {
        let row = state.providerRow(provider)
        let command: J = ["kind": "set_provider_capacity", "operation_id": .string(UUID().uuidString),
                          "expected_version": version, "provider": provider, "limit": .int(limit), "manager_limit": .int(managerLimit)]
        guard version == state["capacity"]["version"], row.providerLimitsValid else {
            showError("Provider settings changed. Refresh and review the current session limits.")
            return
        }
        guard command.validCapacityCommand, !row.matches(command, "limit", "manager_limit") else {
            showError("Choose a different limit of 1–4 sessions. Managers can use zero or more sessions but must leave at least one for workers.")
            return
        }
        let sessions = limit == 1 ? "1 session" : "\(limit) sessions"
        let roles = managerLimit == 0 ? "Workers only. New Managers must wait." :
            "Up to \(managerLimit) \(managerLimit == 1 ? "Manager" : "Managers"). At least one session stays available for workers."
        submit("/api/command", body: command, confirm: "Change provider limits",
               detail: row.sessionUsage + "\nAll projects combined · " + sessions + ". " + roles +
                   "\nCurrent work continues. Eligible automatic work may start and use credits. Task limits, permissions and automatic start settings stay unchanged.")
    }

    func reviewCapacity(_ owner: J, version: J, limit: Int64) {
        let row = state.taskLimitRow(owner)
        let project = state.row("projects", owner.text)
        guard (1...4).contains(limit), version == state["capacity"]["version"], let old = row["limit"].number, old != limit,
              state.capacityScope(owner) != nil else {
            showError("Task limits or project settings changed. Refresh and review the latest limits.")
            return
        }
        let scope = owner.isNull ? "All projects combined" : project["display_name"].text + "\n" + project["repository_path"].text
        let command: J = ["kind": "set_capacity", "operation_id": .string(UUID().uuidString),
                          "expected_version": version, "project_id": owner, "limit": .int(limit)]
        let effect = limit < old ? "Current work continues. New work waits until there is room." :
            "Eligible work may start immediately and use credits."
        submit("/api/command", body: command, confirm: "Change task limit",
               detail: scope + "\n" + row.placeUsage + "\nChange the limit from \(old) to \(limit). " + effect +
                   "\nAutomatic start settings, permissions and provider limits stay unchanged.")
    }

    var cleanupBlock: String? {
        if let issue = endEditBlock { return issue }
        if reconnecting || preparation != nil || workspaceSetup != nil || activeDeliveryStop != nil {
            return "Finish reconnection, preparation or delivery before cleanup."
        }
        return nil
    }

    func cleanupPreview(for summary: J) async throws -> J {
        let task = state.row("tasks", summary["task_id"].text)
        guard !task.isNull, summary["can_review"].flag, state.cleanupSummary(task) == summary,
              !busy, confirmation == nil else { throw DesktopError.stale }
        let preview = try await read("/api/workspace/cleanup-preview", body: [
            "task_id": task["id"], "expected_version": task["version"]
        ])
        guard state.cleanupSummary(task) == summary, !busy, confirmation == nil,
              preview.matchesCleanupSummary(summary) ||
                (preview["state"] == "cleanup_held" && preview["workspaces"].items.isEmpty)
        else { throw DesktopError.stale }
        return preview
    }

    func reviewCleanup(_ preview: J, action: String, title: String, reviewedExtras: Bool) {
        let command = task.taskCommand("cleanup_workspace", [
            "operation_id": .string(UUID().uuidString), "review_key": preview["review_key"], "action": .string(action)
        ])
        guard cleanupBlock == nil, !preview.hasUnexpectedFiles || reviewedExtras,
              preview.permitsCleanup(command, summary: state.cleanupSummary(task)) else {
            showError(cleanupBlock ?? DesktopError.stale.localizedDescription)
            return
        }
        var warning = "This action can permanently delete files across all listed attempts."
        if action == "discard" {
            warning += " You permanently lose the ability to publish this result. The dependent tasks listed below stay blocked."
        } else if action == "retry" {
            warning += " Retry continues the previous cleanup. It cannot restore a discarded result."
        }
        if preview.hasUnexpectedFiles { warning += " This includes the unexpected entries you reviewed." }
        stage("/api/command", body: command, confirm: title,
              detail: warning + "\n\n" + preview.cleanupDetails(task: task, project: project),
              cleanupPreview: preview, onSuccess: nil)
    }

    private func targetReviewPin(in snapshot: J) -> Data? {
        guard let pins = snapshot.targetReviewPins(projectID: projectID, taskID: taskID),
              snapshot["incarnation"].text == identity?.incarnation,
              target.isNull || (snapshot.offers(target, attentionID: targetAttentionID) && snapshot.resolves(target)),
              target["kind"] != "recovery_record" || target["attempt_id"] == task["active_attempt"]["id"]
        else { return nil }
        return DesktopRequest.reviewDigest(pins)
    }

    func readTargetReview(_ task: J) async throws -> J {
        guard let client = deliveryClient else { throw DesktopError.unavailable }
        guard let pin = targetReviewPin(in: state), task == self.task,
              task.targetReviewScope.sameTargetReviewOwner(self.task.targetReviewScope) else { throw DesktopError.stale }
        let route = preparationRoute
        let saved = pending
        let wasBusy = busy
        let readID = UUID()
        targetReadID = readID
        targetOffer = nil
        let view = try await client.read("/api/delivery/target", body: task.targetReviewScope.targetReviewQuery())
        var active: UUID?
        if !wasBusy, let saved, saved.identity == client.identity, saved.taskID == taskID, saved.projectID == projectID,
           let request = saved.request, request.stoppableTargetReview, saved.matchesTaskScope(request, in: state),
           view.canStopTargetReview(saved.operationID) {
            let lookup = try await saved.targetReviewLookup(in: state, client: client)
            if lookup["receipt"]["state"] == "pending", lookup.canStopTargetReview(saved.operationID),
               lookup["authorization"] == view["authorization"] {
                active = saved.id
            }
        }
        try Task.checkCancellation()
        guard readID == targetReadID, route == preparationRoute, deliveryClient?.identity == client.identity,
              pending == saved, busy == wasBusy, pin == targetReviewPin(in: state), view.matchesTargetReviewPlan(in: state),
              let digest = DesktopRequest.reviewDigest([view]) else { throw DesktopError.stale }
        if !busy, saved?.taskID == taskID, saved?.projectID == projectID { runningTarget = active }
        targetOffer = (route, client.identity, pin, digest)
        return view
    }

    func stageTargetReview(_ view: J, decision: J, title: String, detail: String) {
        let command = view.targetReviewCommand(decision)
        guard !busy, confirmation == nil, deliveryBlock == nil, let offer = targetOffer,
              offer.route == preparationRoute, offer.identity == deliveryClient?.identity,
              offer.pins == targetReviewPin(in: state), offer.digest == DesktopRequest.reviewDigest([view]),
              view.permitsTargetReview(command), view.matchesTargetReviewPlan(in: state),
              J.string(title).present, J.string(detail).present else {
            showError(deliveryBlock ?? "Refresh and review target changes again before deciding.")
            return
        }
        let summary = task["title"].text + " · " + state.workspacePlan(for: task)["branch"].text
        let proof = view["report"]["checkpoint"]
        let identifiers = [("Attempt", command["target"]["attempt_id"]), ("Proposal", command["proposal_id"]),
                           ("Task commit", proof["source"]["head"]), ("Target commit", proof["target"]["local"]),
                           ("Combined tree", proof["combined_tree"]), ("Request", command["operation_id"])]
        let technical = identifiers.filter { $0.1.present }.map { $0.0 + " · " + $0.1.text }
        stage("/api/delivery/command", body: command, confirm: title, detail: summary + "\n" + detail,
              technicalDetail: technical.joined(separator: "\n"),
              recoveryDetail: summary + "\nCheck request status and review target changes. This request cannot be resent.",
              targetOffer: offer.digest, onSuccess: nil)
    }

    var canStopTargetReview: Bool {
        guard let saved = pending, saved.id == runningTarget, stoppingTarget == nil, confirmation == nil, storageAvailable,
              saved.identity == deliveryClient?.identity, saved.taskID == taskID, saved.projectID == projectID,
              let request = saved.request, request.stoppableTargetReview else { return false }
        return saved.matchesTaskScope(request, in: state)
    }

    func stopTargetReview() {
        guard canStopTargetReview, let pending else { return }
        checkTargetStop(pending, confirmed: nil)
    }

    // The original request keeps the journal slot until its own receipt settles.
    private func checkTargetStop(_ saved: SavedMutation, confirmed: J?) {
        guard let client = deliveryClient, let request = saved.request else { return }
        let origin = preparationRoute
        let token = UUID()
        stoppingTarget = token
        Task {
            defer { if stoppingTarget == token { stoppingTarget = nil } }
            var sent = false
            do {
                let snapshot = try await client.read("/api/state")
                guard saved.matchesTaskScope(request, in: snapshot), targetReviewPin(in: snapshot) != nil,
                      try await journal.load(saved.identity.instanceKey, checkForms: true) == saved else { throw DesktopError.stale }
                let view = try await saved.targetReviewLookup(in: snapshot, client: client)
                let decision: J = ["action": "stop", "stops_operation_id": .string(saved.operationID)]
                let stop = confirmed ?? view.targetReviewCommand(decision)
                guard stoppingTarget == token, runningTarget == saved.id, pending == saved, confirmation == nil,
                      origin == preparationRoute, deliveryClient?.identity == saved.identity,
                      saved.matchesTaskScope(request, in: state), view["receipt"]["state"] == "pending",
                      stop["decision"] == decision, view.permitsTargetReview(stop), !Task.isCancelled else { throw DesktopError.stale }
                guard confirmed != nil else {
                    confirmation = DesktopConfirmation(title: "Stop target review",
                        detail: task["title"].text + "\nRequest a stop for " + saved.title + ". Work may still finish. Check request status afterward.",
                        technicalDetail: "Original operation · " + saved.operationID,
                        binding: binding, action: .stopTarget(saved, stop))
                    return
                }
                sent = true
                let response = try await client.sendReviewed(DesktopRequest(path: "/api/delivery/command", body: stop))
                guard origin == preparationRoute, saved.identity == deliveryClient?.identity, pending == saved,
                      saved.matchesTaskScope(request, in: state), !Task.isCancelled,
                      response.matchesTargetReviewPlan(in: snapshot) else { throw DesktopError.uncertain }
                if response["receipt"]["state"] == "applied" { runningTarget = nil }
                message = "Stop request · " + response.targetReviewStatus + " Check the original operation separately."
            } catch {
                guard stoppingTarget == token, origin == preparationRoute, pending == saved else { return }
                showError(sent ? "Stop unconfirmed. Refresh and check the original request before trying again."
                    : "Couldn’t verify that this operation can still stop. Check request status. No stop was sent.")
            }
        }
    }

    func reviewDelivery(_ review: DeliveryReview) {
        let command = review.command
        guard !busy, confirmation == nil, deliveryBlock == nil, let title = review.title,
              review.matches(command, model: self) else {
            review.draft.invalidate(deliveryBlock ?? "This result changed. Request a new preview before continuing.")
            return
        }
        ChangesWindow.showWorkspace()
        let identifiers = [("Action", command["action"]), ("Request", command["operation_id"]),
                           ("Previous request", command["prior"]), ("Preview", command["preview"])]
        let technical = identifiers.filter { $0.1.present }.map { $0.0 + " · " + $0.1.text }
        stage("/api/delivery/command", body: command, confirm: title, detail: review.detail,
              technicalDetail: technical.joined(separator: "\n"), delivery: review, onSuccess: nil)
    }

    func openWorkspaceSetup(_ selected: J, origin: DesktopBinding) {
        guard binding == origin, !hasOpenWork, !busy, !readOnly, pending == nil, confirmation == nil,
              preparation == nil, preparingCreation == nil, addProjectRequest == nil, terminalOwner.isEmpty, ChangesWindow.editing == nil,
              selected == state.row("tasks", selected.id), state.canReviewWorkspace(selected),
              let identity, storageAvailable, formsAvailable, !workspaceIndex.restoreHeld else {
            showError("Finish open edits or requests, then refresh and review the saved task.")
            return
        }
        let owner = selected["project_id"].text
        if page != .inbox || queueFocus != nil || selected.id != taskID || !target.isNull || !sessionID.isEmpty {
            openOverview(.inbox, revision: origin.revision, project: owner, task: selected.id)
        }
        guard page == .inbox, queueFocus == nil, task == selected, projectID == owner, !project.isNull,
              target.isNull, sessionID.isEmpty, self.identity == identity, binding.revision == origin.revision else { return }
        if let issue = taskQueueEditIssue { showError(issue); return }
        workspaceSetup = WorkspaceSetupDraft(identity: identity, project: project, task: task, plan: state.workspacePlan(for: task))
    }

    func closeWorkspaceSetup(_ draft: WorkspaceSetupDraft) {
        guard workspaceSetup === draft, !busy, confirmation == nil else { return }
        workspaceSetup = nil
    }

    func approveWorkspaceSetup(_ draft: WorkspaceSetupDraft) {
        guard draft.canApprove(self), !busy, confirmation == nil, pending == nil else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        var command = draft.query
        command["kind"] = "approve_workspace_setup"
        command["operation_id"] = .string(UUID().uuidString)
        command["review_key"] = draft.preview["review_key"]
        if draft.allowCommitHooks { command["allow_commit_hooks"] = true }
        stage("/api/command", body: command, confirm: "Save workspace setup", detail: draft.confirmation,
              workspacePreview: draft.preview, onSuccess: nil)
    }

    var reviewCommitBlock: String? {
        if let block = endEditBlock { return block }
        guard page == .inbox || page == .tickets || page == .decisions,
              sessionID.isEmpty, queueFocus == nil, preparation == nil,
              task["project_id"] == project["id"], state.canResumeReviewCommit(task),
              target.isNull || DecisionContext(self, page: page).targetMatches else {
            return "Open the current task and refresh Local review commits before continuing."
        }
        return nil
    }

    func resumeReviewCommit(_ preview: J, origin: DesktopBinding, updated: @escaping (J) -> Void) {
        guard binding == origin, !busy, confirmation == nil, reviewCommitBlock == nil,
              preview.permitsReviewCommit(task, in: state) else { showError(DesktopError.stale.localizedDescription); return }
        let command: J = ["kind": "resume_review_commit", "operation_id": .string(UUID().uuidString),
                          "task_id": task["id"], "expected_version": task["version"],
                          "preview": preview["preview"], "action": preview["action"]]
        var detail = [project["display_name"].text, task["title"].text, "Attempt · " + task["active_attempt"].id,
                      "Task branch · " + preview["branch"].text, "Starting commit · " + preview["base"].text,
                      "Last recorded head · " + preview["head"].text, "Proposal · " + preview["preview"].text,
                      preview["reason"].text, preview.roundActionEffect]
        if preview["action"] == "confirm_changes" {
            for file in preview["files"].items {
                detail.append(file["status"].text + " · " + file["path"].text)
                detail.append(file["detail"].text)
            }
        }
        stage("/api/command", body: command, confirm: preview.roundActionTitle,
              detail: detail.joined(separator: "\n"), commitPreview: preview, onSuccess: updated)
    }

    func taskStartBlock(_ action: TaskStartAction, recovering: Bool = false) -> String? {
        guard !readOnly, !state.isNull, storageAvailable, formsAvailable else {
            return "Check the service and local draft storage, then refresh."
        }
        if !recovering && pending != nil { return DesktopError.pending.localizedDescription }
        if !terminalOwner.isEmpty { return keyboardWarning }
        if hasOpenWork || ChangesWindow.editing != nil { return "Finish your open edits first." }
        guard action == .start else { return nil }
        if task.mainCheckout { return retiredCheckoutNotice }
        if preparation != nil || preparingCreation != nil { return "Finish or stop the current checks first." }
        if workspaceIndex.restoreHeld { return "Review the restore hold in Diagnostics first." }
        if let issue = teamAccess(project, ticket: task).folderIssue { return issue }
        if let issue = state.workspaceRunIssue(for: task) { return issue }
        return taskQueueEditIssue
    }

    func saveTaskChoices(_ choices: TaskChoices) {
        let single = task["workflow"]["family"] == "single_agent"
        guard !busy, confirmation == nil, pending == nil, queueFocus == nil, page == .inbox || page == .tickets,
              !taskID.isEmpty, task.id == taskID, task["project_id"] == project["id"], choices.allowed(single: single),
              preparation == nil, preparingCreation == nil, terminalOwner.isEmpty
        else { showError(DesktopError.stale.localizedDescription); return }
        if let issue = taskQueueEditIssue { showError(issue); return }
        let body = task.taskCommand("set_task_access_choices", ["operation_id": .string(UUID().uuidString), "choices": choices.value])
        stage("/api/command", body: body, confirm: "Save task permissions",
              detail: task["title"].text + "\n" + choices.summary(single: single) + "\nSaving authorizes nothing and starts no work.",
              approvedStep: true, onSuccess: nil)
    }

    func submitTaskStart(_ action: TaskStartAction, detail: String) {
        guard !busy, confirmation == nil, queueFocus == nil, page == .inbox || page == .tickets,
              !taskID.isEmpty, task.id == taskID, task["project_id"] == project["id"],
              (action == .start) == state.startRequest(for: taskID).isNull
        else { showError(DesktopError.stale.localizedDescription); return }
        if let issue = taskStartBlock(action) { showError(issue); return }
        let body = task.taskCommand(action.rawValue, ["operation_id": .string(UUID().uuidString)])
        let title = action == .start ? "Start" : "Withdraw Start"
        let reviewed = [project["display_name"].text, project["repository_path"].text, task["title"].text, detail]
        stage("/api/command", body: body, confirm: title, detail: reviewed.joined(separator: "\n"),
              approvedStep: true, onSuccess: nil)
    }

    func submit(_ path: String, body: J, confirm: String, detail: String, onSuccess: @escaping (J) -> Void) {
        submit(path, body: body, confirm: confirm, detail: detail, validate: nil, onSuccess: onSuccess)
    }

    func submit(_ path: String, body: J, confirm: String, detail: String,
                technicalDetail: String = "", feedbackFor target: ChangeTarget? = nil,
                chatPreview: J? = nil,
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
              form: form, validate: validate, chatPreview: chatPreview, onSuccess: onSuccess)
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
              current.scope.kind != .ticket || !current.fields["main"].flag,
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
                  // Saving a new team replaces the setup that opened this page.
                  // Retire only that link after the matching revision succeeds.
                  if run.projectSetup, run.selected(self), self.target["kind"] == "project_setup",
                     self.target["project_id"].text == run.projectID,
                     step.body["action"] == "revise_setup_draft",
                     step.body["setup_operation_id"] == self.target["setup_operation_id"],
                     response["result"].revisesSetup(step.body["setup_operation_id"]) {
                      self.clearTarget()
                  }
                  run.record(step, response: response)
              })
        if !busy && confirmation == nil { run.block(message.isEmpty ? "Couldn’t save the request." : message) }
    }

    func submitPlan(_ command: J, reviewedStatus: J?, title: String, detail: String, origin: DesktopBinding,
                    success: @escaping (J) -> Void) {
        let thread = command["thread"]
        guard binding == origin, page == .chat, chatBlock() == nil, planClient != nil,
              projectID.isEmpty || projectID == thread["project_id"].text,
              chatTarget?.row(in: state).planThread == thread, command.validPlanCommand else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        stage("/api/operation", body: ["kind": "workflow", "command": command], confirm: title,
              detail: detail + "\n" + thread.planReference, reviewedStatus: reviewedStatus, approvedStep: true, onSuccess: success)
    }

    func submitIdea(_ command: J, title: String, detail: String, form: DesktopForm? = nil,
                    success: ((J) -> Void)? = nil) {
        guard page == .board, ticketFilters.taskList == .ideas, terminalOwner.isEmpty, formsAvailable,
              ChangesWindow.editing == nil, !busy, !readOnly, confirmation == nil, pending == nil,
              editingIdeaID == form?.id, command["kind"].oneOf("save_ideas", "delete_idea", "convert_idea", "convert_chat_idea")
        else { showError(DesktopError.stale.localizedDescription); return }
        var input = command
        input["operation_id"] = .string(UUID().uuidString)
        let body: J = ["kind": "workflow", "command": input]
        if let form {
            guard flushForms(), form == originals[form.id], formStatus(form) == .saved,
                  form.matches(DesktopRequest(path: "/api/operation", body: body)) else {
                showError("Check this local draft before saving. Your edits are still on this Mac.")
                return
            }
        }
        stage("/api/operation", body: body, confirm: title, detail: detail, form: form,
              approvedStep: input["kind"] != "delete_idea", onSuccess: success)
    }

    private func stage(_ path: String, body: J, confirm: String, detail: String, technicalDetail: String = "",
                       presentation: PreparationPresentation? = nil, recoveryDetail: String? = nil,
                       paneGeneration: String? = nil,
                       form: DesktopForm? = nil, validate: ((J) -> Bool)? = nil,
                       chatPreview: J? = nil, workspacePreview: J? = nil, commitPreview: J? = nil, delivery: DeliveryReview? = nil,
                       cleanupPreview: J? = nil, reviewedStatus: J? = nil, targetOffer: Data? = nil,
                       preparationRun: TaskPreparation? = nil, approvedStep: Bool = false, writerControl: WriterControl? = nil,
                       onSuccess: ((J) -> Void)?) {
        guard let identity, !state.isNull, !readOnly, !busy, confirmation == nil else { return }
        guard storageAvailable else { showError(DesktopError.storage.localizedDescription); return }
        guard pending == nil else { showError(DesktopError.pending.localizedDescription); return }
        // Preparation has its own recheck and would stay blocked if its step were dropped here.
        if boardIsBehind, preparationRun == nil {
            showError("New activity arrived. Review the updated details, then choose this again. Nothing was sent.")
            refresh()
            return
        }
        var request = DesktopRequest(path: path, body: body)
        if request.isPermissionDecision {
            guard form == nil, state.permissionOwner(state.row("permission_requests", body["request_id"].text)) != nil else {
                showError("Can’t verify this request. Inspect Needs you, refresh, or check for a service update.")
                return
            }
        }
        guard request.isDelivery == (delivery != nil),
              request.isTargetReview == (targetOffer != nil),
              !(request.isDelivery || request.isTargetReview || request.setsRepository) || (!approvedStep && form == nil && preparationRun == nil)
        else { showError(DesktopError.unsupported.localizedDescription); return }
        guard request.cleansWorkspace == (cleanupPreview != nil),
              cleanupPreview == nil || (form == nil && !approvedStep && preparationRun == nil &&
                cleanupPreview?.permitsCleanup(body, summary: state.cleanupSummary(task)) == true) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        guard request.resumesReviewCommit == (commitPreview != nil),
              commitPreview == nil || (form == nil && !approvedStep && preparationRun == nil &&
                commitPreview?.permitsReviewCommit(task, in: state) == true &&
                body.matches(commitPreview ?? .null, "preview", "action")) else {
            showError(DesktopError.stale.localizedDescription)
            return
        }
        guard request.approvesWorkspace == (workspaceSetup != nil),
              request.approvesWorkspace == (workspacePreview != nil) else {
            showError("Finish the current workspace review before sending a request.")
            return
        }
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
            if request.isRestartResume {
                guard form == nil, preparationRun == nil, !approvedStep, identity.incarnation == state["incarnation"].text
                else { throw DesktopError.stale }
                request = try request.reviewedRestart(in: state)
            }
            if request.kind == "replace_reviewer" {
                guard form == nil, preparationRun == nil, !approvedStep else { throw DesktopError.unsupported }
            }
            if request.startAction != nil {
                guard form == nil, preparationRun == nil, approvedStep else { throw DesktopError.unsupported }
            }
            if request.localCheck {
                guard form == nil, let preparationRun, preparationRun === preparation,
                      preparationRun.current(self) else { throw DesktopError.stale }
            }
            try validateSelection(request)
            var owner = preparationRun?.projectID ?? projectID
            if request.setsCapacity {
                guard form == nil, !approvedStep, preparationRun == nil else { throw DesktopError.unsupported }
                owner = body["project_id"].text
            }
            if let plan = request.planCommand {
                guard approvedStep, form == nil, preparationRun == nil, page == .chat, chatBlock() == nil,
                      chatTarget?.row(in: state).planThread == plan["thread"] else { throw DesktopError.stale }
                owner = plan["thread"]["project_id"].text
            }
            if let idea = request.ideaCommand {
                guard (idea["kind"] == "save_ideas") == (form?.scope.kind == .idea),
                      (idea["kind"] == "delete_idea") != approvedStep else { throw DesktopError.unsupported }
                owner = state.ideaRow(idea["idea_id"].text)["project_id"].text
            }
            let remoteRetry = request.replacementRemoteRetry(in: state)
            var effect = detail
            if let remoteRetry {
                let check = remoteRetry["detail"]["observed_filesystem"]["stage"] == "replacement_remote"
                    ? "Recheck both branches on GitHub before applying the reviewed changes."
                    : "If the comparison used GitHub, retry also rechecks both branches there before applying the reviewed changes."
                effect = check + " The replacement stays paused. Nothing will be pushed.\n\n" + detail
            }
            var saved = try SavedMutation(identity: identity, revision: binding.revision,
                                          projectID: owner, taskID: request.ideaCommand == nil && request.planCommand == nil && !request.setsStartingBranch && !request.setsRepository && !request.setsCapacity
                                            ? (preparationRun?.taskID ?? taskID) : "",
                                          request: request, title: confirm,
                                          detail: recoveryDetail ?? effect, snapshot: state,
                                          paneGeneration: paneGeneration, reviewedStatus: reviewedStatus,
                                          creationMode: delivery?.preview.deliveryCreationMode)
            saved.formID = form?.id
            var review = DesktopConfirmation(presentation: presentation, title: confirm, detail: effect,
                                             technicalDetail: technicalDetail, binding: binding,
                                             action: .send(request, saved, form, validate, onSuccess), writerControl: writerControl)
            review.replacementRemoteRetry = remoteRetry
            review.setupPermission = setupPermissionReview(request, in: state)
            if request.stopsExactProcess {
                guard !approvedStep, form == nil, preparationRun == nil,
                      let stop = reviewedStop(request, in: state) else { throw DesktopError.stale }
                review.stopRecovery = stop
            }
            review.chatPreview = chatPreview
            review.workspacePreview = workspacePreview
            review.commitPreview = commitPreview
            review.cleanupPreview = cleanupPreview
            review.delivery = delivery
            review.targetOffer = targetOffer
            preparationRun?.requestID = review.id
            if approvedStep && (form != nil || request.startAction != nil || request.ideaCommand != nil || request.planCommand != nil ||
                                request.savesTaskChoices || (preparationRun != nil && preparationRun === preparation)) {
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
        if case .send(let request, let saved, nil, _, _) = review.action, let command = request.planCommand {
            guard let previous = Int64(binding.revision), let latest = Int64(snapshot["revision"].text),
                  latest >= previous, binding == review.binding, identity == saved.identity, chatBlock() == nil,
                  chatTarget?.row(in: snapshot).planThread == command["thread"] else { return false }
            return saved.ticketRetryBlock(in: snapshot) == nil
        }
        if case .send(let request, let saved, nil, _, _) = review.action, request.isTargetReview {
            guard let previous = Int64(binding.revision), let latest = Int64(snapshot["revision"].text),
                  latest >= previous, review.binding == binding, saved.identity == identity,
                  saved.taskID == taskID, saved.projectID == projectID else { return false }
            guard let pin = targetReviewPin(in: state), pin == targetReviewPin(in: snapshot) else { return false }
            return saved.matchesTaskScope(request, in: snapshot)
        }
        if case .send(let request, let saved, nil, _, _) = review.action, request.chatCommand {
            guard let previous = Int64(binding.revision), let latest = Int64(snapshot["revision"].text),
                  latest >= previous else { return false }
            return review.binding == binding && saved.identity == identity && chatContextMatches(request) &&
                saved.matchesChatScope(request, in: snapshot)
        }
        if review.endsTask, case .send(let request, let saved, nil, _, _) = review.action {
            guard let previous = Int64(binding.revision), let latest = Int64(snapshot["revision"].text),
                  latest >= previous else { return false }
            return review.binding == binding && saved.identity == identity && saved.taskID == taskID &&
                saved.projectID == projectID && endEditBlock == nil && saved.matchesTaskScope(request, in: snapshot)
        }
        guard review.binding == binding, case .send(let request, let saved, nil, _, _) = review.action,
              request.path == "/api/command", let body = request.body,
              request.authorizesTaskAccess || body["kind"].oneOf("revoke_task_access", "control"),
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
                snapshot.workspacePlan(for: current) == state.workspacePlan(for: task) &&
                body["scope_hash"] == access["scope_hash"] &&
                TicketQueueState(task: current, project: owner, decisions: snapshot["decisions"].items).canQueue
        }
        if request.kind == "authorize_task_access_choices" {
            return preparation?.requestID == review.id && current == task && owner == project &&
                snapshot.workspacePlan(for: current) == state.workspacePlan(for: task) &&
                current.matchesConsent(body) && body["choices"] == preparation?.choices?.value &&
                TicketQueueState(task: current, project: owner, decisions: snapshot["decisions"].items).canQueue
        }
        guard access.revocableGrant.present else { return false }
        if request.kind == "revoke_task_access" { return body["grant_id"] == access.revocableGrant }
        let context = DecisionContext(self, page: page)
        return body["action"] == "pause_now" && body["payload"] == .object([:]) && context.live &&
            context.allows("pause_now") && snapshot["decisions"].items.contains(context.decision)
    }

    private func validateTaskAccess(_ request: DesktopRequest, in snapshot: J) throws {
        guard let body = request.body else { return }
        if request.kind == "control", body["action"] == "run_next" {
            let selected = snapshot.row("tasks", body["task_id"].text)
            guard !selected.isNull, snapshot.startRequest(for: selected.id).isNull, snapshot.workspaceRunIssue(for: selected) == nil,
                  snapshot.workspacePlan(for: selected) == state.workspacePlan(for: selected) else { throw DesktopError.stale }
        }
        guard request.authorizesTaskAccess || request.savesTaskChoices || request.kind == "revoke_task_access" else { return }
        let current = snapshot.row("tasks", taskID)
        let access = current["task_access"]
        guard request.path == "/api/command", body["task_id"].text == taskID,
              current["project_id"].text == projectID, current["version"] == body["expected_version"],
              access == task["task_access"], !current["archived"].flag else { throw DesktopError.stale }
        if request.savesTaskChoices {
            guard let choices = TaskChoices(body["choices"]), taskQueueEditIssue == nil,
                  formsAvailable, !WorkspaceIndex(snapshot).restoreHeld, current == task,
                  snapshot.row("projects", projectID) == project, !project["archived"].flag,
                  choices.allowed(single: current["workflow"]["family"] == "single_agent"),
                  current["lifecycle"] == "backlog", current["active_attempt"].isNull,
                  current["workspace_mode"] == "isolated_worktree", current.workspaceCurrent,
                  !access["state"].oneOf("active", "blocked"), !access.revocableGrant.present,
                  snapshot.startRequest(for: taskID).isNull else { throw DesktopError.stale }
        } else if request.authorizesTaskAccess {
            let owner = snapshot.row("projects", projectID)
            guard taskQueueEditIssue == nil, current["lifecycle"] == "backlog", current["active_attempt"].isNull,
                  snapshot.workspacePlan(for: current) == state.workspacePlan(for: task),
                  current["workspace_mode"] == "isolated_worktree",
                  current.savedRunIssue(in: snapshot, project: owner) == nil,
                  TicketQueueState(task: current, project: owner, decisions: snapshot["decisions"].items).canQueue,
                  body["scope_hash"].isDigest,
                  request.kind == "authorize_task_access"
                    ? access["state"] == "available" && body["scope_hash"] == access["scope_hash"]
                    : current == task && owner == project && current.matchesConsent(body)
            else { throw DesktopError.stale }
        } else {
            guard body["grant_id"].present, body["grant_id"] == access.revocableGrant else { throw DesktopError.stale }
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

    private func validatePermissionDecision(_ request: DesktopRequest, in snapshot: J) throws {
        guard request.isPermissionDecision, let body = request.body else { return }
        let original = state.row("permission_requests", body["request_id"].text)
        let latest = snapshot.row("permission_requests", original.id)
        guard !readOnly, terminalOwner.isEmpty, snapshot["incarnation"].text == identity?.incarnation,
              snapshot["incarnation"] == state["incarnation"], original == latest,
              latest["id"].matchesIdentifier(body["request_id"]), latest["revision"] == body["expected_revision"],
              let previous = state.permissionOwner(original), let owner = snapshot.permissionOwner(latest),
              owner.project.id == previous.project.id, owner.ownerTaskID == previous.ownerTaskID,
              owner.session.matches(previous.session, "transcript_epoch", "role_generation_id"),
              owner.session["process_identity"] == previous.session["process_identity"],
              owner.session["launch"] == previous.session["launch"], owner.isSetup == previous.isSetup,
              targetAttentionID?.hasPrefix("permission_request:") != true || target["kind"] == "permission_request",
              target["kind"] != "permission_request" || (target["request_id"] == latest["id"] &&
                  snapshot.offers(target, attentionID: targetAttentionID) && snapshot.resolves(target))
        else { throw DesktopError.stale }
        let scope = SessionScope(self)
        if body["decision"] != "deny", !owner.ownerTaskID.isEmpty {
            guard snapshot.row("tasks", owner.ownerTaskID).isolatedForWork else { throw DesktopError.stale }
        }
        if owner.isSetup {
            guard snapshot["revision"] == state["revision"], owner.session == previous.session,
                  scope.setupDecision(original, decision: body["decision"].text) else { throw DesktopError.stale }
        } else {
            guard page == .sessions, scope.current, scope.includes(project: owner.project.id, task: owner.ownerTaskID),
                  sessionID.isEmpty || sessionID == owner.id else { throw DesktopError.stale }
        }
    }

    private func reviewedStop(_ request: DesktopRequest, in snapshot: J) -> StopRecovery? {
        guard request.stopsExactProcess, let command = request.body, terminalOwner.isEmpty,
              page == .decisions || page == .diagnostics, command["task_id"].text == taskID,
              snapshot.row("tasks", taskID)["project_id"].text == projectID,
              target.isNull || (target["task_id"].text == taskID && target["project_id"].text == projectID &&
                  snapshot.offers(target, attentionID: targetAttentionID) && snapshot.resolves(target)) else { return nil }
        return snapshot.stopRecovery(matching: command, target: target)
    }

    private func validateSelection(_ request: DesktopRequest) throws {
        if request.setsCapacity {
            guard let owner = request.body?["project_id"], capacityBlock == nil,
                  (page == .overview && settingsSection == .capacity) ||
                  (request.kind == "set_capacity" && page == .board && owner.matchesIdentifier(project["id"]) && workspaceProjectID == projectID)
            else { throw DesktopError.stale }
        }
        if request.setsStartingBranch || request.setsRepository {
            guard page == .projects, !hasOpenWork, preparation == nil, terminalOwner.isEmpty,
                  !request.setsRepository || deliveryClient != nil,
                  !workspaceIndex.restoreHeld else { throw DesktopError.stale }
        }
        guard !request.blocksWorkspaceEffect(in: state) else { throw DesktopError.stale }
        if request.approvesWorkspace {
            guard let draft = workspaceSetup, draft.matches(request, model: self) else { throw DesktopError.stale }
        }
        if request.cleansWorkspace {
            guard [.inbox, .tickets, .history, .decisions].contains(page), cleanupBlock == nil,
                  request.body?["task_id"] == task["id"], task["project_id"] == project["id"],
                  request.body?["expected_version"] == task["version"] else { throw DesktopError.stale }
        }
        if request.resumesReviewCommit {
            guard reviewCommitBlock == nil, request.body?["task_id"] == task["id"],
                  request.body?["expected_version"] == task["version"] else { throw DesktopError.stale }
        }
        if target["kind"] == "recovery_record", target["attempt_id"] != task["active_attempt"]["id"],
           !request.stopsExactProcess { throw DesktopError.stale }
        if request.chatCommand && !chatContextMatches(request) { throw DesktopError.stale }
        if request.conflictsWithEnd(in: state) { throw DesktopError.stale }
        try validatePermissionDecision(request, in: state)
        guard let body = request.body else { throw DesktopError.invalid }
        if request.endsTask || request.redirectsDependency {
            guard page == .inbox || page == .tickets || page == .decisions,
                  queueFocus == nil || (request.endsTask && queueWatchTaskID == taskID),
                  taskID == body["task_id"].text, task["project_id"].text == projectID,
                  endEditBlock == nil else { throw DesktopError.stale }
        }
        try validateCancellation(request, in: state)
        try validateCheckpoint(request, in: state)
        try validateTaskAccess(request, in: state)
        if request.isTargetReview {
            guard deliveryBlock == nil, task.targetReviewScope == body["target"],
                  task.targetReviewScope.sameTargetReviewOwner(body["target"]),
                  task["project_id"].matchesIdentifier(project["id"]) else { throw DesktopError.stale }
        } else if request.path == "/api/delivery/command" {
            let context = DecisionContext(self, page: page)
            guard deliveryBlock == nil, let target = ChangeTarget(context), target.canInspectDelivery(self),
                  target.deliveryRequest.sameDeliveryTarget(body["target"]) else { throw DesktopError.stale }
        }
        if let scope = request.scopedProject {
            guard !project.isNull, scope == projectID else { throw DesktopError.stale }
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
        if request.kind == "replace_reviewer" {
            guard page == .decisions, DecisionContext(self).targetMatches,
                  ReviewReplacement.reviewed(in: state, projectID: projectID, taskID: taskID, command: body) != nil
            else { throw DesktopError.stale }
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
        if request.kind == "check_run" {
            let task = state.row("tasks", taskID)
            let attempt = task["active_attempt"]
            guard task["project_id"].text == projectID, attempt["id"] == body["attempt_id"],
                  attempt["candidate_hash"] == body["expected_candidate_hash"] else { throw DesktopError.stale }
            if body["prior_run_id"].present {
                guard attempt["selected_checks_revision"] == body["selected_revision"],
                      state["trip_task_verification"].items.contains(where: {
                          $0.matches(body, "attempt_id", "check_id", "selected_revision") &&
                              $0["candidate_hash"] == attempt["candidate_hash"] &&
                              $0["latest_run"]["id"] == body["prior_run_id"] &&
                              $0["authorization"]["authorized"].flag &&
                              $0["authorization"]["rerun_available"].flag &&
                              $0["authorization"]["action_state"] == "current_receipt"
                      }) else { throw DesktopError.stale }
            }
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

    private func settleTargetReview(_ saved: SavedMutation, client: NativeClient, snapshot: J,
                                    origin: DesktopBinding, response: J? = nil) async throws {
        guard let command = saved.request?.body, saved.identity == client.identity,
              snapshot["incarnation"].text == saved.identity.incarnation,
              saved.projectID == projectID, saved.taskID == taskID,
              origin == binding, pending == saved, deliveryClient?.identity == saved.identity else { throw DesktopError.stale }
        let view = try await saved.targetReviewLookup(in: snapshot, client: client)
        guard try await journal.load(saved.identity.instanceKey, checkForms: true) == saved,
              origin == binding, pending == saved, deliveryClient?.identity == saved.identity, !Task.isCancelled
        else { throw DesktopError.stale }
        let receipt = view["receipt"], scope = view["report"]["target"]
        let applied = receipt["state"] == "applied"
        let action = command["decision"]["action"], version = command["target"]["task_version"]
        let parent = snapshot.row("tasks", saved.taskID)
        let readmitted = applied && action == "cancel_link" && parent["active_attempt"]["accepted_snapshot_id"].isNull
        let advances = readmitted || (applied && action.oneOf("grant", "set_limit"))
        if let response {
            // Cancellation can return the original scope before the unfinished parent is read back at +1.
            guard response["receipt"] == receipt || response["receipt"]["state"].oneOf("pending", "uncertain"),
                  response["report"]["target"] == scope ||
                    (readmitted && response["report"]["target"] == command["target"]) else { throw DesktopError.uncertain }
        }
        let current = saved.matchesTargetReviewOwner(in: snapshot) &&
            (advances ? scope["task_version"].follows(version) : scope["task_version"] == version)
        if current && applied && !view.matchesAppliedTargetReview(command) { throw DesktopError.uncertain }
        try apply(snapshot, selectInitial: false)
        guard saved.projectID == projectID, saved.taskID == taskID, pending == saved else { throw DesktopError.stale }
        let running = receipt["state"] == "pending" && view.canStopTargetReview(saved.operationID)
        runningTarget = current && running ? saved.id : nil
        if receipt["state"] != "pending" {
            checkedRequest = saved.id
            checkedRevision = binding.revision
        }
        guard current else {
            message = "The task changed. Inspect the original request in History before removing its record. Nothing was resent."
            return
        }
        if receipt["state"].oneOf("applied", "refused", "stopped", "interrupted") {
            let refreshed = binding
            try await release(saved, resolution: receipt["state"] == "applied" ? .confirmed : .refused)
            guard binding == refreshed, identity == saved.identity else { return }
        }
        message = view.targetReviewStatus + (response == nil ? " Nothing was resent." : "")
    }

    private func restartReaderCurrent(_ reader: DesktopIdentity, origin: DesktopBinding, inspecting: Bool) -> Bool {
        var current = binding
        // Receipt inspection is independent of later edits. Confirmation still pins the reviewed revision.
        if inspecting { current.revision = origin.revision }
        return current == origin && client?.identity == reader && !readOnly && !Task.isCancelled
    }

    private func finishRestart(_ saved: SavedMutation, result: J, reader: DesktopIdentity,
                               origin: DesktopBinding, inspecting: Bool) async throws -> Bool {
        guard pending == saved, restartReaderCurrent(reader, origin: origin, inspecting: inspecting),
              saved.identity == reader || inspecting else { throw DesktopError.uncertain }
        let status = RestartRequestStatus(saved, reader: reader, result: result)
        if status.confirmed {
            try await release(saved, resolution: .confirmed)
            guard pending == nil, restartReaderCurrent(reader, origin: origin, inspecting: inspecting) else { return false }
        }
        lastResumeRequest = status
        if status.historical {
            message = "This receipt is from an earlier connection. Inspect the historical results and check Sessions. Nothing was resent."
        } else if !status.confirmed {
            message = "Resume delivery is still unconfirmed. Check Sessions and check request status again before requesting more work."
        } else if inspecting {
            receipt("Resume request recorded. Review each result in Last resume request and check Sessions for current progress. Nothing was resent.")
        }
        return status.confirmed
    }

    // General commands have no read-only receipt endpoint. A snapshot can
    // establish the latest workspace state, never delivery or nondelivery.
    func checkRequestStatus() {
        guard let saved = pending, !busy, !readOnly, storageAvailable, let client,
              confirmation == nil, !state.isNull else { return }
        checkedRequest = nil
        let origin = binding
        let checkingClose = saved.request?.closesChat == true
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
                if let inspection = saved.permissionInspection {
                    let key = client.identity.instanceKey
                    @MainActor func current() -> Bool {
                        !Task.isCancelled && binding == origin && pending == saved && !readOnly &&
                            self.client?.identity == client.identity && saved.identity.instanceKey == key
                    }
                    guard current(), try await journal.load(key, checkForms: true, finishTransitions: false) == saved,
                          current() else { return }
                    let snapshot = try await client.read("/api/state")
                    guard current(), try await journal.load(key, checkForms: true, finishTransitions: false) == saved,
                          current() else { return }
                    try apply(snapshot, selectInitial: false)
                    checkedRequest = saved.id
                    checkedRevision = snapshot["revision"].text
                    message = inspection.status(in: snapshot) +
                        " The saved operation and execution remain unconfirmed. Nothing was resent."
                    return
                }
                if saved.request?.isRestartResume == true {
                    let key = client.identity.instanceKey
                    guard saved.identity.instanceKey == key,
                          try await journal.load(key, checkForms: true, finishTransitions: false) == saved,
                          pending == saved, restartReaderCurrent(client.identity, origin: origin, inspecting: true)
                    else { throw DesktopError.stale }
                    let result = try await client.restartReceipt(saved)
                    guard try await journal.load(key, checkForms: true, finishTransitions: false) == saved
                    else { throw DesktopError.stale }
                    _ = try await finishRestart(saved, result: result, reader: client.identity, origin: origin, inspecting: true)
                    return
                }
                var closeResult: J?
                var planResult: J?
                if saved.planThread != nil {
                    // A restart changes the authenticated reader, never the journaled command or its sender.
                    guard state.planSupported, saved.identity.instanceKey == client.identity.instanceKey,
                          try await journal.load(client.identity.instanceKey, checkForms: true, finishTransitions: false) == saved,
                          binding == origin, pending == saved, self.client?.identity == client.identity, !Task.isCancelled
                    else { throw DesktopError.stale }
                    planResult = try await client.planReceipt(saved, inspecting: true)
                }
                if checkingClose {
                    guard try await journal.load(client.identity.instanceKey, checkForms: true) == saved,
                          binding == origin, pending == saved, !Task.isCancelled else { throw DesktopError.stale }
                    closeResult = try await client.chatCloseReceipt(for: saved)
                }
                let snapshot = try await client.read("/api/state")
                var inspectionStatus: String?
                if saved.request?.isTargetReview == true {
                    let owner = snapshot.row("tasks", saved.taskID)
                    if saved.identity == client.identity, let command = saved.request?.body,
                       owner.targetReviewScope.sameTargetReviewOwner(command["target"]) {
                        guard saved.projectID == projectID, saved.taskID == taskID else {
                            showError("Choose Inspect task, then check request status. Nothing was resent.")
                            return
                        }
                        try await settleTargetReview(saved, client: client, snapshot: snapshot, origin: origin)
                        return
                    }
                    inspectionStatus = "The connection or attempt changed. Inspect the original work in History. The outcome is unconfirmed. Nothing was resent."
                }
                if saved.request?.setsCapacity == true, let command = saved.request?.body {
                    inspectionStatus = "Check the original limits. The saved change is unconfirmed. Nothing was resent."
                    if saved.identity == client.identity, saved.matchesCapacityOwner(in: snapshot) {
                        inspectionStatus = snapshot.capacityUsage(command) +
                            ". The current limit cannot confirm this operation. Nothing was resent."
                    }
                }
                if saved.request?.cleansWorkspace == true {
                    let owner = snapshot.row("tasks", saved.taskID)
                    let summary = snapshot.cleanupSummary(owner)
                    inspectionStatus = "Cleanup is unconfirmed. Use Check request status before trying again. Nothing was resent."
                    if saved.identity == client.identity, owner["project_id"].matchesIdentifier(.string(saved.projectID)),
                       !summary.isNull {
                        inspectionStatus = summary.cleanupStatus + "\nThis does not confirm the saved operation. Nothing was resent."
                    }
                }
                if saved.request?.resumesReviewCommit == true {
                    let owner = snapshot.row("tasks", saved.taskID)
                    let plan = snapshot.workspacePlan(for: owner)
                    inspectionStatus = "Inspect Local review commits on the original task. The request is unconfirmed and cannot be resent."
                    if saved.identity == client.identity, snapshot["incarnation"].text == saved.identity.incarnation,
                       owner["id"].matchesIdentifier(.string(saved.taskID)), owner["project_id"].matchesIdentifier(.string(saved.projectID)),
                       snapshot.row("projects", saved.projectID).has("repository_identity", "repository_path"),
                       plan["task_branch"].validTaskBranch, plan["reserved_base"].validWorkspaceCommit {
                        let latest = try await client.read("/api/workspace/rounds", body: owner.roundsQuery)
                        guard latest.matchesRoundPlan(plan) else { throw DesktopError.stale }
                        inspectionStatus = latest.roundStatus + ". This does not confirm the saved request. Nothing was resent."
                    }
                }
                if saved.request?.setsStartingBranch == true && saved.identity == client.identity {
                    let list = try await client.read("/api/workspace/branches", body: ["project_id": .string(saved.projectID)])
                    let name = list["default_branch"].present ? list["default_branch"].text : "None recorded"
                    inspectionStatus = "Current project default · " + name + ". This doesn’t confirm the saved request. Nothing was resent."
                }
                if saved.request?.setsRepository == true && saved.identity == client.identity {
                    let list = try await client.read("/api/delivery/repositories", body: ["project_id": .string(saved.projectID)])
                    let name = list["selected"].present ? list["selected"].text : "None recorded"
                    inspectionStatus = "Current pull request repository · " + name + ". Nothing was resent."
                }
                var deliveryPreview: J?
                if let target = saved.deliveryInspectionTarget, saved.identity == client.identity,
                   saved.deliveryScope != nil, snapshot.row("tasks", saved.taskID).acceptedDeliveryTarget.sameDeliveryTarget(target),
                   snapshot.workspacePlan(for: snapshot.row("tasks", saved.taskID))["task_branch"].validTaskBranch {
                    do {
                        deliveryPreview = try await client.read("/api/delivery/preview", body: target.localDeliveryQuery)
                    } catch DesktopError.refused(_) { deliveryPreview = nil }
                }
                guard try await journal.load(client.identity.instanceKey, checkForms: true,
                                             finishTransitions: saved.planThread == nil) == saved,
                      binding == origin, pending == saved, !Task.isCancelled else { throw DesktopError.stale }
                let closeStatus = closeResult.flatMap { saved.request?.chatOutcome($0, before: state, after: snapshot) }
                if let thread = saved.planThread {
                    guard snapshot.planSupported, self.client?.identity == client.identity,
                          saved.identity.instanceKey == client.identity.instanceKey else { throw DesktopError.uncertain }
                    if let planResult {
                        guard planResult["project"]["project_version"] == snapshot.row("projects", thread["project_id"].text)["version"],
                              planResult.planLinksMatch(snapshot) else { throw DesktopError.uncertain }
                    }
                    try apply(snapshot, selectInitial: false)
                    if let planResult {
                        try await finishPlan(saved, status: planResult, inspection: client.identity)
                    } else {
                        if saved.identity == client.identity {
                            checkedRequest = saved.id
                            checkedRevision = snapshot["revision"].text
                        }
                        message = "No matching receipt yet. " + thread.unconfirmedPlan
                    }
                    return
                }
                try apply(snapshot, selectInitial: false)
                if let closeStatus {
                    let refreshed = binding
                    try await release(saved, resolution: .confirmed)
                    if binding == refreshed, identity == saved.identity { receipt(closeStatus) }
                    return
                }
                checkedRequest = saved.id
                checkedRevision = snapshot["revision"].text
                let owner = snapshot.row("tasks", saved.taskID)
                let decisions = owner["active_attempt"]["progression"]["decisions"].items
                let active = snapshot.startRequest(for: saved.taskID)
                // The host names a grant after the operation that issued it.
                if saved.identity == client.identity, self.client?.identity == client.identity,
                   snapshot["incarnation"].text == saved.identity.incarnation,
                   let request = saved.request, request.authorizesTaskAccess, let command = request.body,
                   command["operation_id"].matchesIdentifier(.string(saved.operationID)),
                   command["task_id"].matchesIdentifier(.string(saved.taskID)),
                   owner["id"].matchesIdentifier(command["task_id"]), owner["project_id"].matchesIdentifier(.string(saved.projectID)),
                   owner["task_access"].revocableGrant.matchesIdentifier(.string(saved.operationID)) {
                    let refreshed = binding
                    try await release(saved, resolution: .confirmed)
                    if binding == refreshed, identity == saved.identity {
                        receipt("The saved authorization was recorded. Check the task for its current permission. Nothing was resent.")
                    }
                    return
                }
                if checkingClose {
                    message = "Close is still unconfirmed. Refresh and review the original chat before deciding. Nothing was resent."
                } else if let inspectionStatus {
                    message = inspectionStatus
                } else if saved.deliveryInspectionTarget != nil {
                    message = saved.identity == identity ? saved.deliveryStatus(in: snapshot, preview: deliveryPreview)
                        : "This operation belongs to an earlier connection. Inspect the original task. Nothing was resent."
                } else if saved.identity == client.identity, self.client?.identity == client.identity,
                          let end = saved.matchingEnd(in: snapshot, task: owner) {
                    let status = end.phase.label + (end.row["reason"].present ? " · " + end.row["reason"].text : "")
                    message = status + " · Matches the saved End request. Nothing was resent."
                } else if saved.withdrawnDraft(in: snapshot) {
                    message = "The task is back in Drafts. Resend the original withdrawal to check its receipt. Nothing was resent."
                } else if saved.identity == identity, let request = saved.request, request.kind == "progression",
                          let body = request.body, body["action"] == "fresh_plan", owner["project_id"].text == saved.projectID,
                          snapshot.workspacePlan(for: owner)["fresh_plan_parent"].matchesIdentifier(body["attempt_id"]) {
                    message = "The task shows a fresh plan from this run. Check History for the decision before clearing the request. Nothing was resent."
                } else if saved.recovery == .resend, saved.request?.ideaOutcomeVisible(in: snapshot) == true,
                          saved.request?.blocksWorkspaceEffect(in: snapshot) == false {
                    message = "The original version is no longer available. Resend the saved request to check its receipt. No task will start."
                } else if saved.request?.startAction == .start, owner["project_id"].text == saved.projectID,
                   active["start_id"].matchesIdentifier(.string(saved.operationID)) {
                    message = "Start is pending. \(active["reason"].text) Nothing was resent."
                } else if owner["project_id"].text == saved.projectID, let receipt = decisions.first(where: saved.matchesDecision) {
                    message = "Decision recorded · " + desktopWords(receipt["effect"]["outcome"].text) + ". Check History. Nothing was resent."
                } else {
                    message = "Workspace checked. Delivery is still unknown. Inspect the affected item before deciding. Nothing was resent."
                }
            } catch {
                guard generation == origin.generation, !Task.isCancelled else { return }
                if saved.permissionInspection != nil {
                    guard binding == origin, pending == saved, self.client?.identity == client.identity else { return }
                    if case DesktopError.changed = error { readFailed(.changed) }
                    showError("The permission decision is unconfirmed. Refresh and check request status. Nothing was resent.")
                    return
                }
                if saved.request?.isRestartResume == true {
                    guard pending == saved, restartReaderCurrent(client.identity, origin: origin, inspecting: true) else { return }
                    if case DesktopError.changed = error { readFailed(.changed); return }
                    lastResumeRequest = RestartRequestStatus(saved, reader: client.identity)
                    let guidance = (error as? DesktopError)?.localizedDescription ?? DesktopError.unavailable.localizedDescription
                    showError("The resume request is unconfirmed. Nothing was resent. \(guidance)")
                    return
                }
                if case DesktopError.changed = error { readFailed(.changed) }
                if let thread = saved.planThread {
                    guard pending == saved, self.client?.identity == client.identity,
                          saved.identity.instanceKey == client.identity.instanceKey else { return }
                    showError("Couldn’t verify this request. Refresh and try again. " + thread.unconfirmedPlan)
                    return
                }
                if saved.request?.isTargetReview == true {
                    runningTarget = nil
                    showError("Couldn’t match the saved target request to the current task and operation. Refresh and check request status again. Nothing was resent.")
                } else {
                    showError("Couldn’t check this request. Refresh and try again. Nothing was resent.")
                }
            }
        }
    }

    func reviewRecovery() {
        guard let pending, canRecover, storageAvailable, !busy, confirmation == nil, !state.isNull else { return }
        let title: String, effect: String
        switch pending.recovery {
        case .provider:
            title = "Reconcile provider checks"
            effect = "Find the original batch or close the request if it never started. No new check will start."
        case .resend:
            if pending.withdrawnDraft(in: state) {
                title = "Check withdrawal receipt"
                effect = "Send the same withdrawal ID and earlier task version to check the original receipt. This cannot start or queue the task."
            } else {
                title = "Resend saved request"
                effect = "Delivery is still unknown. This sends the original request with the same ID. If it never arrived, the service can carry it out now. Do not send a new request for the same change."
            }
        case .inspect: return
        }
        var detail = effect + "\n\n" + pending.title + "\n" + pending.detail
        if let thread = pending.planThread, let command = pending.request?.body?["command"] {
            if pending.request?.decidesPlan == true {
                let action = command["kind"] == "approve_chat_plan" ? "Approve plan" : "Create selected drafts"
                let version = command["head"]["version"].number ?? 0
                detail = effect + "\n\n\(action) · Version \(version) · " + command["head"]["digest"].text +
                    "\nInspect the original selection before resending\n\(thread.planStatusCommand) --version \(version)"
            } else {
                detail += "\n" + thread.planReference
            }
            detail += "\n\nOriginal operation · \(pending.operationID)"
            if let source = pending.planSource.fields["head"] {
                detail += "\nSource v\(source["version"].number ?? 0) · " + source["digest"].text
            }
            if command["kind"] == "save_chat_plan" {
                if command["plan"].hasPlanInputs { detail += "\n" + command["plan"]["handoff"]["source"].planSourceLabel }
                for group in command["plan"]["items"].items {
                    detail += "\n\n" + group.draftTitle + (group["selected"].flag ? " · Selected" : " · Skipped")
                    for id in group["request_ids"].items { detail += "\n" + command["plan"].row("requests", id.text)["text"].text }
                    detail += "\n" + group["rationale"].text + "\n" + command["plan"].planDescription(for: group) + "\n" + group["finish_line"].text
                    for input in command["plan"].planInputLines(group) { detail += "\n" + input }
                    if group["prerequisite_id"].present {
                        detail += "\nRequires · " + command["plan"].row("items", group["prerequisite_id"].text).draftTitle
                    }
                }
            }
        }
        confirmation = DesktopConfirmation(title: title, detail: detail,
                                            binding: binding, action: .recover(pending))
    }

    func reviewRemoval() {
        guard let pending, !busy, !readOnly, storageAvailable, confirmation == nil, !state.isNull else { return }
        if (pending.deliveryInspectionTarget != nil || pending.request?.isTargetReview == true ||
            pending.request?.cleansWorkspace == true || pending.request?.setsCapacity == true ||
            pending.request?.setsRepository == true || pending.request?.resumesReviewCommit == true) &&
            (checkedRequest != pending.id || checkedRevision != binding.revision) {
            showError("Check request status before removing the local record.")
            return
        }
        let draft = pending.formID == nil ? "" : " The linked draft stays locked because its outcome is unknown."
        let removal = pending.request?.isRestartResume == true
            ? "Removing this local record cannot cancel work or prove the request was never delivered. A new request could repeat the action."
            : "Check the affected item first. Removing this local record cannot stop work or undo changes. A new request could repeat the action."
        confirmation = DesktopConfirmation(title: "Remove saved request",
            detail: removal + draft + "\n\n" + pending.title + "\n" + pending.inspectionDetail,
            binding: binding, action: .remove(pending))
    }

    func cancelConfirmation() {
        confirmation?.delivery?.draft.allowInput = false
        if let review = confirmation, preparation?.requestID == review.id {
            stopPreparation()
        }
        confirmation = nil
    }

    func reviewDiscard() {
        guard readOnly, hasOpenWork, !busy, confirmation == nil else { return }
        confirmation = DesktopConfirmation(title: "Discard unsaved work",
            detail: "Discard unsaved edits, then reload the workspace? This cannot be undone. Saved requests and local drafts remain on disk.",
            binding: binding, action: .discardDraft)
    }

    func confirm(endChoice: EndChoice? = nil) {
        guard var review = confirmation else { return }
        if busy {
            guard case .stopTarget = review.action else { return }
        }
        // Return and keypad Enter must be harmless even when the destructive button has focus.
        if review.requiresExplicitConfirmation || review.endsTask || review.changesDependency,
           let event = NSApp?.currentEvent,
           event.type == .keyDown || event.type == .keyUp, event.keyCode == 36 || event.keyCode == 76 { return }
        confirmation = nil
        if case .stopTarget(let saved, let command) = review.action {
            guard binding == review.binding, pending == saved, canStopTargetReview else {
                showError("The operation changed. Refresh and check request status.")
                return
            }
            checkTargetStop(saved, confirmed: command)
            return
        }
        if review.endsTask {
            guard let endChoice, case .send(let request, let saved, nil, nil, nil) = review.action,
                  review.binding == binding, identity == saved.identity, endEditBlock == nil,
                  saved.matchesTaskScope(request, in: state), var body = request.body else {
                showError(DesktopError.stale.localizedDescription)
                return
            }
            if !review.retryingEnd { body["choice"] = .string(endChoice.rawValue) }
            let selected = DesktopRequest(path: request.path, body: body)
            do {
                try validateSelection(selected)
                let record = try SavedMutation(identity: saved.identity, revision: binding.revision,
                                               projectID: projectID, taskID: taskID, request: selected,
                                               title: review.title, detail: review.detail + (review.retryingEnd ? "" : "\n\n" + endChoice.summary),
                                               snapshot: state)
                review.action = .send(selected, record, nil, nil, nil)
                if preparation?.taskID == taskID { stopPreparation() }
            } catch { showError(error.localizedDescription); return }
        }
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
            var afterIdea: (() -> Void)?
            defer {
                if self.generation == review.binding.generation {
                    self.busy = false
                    self.mutationTask = nil
                    afterIdea?()
                    if !self.busy { self.refresh() }
                }
            }
            do {
                switch review.action {
                case .discardDraft, .stopTarget: return
                case .send(let request, var saved, let form, let validate, let success):
                    let current: J
                    do {
                        if let control = review.writerControl {
                            guard self.matchesWriter(review, in: self.state), let run = self.preparation,
                                  run.scope(in: self.state).supportsWorkspace else {
                                throw DesktopError.stale
                            }
                            let local = try await inspectWriterProbe(control.writer, model: self, fullAccess: run.needsGrant)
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
                    if request.isRestartResume {
                        guard sameRevision, self.identity == saved.identity, saved.request == request,
                              try request.reviewedRestart(in: current, original: self.state) == request
                        else { throw DesktopError.stale }
                    }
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
                    guard !request.blocksWorkspaceEffect(in: current, taskID: saved.taskID, projectID: saved.projectID),
                          !request.conflictsWithEnd(in: current),
                          saved.replacementCurrent(in: current), saved.localCheckCurrent(in: current),
                          saved.writerActivationCurrent(in: current),
                          saved.teamGuidesCurrent(in: current), review.replacementRemoteRetry == request.replacementRemoteRetry(in: current),
                          review.setupPermission == self.setupPermissionReview(request, in: current) else {
                        throw DesktopError.stale
                    }
                    try self.validatePermissionDecision(request, in: current)
                    if request.isPermissionDecision {
                        guard saved.identity == client.identity, saved.permissionInspection?.matches(request, in: current) == true
                        else { throw DesktopError.stale }
                    }
                    try self.validateCheckpoint(request, in: current)
                    try self.validateCancellation(request, in: current)
                    try self.validateTaskAccess(request, in: current)
                    if let run = self.preparation, run.requestID == review.id,
                       !run.projectSetup, !run.main, run.replacement == nil {
                        let task = current.row("tasks", run.taskID)
                        guard task.isolatedTask, current.workspaceRunIssue(for: task) == nil,
                              current.workspacePlan(for: task) == self.state.workspacePlan(for: self.state.row("tasks", run.taskID))
                        else { throw DesktopError.stale }
                    }
                    if request.stopsExactProcess {
                        guard let stop = review.stopRecovery, self.reviewedStop(request, in: current) == stop else {
                            throw DesktopError.stale
                        }
                    }
                    if request.chatCommand {
                        guard self.chatContextMatches(request), saved.matchesChatScope(request, in: current),
                              !WorkspaceIndex(current).restoreHeld else { throw DesktopError.stale }
                        if request.kind == "limits", let command = request.body {
                            var limits = command.fields
                            for key in ["operation_id", "kind", "trim_key"] { limits[key] = nil }
                            let preview = try await client.read("/api/chat/limits", body: .object(limits))
                            guard preview == review.chatPreview, preview.chatPreviewMatches(current["chat"], limits: command),
                                  preview.matches(command, "trim_key"),
                                  self.binding == review.binding, self.chatContextMatches(request) else { throw DesktopError.stale }
                        }
                    }
                    if let thread = saved.planThread {
                        try await client.checkPlan(saved, snapshot: current)
                        guard self.binding == review.binding, self.identity == saved.identity, self.terminalOwner.isEmpty,
                              self.visibleProjectID.isEmpty || self.visibleProjectID == thread["project_id"].text,
                              request.planCommand == nil || (self.chatTarget?.row(in: current).planThread == thread &&
                                self.chatBlock() == nil) else { throw DesktopError.stale }
                    }
                    if request.endsTask || request.redirectsDependency {
                        guard self.endEditBlock == nil, saved.matchesTaskScope(request, in: current) else { throw DesktopError.stale }
                    }
                    if request.setsStartingBranch || request.setsRepository {
                        guard saved.matchesTaskScope(request, in: current), self.page == .projects,
                              !self.hasOpenWork, self.preparation == nil else { throw DesktopError.stale }
                    }
                    if request.setsRepository, let command = request.body {
                        let list = try await client.read("/api/delivery/repositories", body: ["project_id": command["project_id"]])
                        guard self.binding == review.binding, list["version"] == command["expected_version"],
                              list["repositories"].items.contains(command["repository"]) else { throw DesktopError.stale }
                    }
                    if request.branchChoice != nil || request.approvesWorkspace {
                        try await client.recheckStartingBranch(request, projectID: saved.projectID)
                        guard self.binding == review.binding, self.identity == saved.identity else { throw DesktopError.stale }
                    }
                    if request.setsCapacity {
                        try self.validateSelection(request)
                        guard saved.matchesTaskScope(request, in: current) else { throw DesktopError.stale }
                    }
                    if request.cleansWorkspace {
                        guard let preview = review.cleanupPreview, let command = request.body,
                              self.cleanupBlock == nil, saved.matchesTaskScope(request, in: current),
                              let digest = DesktopRequest.reviewDigest([preview]) else { throw DesktopError.stale }
                        let latest = try await client.read("/api/workspace/cleanup-preview", body: command.cleanupQuery)
                        guard self.binding == review.binding, self.identity == saved.identity, self.cleanupBlock == nil,
                              latest.permitsCleanup(command, summary: current.cleanupSummary(self.task)),
                              DesktopRequest.reviewDigest([latest]) == digest else { throw DesktopError.stale }
                    }
                    if request.resumesReviewCommit {
                        guard let proposal = review.commitPreview, let command = request.body,
                              self.reviewCommitBlock == nil, saved.matchesTaskScope(request, in: current),
                              let digest = DesktopRequest.reviewDigest([proposal]) else { throw DesktopError.stale }
                        let owner = current.row("tasks", saved.taskID)
                        let latest = try await client.read("/api/workspace/rounds", body: owner.roundsQuery)
                        guard latest.permitsReviewCommit(owner, in: current), latest.matches(command, "preview", "action"),
                              DesktopRequest.reviewDigest([latest]) == digest, self.binding == review.binding,
                              self.reviewCommitBlock == nil else { throw DesktopError.stale }
                    }
                    if request.isTargetReview {
                        guard let command = request.body, let offer = review.targetOffer, saved.identity == client.identity,
                              let pin = self.targetReviewPin(in: self.state), pin == self.targetReviewPin(in: current),
                              saved.matchesTaskScope(request, in: current) else { throw DesktopError.stale }
                        let view = try await client.read("/api/delivery/target", body: command["target"].targetReviewQuery())
                        guard self.binding == review.binding, self.identity == saved.identity, pin == self.targetReviewPin(in: self.state),
                              DesktopRequest.reviewDigest([view]) == offer, view.matchesTargetReviewPlan(in: current),
                              view.permitsTargetReview(command) else { throw DesktopError.stale }
                        try self.validateSelection(request)
                    }
                    if request.isDelivery {
                        guard let delivery = review.delivery, let body = request.body, self.deliveryBlock == nil,
                              delivery.matches(body, model: self), saved.matchesTaskScope(request, in: current) else {
                            throw DesktopError.stale
                        }
                        let checked = try await client.read("/api/delivery/preview", body: body.deliveryQuery)
                        var expected = delivery.preview
                        if delivery.action == .cancel { expected["progress"] = checked["progress"] }
                        guard let digest = DesktopRequest.reviewDigest([expected]), DesktopRequest.reviewDigest([checked]) == digest,
                              checked.permitsDelivery(body), self.binding == review.binding,
                              self.deliveryBlock == nil, delivery.matches(body, model: self) else { throw DesktopError.stale }
                    }
                    if request.approvesWorkspace {
                        guard let draft = self.workspaceSetup, let preview = review.workspacePreview,
                              draft.matches(request, model: self), saved.matchesTaskScope(request, in: current)
                        else { throw DesktopError.stale }
                        let checked = try await client.read("/api/workspace/preview", body: draft.query)
                        // Free space can fluctuate. Recheck sufficiency and pin all other reviewed inputs.
                        var expected = preview
                        expected["free_bytes"] = checked["free_bytes"]
                        guard let digest = DesktopRequest.reviewDigest([expected]), DesktopRequest.reviewDigest([checked]) == digest,
                              checked.coversEdits(draft.query), checked.workspaceApprovalIssue == nil,
                              self.binding == review.binding, draft.matches(request, model: self) else { throw DesktopError.stale }
                    }
                    if request.queuesTask || request.startAction != nil || request.creationCommand?["starting_branch"].present == true ||
                        request.ideaCommand != nil || request.draftIntake ||
                        request.kind == "remove_dependency" {
                        guard saved.ticketRetryBlock(in: current) == nil else { throw DesktopError.stale }
                    }
                    if let action = request.startAction, self.taskStartBlock(action) != nil {
                        throw DesktopError.stale
                    }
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
                        let checkEdits = request.authorizesTaskAccess || request.savesTaskChoices || request.endsTask ||
                            request.redirectsDependency || request.approvesWorkspace || request.resumesReviewCommit || request.cleansWorkspace
                        let version = request.isDelivery || request.isTargetReview
                            ? self.task["version"].number : (checkEdits ? request.body?["expected_version"].number : nil)
                        try await self.journal.save(saved, form: form, accessVersion: version)
                    } catch {
                        if form != nil, self.generation == review.binding.generation {
                            self.formsAvailable = false
                            self.storageAvailable = false
                        }
                        throw error
                    }
                    try Task.checkCancellation()
                    if review.writerControl != nil || request.isPermissionDecision || review.stopRecovery != nil ||
                        review.reviewsDelivery || request.setsRepository || request.resumesReviewCommit ||
                        request.cleansWorkspace || request.setsCapacity {
                        do {
                            if request.setsRepository {
                                guard saved.matchesTaskScope(request, in: self.state), self.page == .projects,
                                      !self.hasOpenWork else { throw DesktopError.stale }
                            }
                            if request.setsCapacity || request.isTargetReview {
                                try self.validateSelection(request)
                                guard self.identity == saved.identity, saved.matchesTaskScope(request, in: self.state)
                                else { throw DesktopError.stale }
                            }
                            if request.cleansWorkspace {
                                guard self.identity == saved.identity, self.cleanupBlock == nil,
                                      saved.matchesTaskScope(request, in: self.state) else { throw DesktopError.stale }
                            }
                            if request.resumesReviewCommit {
                                guard self.reviewCommitBlock == nil, saved.matchesTaskScope(request, in: self.state)
                                else { throw DesktopError.stale }
                            }
                            if let delivery = review.delivery {
                                guard self.deliveryBlock == nil, let body = request.body, delivery.matches(body, model: self),
                                      saved.matchesTaskScope(request, in: self.state) else { throw DesktopError.stale }
                            }
                            guard self.binding == review.binding,
                                  review.writerControl == nil || self.matchesWriter(review, in: self.state),
                                  review.stopRecovery == nil || self.reviewedStop(request, in: self.state) == review.stopRecovery,
                                  review.setupPermission == self.setupPermissionReview(request, in: self.state)
                            else { throw DesktopError.stale }
                            try self.validatePermissionDecision(request, in: self.state)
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
                    guard self.binding == review.binding, saved.replacementCurrent(in: self.state),
                          !request.approvesWorkspace || self.workspaceSetup?.matches(request, model: self) == true else {
                        if request.isRestartResume { throw DesktopError.stale }
                        try await self.release(saved, resolution: .refused)
                        if self.reconnecting, let run = self.preparation, run.requestID == review.id {
                            run.requestID = nil
                            return
                        }
                        throw DesktopError.stale
                    }
                    afterIdea = try await self.deliver(request, saved: saved, client: client, review: review,
                                                       validate: validate, success: success)
                case .recover(let saved):
                    guard self.canRecover, saved.identity == client.identity, self.pending == saved, let request = saved.request,
                          try await self.journal.load(saved.identity.instanceKey, checkForms: true,
                                                     finishTransitions: saved.planThread == nil) == saved,
                          self.binding == review.binding else { throw DesktopError.stale }
                    try Task.checkCancellation()
                    if saved.recovery == .resend {
                        let current = try await client.read("/api/state")
                        guard self.binding == review.binding, current["revision"].text == self.checkedRevision,
                              self.canRecover,
                              !request.blocksWorkspaceEffect(in: current, taskID: saved.taskID, projectID: saved.projectID),
                              !request.conflictsWithEnd(in: current), saved.replacementCurrent(in: current),
                              saved.writerActivationCurrent(in: current, reconciling: true),
                              saved.localCheckCurrent(in: current, reconciling: true),
                              saved.ticketRetryBlock(in: current, replay: true) == nil, !Task.isCancelled else {
                            self.checkedRequest = nil
                            throw DesktopError.stale
                        }
                        try self.validateCancellation(request, in: current)
                        if saved.planThread != nil {
                            try await client.checkPlan(saved, snapshot: current)
                            guard self.binding == review.binding, self.pending == saved, self.canRecover else { throw DesktopError.stale }
                        }
                        if request.branchChoice != nil && !request.ideaOutcomeVisible(in: current) {
                            try await client.recheckStartingBranch(request, projectID: saved.projectID)
                            guard self.binding == review.binding, self.pending == saved, self.canRecover else { throw DesktopError.stale }
                        }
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
                    _ = try await self.deliver(request, saved: saved, client: client, review: review, validate: nil, success: nil)
                case .remove(let saved):
                    guard self.pending == saved else { throw DesktopError.stale }
                    if saved.request?.cleansWorkspace == true || saved.request?.setsCapacity == true || saved.request?.isTargetReview == true {
                        guard self.checkedRequest == saved.id, self.checkedRevision == self.binding.revision,
                              self.binding == review.binding else { throw DesktopError.stale }
                    }
                    try await self.release(saved)
                    if self.lastResumeRequest?.mutationID == saved.id { self.lastResumeRequest = nil }
                    self.message = "Removed the local record. This did not change the service or confirm delivery."
                }
            } catch {
                guard !Task.isCancelled, self.generation == review.binding.generation else { return }
                if case .recover(let saved) = review.action, saved.request?.decidesPlan == true {
                    self.checkedRequest = nil
                }
                let problem = error as? DesktopError ?? .unavailable
                switch problem {
                case .storage, .olderJournal, .pending: self.storageAvailable = false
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
                } else if review.targetOffer != nil {
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Refresh and review target changes again."
                        : "Target request unconfirmed. Refresh and check request status before trying again. Nothing will be resent.")
                } else if let delivery = review.delivery {
                    let note = self.pending == nil
                        ? problem.localizedDescription + " Request a fresh preview before continuing."
                        : review.title + " · Request unconfirmed. Refresh and choose Check request status. Nothing will be resent."
                    delivery.draft.invalidate(note)
                    self.showError(note)
                } else if case .send(let request, let saved, _, _, _) = review.action, request.isRestartResume {
                    guard self.binding == review.binding, self.client?.identity == saved.identity else { return }
                    if self.pending == saved {
                        self.lastResumeRequest = RestartRequestStatus(saved, reader: saved.identity)
                        self.showError("Resume request unconfirmed. Check request status before requesting more work. " + problem.localizedDescription)
                    } else if self.pending == nil {
                        self.showError(problem.localizedDescription)
                    }
                } else if case .send(let request, _, _, _, _) = review.action, request.setsCapacity {
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Refresh and review the current limits before changing them."
                        : "Limit change unconfirmed. Check request status before changing it again. Nothing will be resent.")
                } else if review.cleanupPreview != nil {
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Refresh the task and review its workspaces again."
                        : "Cleanup is unconfirmed. Check request status and inspect task storage. Nothing will be resent.")
                } else if review.commitPreview != nil {
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Refresh Local review commits and review the proposal again."
                        : "Local commit outcome unconfirmed. Check request status and Local review commits. Nothing will be resent.")
                } else if review.approvesWorkspace {
                    self.workspaceSetup?.invalidatePreview()
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Preview workspace setup again before saving."
                        : "We can’t confirm the setup change. Check request status and the saved task before trying again.")
                } else if review.reviewsStartingBranch {
                    if self.pending == nil, self.binding == review.binding,
                       case .send(let request, _, _, _, _) = review.action, let command = request.ideaCommand {
                        afterIdea = { self.keepConversionChoice(command) }
                    }
                    self.showError(self.pending == nil
                        ? problem.localizedDescription + " Refresh local branches and review the selected starting branch."
                        : "The request is unconfirmed. Check request status and the saved project or task before trying again.")
                } else if review.authorizesReviewerReplacement, self.pending == nil, case .refused = problem {
                    self.showError("The service refused this replacement. Check the refreshed review history and choose again before authorizing a new delivery.")
                } else if case .send(let request, let saved, _, _, _) = review.action,
                          request.isPermissionDecision, self.pending == saved {
                    self.showError("Decision unconfirmed. Check the saved request and Needs you. Don’t send the decision again.")
                } else {
                    self.showError(problem.localizedDescription)
                }
            }
        }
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
                let remaining = form.uncheckedIdeas
                if let remaining { localForms.insert(remaining, at: index) }
                finishWrite(id, saved: remaining)
                if editingIdeaID == id { editingIdeaID = nil }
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
        if runningTarget == saved.id { runningTarget = nil }
        if case .stopTarget(let original, _) = confirmation?.action, original == saved { confirmation = nil }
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

    private func finishPlan(_ saved: SavedMutation, status: J, inspection: DesktopIdentity? = nil) async throws {
        let current = binding, result = status["receipt"], detail = result["detail"]
        let connected = inspection ?? saved.identity
        guard let thread = saved.planThread, status["thread"] == thread, client?.identity == connected,
              connected.instanceKey == saved.identity.instanceKey, pending == saved, !Task.isCancelled
        else { throw DesktopError.uncertain }
        if let input = saved.request?.ideaCommand?["ideas"].items.first {
            let idea = state.ideaRow(input.id)
            if idea["version"].follows(input["expected_version"]), !idea.matchesSavedIdea(input) { throw DesktopError.uncertain }
        }
        try await release(saved, resolution: .confirmed)
        guard current == binding, client?.identity == connected else { return }
        let version = status["review"]["head"]["version"].number ?? 0
        let original = detail["original_operation_id"].present ? detail["original_operation_id"].text : saved.operationID
        var note = "Plan v\(version) · \(saved.title) confirmed · \(original)"
        if connected == saved.identity, let command = saved.request?.planCommand, command["kind"] == "save_chat_plan" {
            let key = saved.identity.planKey(command["thread"])
            if let edits = chatPlanEdits[key], command["plan"].matchesSavedEdits(edits) { chatPlanEdits[key] = nil }
        }
        if result["entity_kind"] == "task" { note += "\nCreated in Backlog · " + result["entity_id"].text }
        let states = status["items"].items.filter { !$0["link"].isNull }.map { $0["blocked"].flag ? "held" : $0["state"].text }
        if !states.isEmpty { note += "\nCurrent drafts · " + states.joined(separator: ", ") }
        if inspection != nil {
            if original != saved.operationID { note += "\nChecked request · " + saved.operationID }
            note += "\nInspect this version and its draft links read-only in this workspace\n\(thread.planStatusCommand) --version \(version)"
        }
        receipt(note)
    }

    private func deliver(_ request: DesktopRequest, saved: SavedMutation, client: NativeClient,
                         review: DesktopConfirmation, validate: ((J) -> Bool)?, success: ((J) -> Void)?) async throws -> (() -> Void)? {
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
            case .provider:
                guard var body = request.body else { throw DesktopError.storage }
                body["kind"] = "provider_validation_reconcile"
                response = try await client.send(DesktopRequest(path: request.path, body: body))
            case .resend, nil:
                if request.isPermissionDecision {
                    guard recovery == nil, pending == saved, binding == review.binding,
                          identity == saved.identity, client.identity == saved.identity, !readOnly, terminalOwner.isEmpty,
                          saved.permissionInspection?.matches(request, in: state) == true
                    else { throw DesktopError.uncertain }
                }
                if request.isRestartResume {
                    guard recovery == nil, saved.request == request, saved.identity == client.identity, pending == saved,
                          restartReaderCurrent(client.identity, origin: review.binding, inspecting: false)
                    else { throw DesktopError.uncertain }
                }
                if request.isTargetReview {
                    guard recovery == nil, review.targetOffer != nil, saved.request == request,
                          saved.identity == client.identity, pending == saved else { throw DesktopError.uncertain }
                    targetOffer = nil
                    targetReadID = UUID()
                    if request.stoppableTargetReview { runningTarget = saved.id }
                }
                if let delivery = review.delivery, request.isDelivery,
                   [.create, .open, .update, .merge].contains(delivery.action) {
                    activeDeliveryStop = ActiveDeliveryStop(delivery: delivery, saved: saved, binding: review.binding)
                }
                defer {
                    if activeDeliveryStop?.saved.id == saved.id { activeDeliveryStop = nil }
                }
                response = try await client.sendReviewed(request)
            }
        } catch {
            try Task.checkCancellation()
            if request.isRestartResume { throw error }
            if request.isPermissionDecision, readOnly || pending != saved || binding != review.binding || identity != saved.identity {
                throw DesktopError.uncertain
            }
            if case DesktopError.unsupported = error, request.path == "/api/ledger/memory", recovery == nil {
                try await release(saved, resolution: .refused)
                throw error
            }
            switch error {
            case DesktopError.refused(let terminal), DesktopError.localCheckRefused(_, let terminal), DesktopError.ideaRefused(_, let terminal),
                 DesktopError.startRefused(_, let terminal), DesktopError.chatRefused(_, let terminal):
                if recovery == nil || (terminal && saved.planThread == nil) {
                    try await release(saved, resolution: .refused)
                    throw error
                }
            default: break
            }
            if case DesktopError.changed = error { throw DesktopError.changed }
            throw DesktopError.uncertain
        }
        try Task.checkCancellation()
        if request.isPermissionDecision, readOnly || pending != saved || identity != saved.identity { throw DesktopError.uncertain }
        if request.isTargetReview {
            let snapshot = try await client.read("/api/state")
            try await settleTargetReview(saved, client: client, snapshot: snapshot, origin: review.binding, response: response)
            return nil
        }
        let result = response["result"]
        guard review.binding == binding, saved.matchesReviewedResult(result, snapshot: state, replay: recovery == .resend),
              recovery != nil || matchesSnapshot(request, result: result),
              validate?(response) != false else { throw DesktopError.uncertain }
        if request.isRestartResume {
            if try await finishRestart(saved, result: result, reader: client.identity, origin: review.binding, inspecting: false),
               review.binding == binding, identity == saved.identity, pending == nil, !Task.isCancelled,
               lastResumeRequest?.mutationID == saved.id {
                success?(response)
            }
            return nil
        }
        if saved.planThread != nil {
            guard let status = try await client.planReceipt(saved), status["receipt"] == result else { throw DesktopError.uncertain }
            let latest = try await client.read("/api/state")
            guard binding == review.binding, identity == saved.identity, pending == saved, !Task.isCancelled,
                  status.planLinksMatch(latest) else { throw DesktopError.uncertain }
            if recovery == nil, let command = request.ideaCommand, command["kind"] == "convert_chat_idea" {
                let created = latest.row("tasks", result["entity_id"].text), pin = command["prerequisite"]
                let dependencies = created["dependencies"].items.map { $0["task_id"] }
                guard created["version"] == result["version"], created["project_id"].text == saved.projectID,
                      created.matchesConvertedIdea(state.ideaRow(command["idea_id"].text)),
                      dependencies == (pin.isNull ? [] : [pin["task_id"]]), latest.confirmsStartingBranch(command, task: created),
                      latest.workspacePlan(for: created)["edits"].items.isEmpty, latest.startRequest(for: created.id).isNull,
                      state.row("tasks", created.id).isNull else { throw DesktopError.uncertain }
            }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await finishPlan(saved, status: status)
            guard recovery == nil, refreshed == binding, identity == saved.identity, !Task.isCancelled, let success else { return nil }
            return { success(request.planCommand == nil ? response : status) }
        }
        if request.resumesReviewCommit {
            guard let preview = review.commitPreview, identity == saved.identity else { throw DesktopError.uncertain }
            let latest = try await client.read("/api/state")
            let owner = latest.row("tasks", saved.taskID)
            let plan = latest.workspacePlan(for: owner)
            guard latest["incarnation"].text == saved.identity.incarnation,
                  owner["id"].matchesIdentifier(.string(saved.taskID)), owner["project_id"].matchesIdentifier(.string(saved.projectID)),
                  plan["task_branch"] == preview["branch"], plan["reserved_base"] == preview["base"],
                  owner["active_attempt"]["id"].matchesIdentifier(task["active_attempt"]["id"]),
                  latest.row("projects", saved.projectID).matches(project, "repository_identity", "repository_path")
            else { throw DesktopError.uncertain }
            let rounds = try await client.read("/api/workspace/rounds", body: owner.roundsQuery)
            guard review.binding == binding, identity == saved.identity, rounds.matchesRoundPlan(plan),
                  !Task.isCancelled else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            if binding == refreshed && identity == saved.identity {
                success?(rounds)
                receipt("Request recorded. Current status · " + rounds.roundStatus + ". Check Local review commits for details.")
            }
            return nil
        }
        if request.isDelivery {
            guard let delivery = review.delivery, let target = saved.deliveryInspectionTarget,
                  target.sameDeliveryTarget(result["detail"]["target"]) else { throw DesktopError.uncertain }
            let stopping = delivery.action == .cancel
            let observedID = stopping ? saved.deliveryScope?["prior"] : J.string(saved.operationID)
            let latest, status: J
            do {
                latest = try await client.read("/api/state")
                let summary = latest.delivery(for: target)
                guard let observedID, observedID.deliveryUUID, summary["operation_id"] == observedID,
                      summary["commit"].isNull || delivery.preview["head"].isNull || summary["commit"] == delivery.preview["head"],
                      !summary["state"].oneOf("merged", "rework") ||
                        (summary["commit"].validWorkspaceCommit && summary["commit"] == delivery.preview["head"]),
                      latest["incarnation"].text == saved.identity.incarnation,
                      latest.row("projects", saved.projectID).matches(project, "repository_identity", "repository_path")
                else { throw DesktopError.uncertain }
                let owner = latest.row("tasks", saved.taskID)
                let stillOwned = owner.acceptedDeliveryTarget.sameDeliveryTarget(target) &&
                    latest.workspacePlan(for: owner)["task_branch"].validTaskBranch
                if summary["state"] == "merged" || (stillOwned && summary["state"] != "rework") {
                    status = try await client.read("/api/delivery/preview", body: target.localDeliveryQuery)
                    guard status.excludesPrivateInputs(of: state.workspacePlan(for: task)),
                          status["selected_input"] == delivery.preview["selected_input"],
                          status.matchesDeliveryRecord(summary),
                          ["repository", "branch", "target_branch", "base", "head", "pr_url"].allSatisfy({ key in
                              let reviewed = delivery.preview[key]
                              return reviewed.isNull || status[key].isNull || reviewed.text.utf8.elementsEqual(status[key].text.utf8)
                          }) else { throw DesktopError.uncertain }
                    if status["state"] == "merged" {
                        guard status.matches(delivery.preview, "repository", "pr_number", "pr_url", "pr_head"),
                              status["pr_head"] == summary["commit"], status["merged_commit"].validWorkspaceCommit,
                              status["target_branch"].sameBranch(delivery.preview["target_branch"]) else { throw DesktopError.uncertain }
                    }
                } else {
                    status = summary
                }
            } catch DesktopError.changed { throw DesktopError.changed }
            catch {
                guard binding == review.binding, !Task.isCancelled else { return nil }
                let note = stopping ? "Stop request recorded. The original operation’s outcome is unconfirmed. Check request status." :
                    saved.title + " · Request recorded. Couldn’t verify the outcome. Check request status before continuing."
                delivery.draft.invalidate(note)
                showError(note)
                return nil
            }
            guard review.binding == binding, identity == saved.identity, !Task.isCancelled else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            guard binding == refreshed, identity == saved.identity else { return nil }
            if latest.row("tasks", saved.taskID).acceptedDeliveryTarget.sameDeliveryTarget(target) {
                delivery.draft.recorded(status, stopping: stopping)
            }
            if stopping {
                receipt("Stop requested. Work may have continued. Original operation · " + status.deliveryLabel)
            } else if status["state"] == "rework" {
                let owner = latest.row("tasks", saved.taskID)
                let next = latest.taskWait(owner) ?? "Review the task for the next step."
                receipt("Changes requested locally. The PR has not been updated. " + next)
            } else if status["state"] == "merged" {
                receipt("Merge confirmed · " + status["merged_commit"].text + ". Your checkout is unchanged.")
            } else {
                let reason = status["reason"].present ? status["reason"].text : "Review progress in Changes."
                receipt("Request recorded. Current status · " + status.deliveryLabel + ". " + reason)
            }
            return nil
        }
        if request.approvesWorkspace {
            let latest: J
            do { latest = try await client.read("/api/state") }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            guard review.binding == binding, identity == saved.identity, let preview = review.workspacePreview,
                  latest["incarnation"].text == saved.identity.incarnation,
                  latest.row("projects", saved.projectID).matches(project, "repository_identity", "repository_path"),
                  request.confirmedWorkspace(result, preview: preview, in: latest, projectID: saved.projectID)
            else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            guard binding == refreshed, identity == saved.identity else { return nil }
            workspaceSetup = nil
            receipt(latest.workspacePlan(for: task)["needs_review"].flag
                ? "Setup saved. Inputs changed again. Review them before starting."
                : "Workspace setup saved. Choose Queue task or Start separately.")
            return nil
        }
        if request.chatCommand {
            let latest: J
            do { latest = try await client.read("/api/state") }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            guard review.binding == binding, identity == saved.identity,
                  let status = request.chatOutcome(result, before: state, after: latest) else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            guard binding == refreshed, identity == saved.identity else { return nil }
            if request.kind == "open" {
                let row = latest["chat"].row("rows", result["entity_id"].text)
                projectID = row["project_id"].text
                chatTarget = ChatTarget(row)
            }
            receipt(status)
            success?(response)
            return nil
        }
        if request.setsCapacity, let body = request.body {
            let owner = body["project_id"]
            let latest = try await client.read("/api/state")
            guard binding == review.binding, identity == saved.identity, latest["incarnation"].text == saved.identity.incarnation,
                  saved.matchesCapacityOwner(in: latest),
                  latest["capacity"]["version"] == result["version"],
                  request.kind == "set_provider_capacity"
                    ? latest.providerRow(body["provider"]).matches(body, "limit", "manager_limit")
                    : latest.taskLimitRow(owner)["limit"] == body["limit"]
            else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            if binding == refreshed && identity == saved.identity {
                let name = owner.isNull ? "All projects combined" : latest.row("projects", owner.text)["display_name"].text
                receipt(name + " · " + latest.capacityUsage(body) + ". Current work continues.")
            }
            return nil
        }
        if request.cleansWorkspace {
            let latest = try await client.read("/api/state")
            let owner = latest.row("tasks", saved.taskID)
            let summary = latest.cleanupSummary(owner)
            guard review.binding == binding, identity == saved.identity, latest["incarnation"].text == saved.identity.incarnation,
                  owner["id"].matchesIdentifier(result["entity_id"]), owner["version"] == result["version"],
                  owner["project_id"].matchesIdentifier(.string(saved.projectID)),
                  latest.row("projects", saved.projectID).matches(project, "repository_path", "repository_identity"),
                  !summary.isNull,
                  result["state"] != "workspace_cleaned" || (summary["remaining_count"] == 0 && summary["bytes"] == 0)
            else { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            guard binding == refreshed, identity == saved.identity else { return nil }
            switch result["state"].text {
            case "workspace_cleaned": receipt("Task workspace cleanup completed.")
            case "result_discarded":
                receipt("Result discarded. You can no longer publish it. Check task storage for remaining workspaces.")
            case "workspace_retained", "cleanup_held":
                message = "Cleanup incomplete. " + summary["reason"].text + " Review task storage before continuing."
            default: throw DesktopError.uncertain
            }
            return nil
        }
        if request.endsTask || request.redirectsDependency {
            let latest: J
            do { latest = try await client.read("/api/state") }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            guard review.binding == binding, identity == saved.identity, let body = request.body else { throw DesktopError.uncertain }
            let message: String
            if request.endsTask {
                guard let end = request.confirmedEnd(result, previous: state, latest: latest) else { throw DesktopError.uncertain }
                message = end.phase.label + (end.row["reason"].present ? " · " + end.row["reason"].text : "")
                // Keep the exact task visible when its attention item or live session disappears.
                if taskID == saved.taskID && projectID == saved.projectID {
                    clearTarget()
                    if case .live? = queueFocus { queueFocus = nil }
                }
            } else {
                let changed = latest.row("tasks", saved.taskID)
                guard var links = state.row("tasks", saved.taskID).dependencyIDs,
                      links.remove(body["from_task_id"].text) != nil, links.insert(body["to_task_id"].text).inserted,
                      changed["project_id"].text == saved.projectID, changed["version"] == result["version"],
                      changed["lifecycle"] == "backlog", changed.fields["active_attempt"] == J.null,
                      latest.startRequest(for: changed.id).isNull, changed.dependencyIDs == links
                else { throw DesktopError.uncertain }
                message = "Dependency changed. Review the draft before starting it."
            }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            if binding == refreshed && identity == saved.identity { receipt(message) }
            return nil
        }
        if let command = request.ideaCommand {
            let latest: J
            do { latest = try await client.read("/api/state") }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            guard review.binding == binding, request.ideaOutcomeVisible(in: latest) else { throw DesktopError.uncertain }
            if command["kind"] == "convert_idea" {
                let original = state.row("ideas", command["idea_id"].text)
                let created = latest.row("tasks", result["entity_id"].text)
                guard created["id"].matchesIdentifier(result["entity_id"]), created["project_id"].text == saved.projectID,
                      created["version"] == result["version"], created["lifecycle"] == "backlog",
                      latest.confirmsStartingBranch(command, task: created),
                      latest.workspacePlan(for: created)["edits"].items.isEmpty,
                      latest.startRequest(for: created.id).isNull,
                      recovery != nil || state.row("tasks", created.id).isNull,
                      original.isNull ? recovery != nil : created.matchesConvertedIdea(original)
                else { throw DesktopError.uncertain }
            }
            try apply(latest, selectInitial: false)
            let refreshed = binding
            try await release(saved, resolution: .confirmed)
            guard refreshed == binding, identity == saved.identity, !Task.isCancelled else { return nil }
            switch command["kind"].text {
            case "delete_idea": receipt("Idea deleted.")
            case "convert_idea": receipt("Task saved in Drafts. Work hasn’t started.")
            default: receipt("Saved in Ideas. Nothing was queued or started.")
            }
            // Follow-on consent lives only in this uninterrupted interaction.
            guard recovery == nil, let success else { return nil }
            return { success(response) }
        }
        if let action = request.startAction {
            let latest: J
            do { latest = try await client.read("/api/state") }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            let owner = latest.row("tasks", saved.taskID)
            let active = latest.startRequest(for: saved.taskID)
            guard review.binding == binding, owner["id"].matchesIdentifier(result["entity_id"]),
                  owner["project_id"].text == saved.projectID,
                  let version = owner["version"].number, let confirmed = result["version"].number,
                  version >= confirmed else { throw DesktopError.uncertain }
            // The scheduler can consume the intent before this first read.
            if version == confirmed {
                if action == .withdraw {
                    guard owner["lifecycle"] == "backlog", owner["archived"] == false,
                          owner["workspace_mode"] == "isolated_worktree", owner.fields["active_attempt"] == J.null,
                          !latest.endBlocksWork(owner) else { throw DesktopError.uncertain }
                } else if owner["lifecycle"] != "ready" && !owner["active_attempt"]["id"].present {
                    throw DesktopError.uncertain
                }
                if action == .start && owner["active_attempt"].isNull {
                    guard active["start_id"].matchesIdentifier(result["detail"]["start_id"]) else { throw DesktopError.uncertain }
                }
            }
            if action == .withdraw && (active["start_id"] == result["detail"]["start_id"] ||
                (version == confirmed && !active.isNull)) { throw DesktopError.uncertain }
            try apply(latest, selectInitial: false)
        }
        let creation = try TicketCreation(saved: saved, request: request, result: result)
        if request.setsRepository, let command = request.body {
            let latest = try await client.read("/api/delivery/repositories", body: ["project_id": command["project_id"]])
            guard review.binding == binding, identity == saved.identity, latest["version"] == result["version"],
                  latest["selected"] == command["repository"] else { throw DesktopError.uncertain }
            try await release(saved, resolution: .confirmed)
            guard review.binding == binding, identity == saved.identity else { return nil }
            success?(response)
            receipt("Pull request repository saved. Existing pull requests keep their destination.")
            return nil
        }
        if request.setsStartingBranch, let command = request.body {
            let latest: J
            do { latest = try await client.read("/api/workspace/branches", body: ["project_id": command["project_id"]]) }
            catch DesktopError.changed { throw DesktopError.changed }
            catch { throw DesktopError.uncertain }
            guard review.binding == binding, identity == saved.identity, latest["version"] == result["version"],
                  latest["default_branch"].sameBranch(command["branch"]) else { throw DesktopError.uncertain }
            try await release(saved, resolution: .confirmed)
            guard review.binding == binding, identity == saved.identity else { return nil }
            success?(response)
            receipt(latest.offersBranch(command["branch"]) ? "Starting branch saved for future tasks. Existing tasks stay on their branches."
                : "Default saved, but the branch is unavailable. Check local branches before creating a task.")
            return nil
        }
        if let creation {
            let existing = state.row("tasks", creation.id)
            guard existing.isNull || (recovery == .resend && existing["project_id"].text == saved.projectID)
            else { throw DesktopError.uncertain }
            if let command = request.creationCommand, command.fields["starting_branch"] != nil {
                let latest: J
                do { latest = try await client.read("/api/state") }
                catch DesktopError.changed { throw DesktopError.changed }
                catch { throw DesktopError.uncertain }
                let created = latest.row("tasks", creation.id)
                guard review.binding == binding, identity == saved.identity,
                      created["id"].matchesIdentifier(result["entity_id"]), created["project_id"].matchesIdentifier(command["project_id"]),
                      let version = created["version"].number, let confirmed = result["version"].number, version >= confirmed,
                      version != confirmed || latest.workspacePlan(for: created)["edits"].items.isEmpty,
                      version != confirmed || created["workflow"]["allow_parallel"].flag == command["selection"]["allow_parallel"].flag,
                      latest.confirmsStartingBranch(command, task: created) else { throw DesktopError.uncertain }
            }
        }
        // A knowledge hold records the request without starting rework. Keep the feedback editable.
        let heldReview = result["state"] == "knowledge_hold" && saved.formID.flatMap { originals[$0] }?.scope.kind == .review
        try await release(saved, resolution: heldReview ? .refused : .confirmed, creation: creation) {
            if request.kind == "replace_reviewer" {
                receipt("Independent review reserved. The coordinator handles dispatch. Check review history for delivery.")
            } else if request.kind == "progression" && result["state"] == "queue_required_without_file_carryover" {
                receipt("Returned to Drafts without copying files. Review the task and choose Queue task separately.")
            } else if response["result"]["outcome"] == "closed_without_start" {
                receipt("The request was closed without starting any provider checks.")
            } else if result["state"].oneOf("workspace_recovery_stale", "workspace_recovery_required") {
                message = "The reservation changed or still needs recovery. Review the latest record in Diagnostics."
            } else if request.kind == "retry_graceful_stop" || request.kind == "force_stop_exact_process" {
                if result["state"] == "stop_recovery_required" {
                    message = "The process still needs recovery. Review its current status before trying again."
                } else {
                    receipt("Stop requested. Exit still needs verification. Check the current task status.")
                }
            } else if request.kind == "trip" && result["state"] == "aborted" {
                receipt("Preparation cancelled. Your project folder was kept.")
            } else if request.kind == "revoke_task_access" {
                if result["state"] == "local_acceptance_withdrawn" {
                    receipt("Local acceptance withdrawn. Review the result yourself.")
                } else {
                    receipt(task["lifecycle"] == "ready"
                        ? "Task permission revoked. This task is back in Drafts."
                        : "Task permission revoked. Check the task’s status before continuing.")
                }
            } else if request.savesTaskChoices && preparation == nil {
                receipt("Task permissions saved. Nothing was authorized or started.")
            } else if request.startAction == .start {
                receipt("Start requested for this task only. Check the task for its current status.")
            } else if request.startAction == .withdraw {
                receipt(task["lifecycle"] == "backlog" ? "Start withdrawn. The task is back in Drafts."
                        : "Start withdrawn. The project’s queue mode is unchanged.")
            }
            if review.binding == binding { success?(response) }
            if request.kind == "create_task" && result["state"] == "backlog" && preparingCreation == nil {
                receipt("Task saved in Drafts. It hasn’t been queued.")
            }
        }
        return nil
    }

    private func matchesSnapshot(_ request: DesktopRequest, result: J) -> Bool {
        guard let body = request.body else { return false }
        switch request.kind {
        case "retry_end_task":
            guard let end = state.taskEnd(for: state.row("tasks", body["task_id"].text)) else { return false }
            return end.phase == .held && end.row.matches(result["detail"], "end_id", "choice")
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
