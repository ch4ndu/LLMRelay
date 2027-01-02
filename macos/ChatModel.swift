import Combine
import Foundation

extension String {
    var validChatDraft: Bool {
        utf8.count <= 16_384 && unicodeScalars.allSatisfy {
            $0 == "\n" || $0 == "\t" || $0.properties.generalCategory != .control
        }
    }

    var validChatMessage: Bool {
        guard validChatDraft, let first = unicodeScalars.first(where: { !$0.properties.isWhitespace }) else { return false }
        return first != "/"
    }
}

struct ChatTarget: Hashable {
    let id: String
    let epoch: String

    init(_ row: J) {
        id = row.id
        epoch = row["epoch"].text
    }

    func row(in snapshot: J) -> J {
        let row = snapshot["chat"].row("rows", id)
        return row["epoch"].text == epoch ? row : .null
    }

    func request(_ kind: String) -> J {
        ["kind": .string(kind), "chat_id": .string(id), "epoch": .string(epoch)]
    }
}

extension J {
    static let chatMiB: Int64 = 1_048_576

    var chatIdentifier: Bool {
        present && text.utf8.count <= 128 &&
            text.rangeOfCharacter(from: CharacterSet.controlCharacters.union(.whitespacesAndNewlines)) == nil
    }

    var validChatTitle: Bool {
        text.utf8.count <= 512 && text.unicodeScalars.count <= 200 && present &&
            text.rangeOfCharacter(from: .controlCharacters) == nil
    }

    var chatBoolean: Bool { self == true || self == false }
    var chatCount: Bool { (number ?? -1) >= 0 }
    var chatPath: Bool {
        text.hasPrefix("/") && text.utf8.count <= 4096 && text.rangeOfCharacter(from: .controlCharacters) == nil
    }

    func chatProject(_ id: String) -> J? {
        let matches = self["projects"].items.filter { $0.id == id }
        guard matches.count == 1, let project = matches.first, project["id"].chatIdentifier,
              project.fields["archived"] == nil || project["archived"] == false,
              project["version"].chatCount, project["repository_path"].chatPath,
              project.has("repository_identity", "display_name") else { return nil }
        return project
    }

    var chatProjectReview: J {
        ["version": self["version"], "repository_path": self["repository_path"],
         "repository_identity": self["repository_identity"], "display_name": self["display_name"]]
    }

    private var validChatLocation: Bool {
        guard fields["project_id"] != nil, fields["path"] != nil, let review = fields["project_review"] else { return false }
        if self["project_id"].isNull {
            return review.isNull && (self["path"].isNull || self["path"].chatPath)
        }
        return self["project_id"].chatIdentifier && self["path"].isNull && review.fields.count == 4 &&
            review["version"].chatCount && review["repository_path"].chatPath && review.has("repository_identity", "display_name")
    }

    var chatLimitsValid: Bool {
        guard let count = self["open_limit"].number, (1...8).contains(count),
              let per = self["per_chat_bytes"].number, let total = self["total_bytes"].number else { return false }
        return (Self.chatMiB...1024 * Self.chatMiB).contains(per) && (per...8192 * Self.chatMiB).contains(total)
    }

    static let originalChatProfile: J = ["model": "claude-opus-5-6", "effort": "high"]

    var chatProfile: J { fields["profile"] ?? Self.originalChatProfile }
    var chatProfiles: [J] { fields["profiles"] == nil ? [Self.originalChatProfile] : self["profiles"].items }
    var chatModelLabel: String {
        let name = self["model"] == "claude-opus-5-6" ? "Opus 5.6" : "Opus 5.5"
        return name + " · " + self["effort"].text.capitalized
    }
    private var validChatProfile: Bool {
        fields.count == 2 && ((self["model"] == "claude-opus-5-6" && self["effort"].oneOf("medium", "high")) ||
            (self["model"] == "claude-opus-5-5" && self["effort"] == "high"))
    }

    var validChatProjection: Bool {
        let selectable = fields["profiles"] != nil
        let choices = chatProfiles
        guard fields.count == (selectable ? 13 : 12), choices.contains(Self.originalChatProfile),
              choices.allSatisfy(\.validChatProfile), Set(choices.map(\.chatModelLabel)).count == choices.count,
              self["available"].chatBoolean, self["reason"].isString, self["full"].chatBoolean,
              self["provider"] == "claude", self["model"] == "claude-opus-5-6", self["effort"] == "high",
              chatLimitsValid, self["version"].chatCount, self["used_bytes"].chatCount,
              case .array(let rows) = self["rows"] else { return false }
        var seen = Set<String>()
        return rows.allSatisfy { row in
            let checked = row.fields["folder_unverified"] != nil, native = row.nativeChat != nil
            guard native ? selectable && row.validNativeRow : row.chatProfile.validChatProfile else { return false }
            return row.fields.count == (selectable ? 17 : 16) + (checked ? 1 : 0) + (native ? 1 : 0) &&
                (!checked || row["folder_unverified"].chatBoolean) &&
                (!row["folder_unverified"].flag || row["state"] != "closed") &&
                (row.fields["profile"] != nil) == selectable &&
                row["id"].chatIdentifier && seen.insert(row.id).inserted && row["epoch"].chatIdentifier &&
                row["title"].present && row["folder"].chatPath && row.fields["project_id"] != nil &&
                (row["project_id"].isNull || row["project_id"].chatIdentifier) &&
                (row["version"].number ?? 0) > 0 && row["reason"].isString &&
                row["state"].oneOf("opening", "open", "closing", "closed", "held") &&
                row["keyboard_available"].chatBoolean && row["keyboard_reason"].isString &&
                (!row["keyboard_available"].flag || row["state"] == "open") &&
                row["paused"].chatBoolean && row["limited"].chatBoolean &&
                ["used_bytes", "dropped_bytes", "gaps", "attachment_revision"].allSatisfy { row[$0].chatCount }
        }
    }

    var showsChat: Bool { validChatProjection }
    var chatUnavailableReason: String { self["reason"].present ? self["reason"].text : "New chats are unavailable." }
    var chatActiveCount: Int { self["rows"].items.filter { $0["state"] != "closed" }.count }

    var chatLimitRequest: J {
        ["expected_version": self["version"], "open_limit": self["open_limit"],
         "per_chat_bytes": self["per_chat_bytes"], "total_bytes": self["total_bytes"]]
    }

    var validChatCommand: Bool {
        guard UUID(uuidString: self["operation_id"].text) != nil, self["expected_version"].chatCount,
              self["expected_version"].number != Int64.max else { return false }
        switch self["kind"].text {
        case "open":
            return fields.count == (fields["profile"] == nil ? 9 : 10) && chatProfile.validChatProfile &&
                validChatLocation && self["text_only"] == true &&
                self["title"].validChatTitle && self["allow_limited"] == true
        case "close", "pause", "resume", "delete_recording":
            return fields.count == 5 && self["chat_id"].chatIdentifier && self["epoch"].chatIdentifier
        case "limits":
            return fields.count == 7 && chatLimitsValid && fields["trim_key"] != nil &&
                (self["trim_key"].isNull || self["trim_key"].present)
        case "open_native_claude", "open_native_shell", "continue_native_claude": return validNativeCommand
        default: return false
        }
    }

    var validChatPreview: Bool {
        guard fields.count == 3, fields["trim_key"] != nil, let removed = self["removed_bytes"].number,
              removed >= 0, case .array(let loss) = self["loss"], loss.isEmpty == (removed == 0),
              removed == 0 ? self["trim_key"].isNull : self["trim_key"].present else { return false }
        var remaining = removed
        var seen = Set<String>()
        for item in loss {
            guard item.fields.count == 2, item["chat_id"].chatIdentifier, seen.insert(item["chat_id"].text).inserted,
                  let bytes = item["bytes"].number, bytes > 0, bytes <= remaining else { return false }
            remaining -= bytes
        }
        return remaining == 0
    }

    func chatPreviewMatches(_ chat: J, limits: J) -> Bool {
        guard validChatPreview, limits.chatLimitsValid, limits["expected_version"] == chat["version"],
              let per = limits["per_chat_bytes"].number, let total = limits["total_bytes"].number,
              let used = chat["used_bytes"].number, let removed = self["removed_bytes"].number,
              removed <= used, used - removed <= total else { return false }
        var losses: [String: Int64] = [:]
        for item in self["loss"].items { losses[item["chat_id"].text] = item["bytes"].number }
        // The service may also have to trim older frames to meet the framing limit.
        for row in chat["rows"].items {
            let loss = losses.removeValue(forKey: row.id) ?? 0
            guard let size = row["used_bytes"].number, loss == 0 || loss < size, size - loss <= per else { return false }
        }
        return losses.isEmpty
    }

    var validChatRead: Bool {
        fields.count == 4 && self["chat_id"].chatIdentifier && self["epoch"].chatIdentifier &&
            self["cursor"].chatCount && self["mode"].oneOf("live", "recording")
    }

    func chatChunk(for request: J) -> Data? {
        let live = request["mode"] == "live", native = live && fields["job"] != nil
        let status = native ? self["job"].chatCount && self["input_ready"].chatBoolean : self["turn_pending"].chatBoolean
        guard request.validChatRead, fields.count == (native ? 9 : live ? 8 : 7), !live || status,
              matches(request, "chat_id", "epoch", "cursor"),
              let cursor = self["cursor"].number, let next = self["next"].number, next >= cursor,
              self["more"].chatBoolean, self["gap"].chatBoolean, case .string(let encoded) = self["data"],
              encoded.utf8.count <= 87_384, let bytes = Data(base64Encoded: encoded), bytes.count <= 65_536,
              bytes.base64EncodedString() == encoded,
              next > cursor || (!self["more"].flag && bytes.isEmpty),
              next == cursor || !bytes.isEmpty || self["gap"].flag else { return nil }
        return bytes
    }

    var validChatTerminal: Bool {
        guard self["chat_id"].chatIdentifier, self["epoch"].chatIdentifier,
              let binding = UUID(uuidString: self["binding"].text), binding.uuidString.lowercased() == self["binding"].text,
              let sequence = self["sequence"].number, sequence >= 0 else { return false }
        if self["kind"] == "attach" {
            let native = fields["expected_job"] != nil
            guard native ? self["expected_job"].chatCount && self["expected_output"].chatCount :
                (self["expected_output"].number ?? 0) > 0 else { return false }
            return sequence == 0 && fields.count == (native ? 8 : 7) &&
                self["expected_attachment_revision"].chatCount &&
                self["expected_attachment_revision"].number != Int64.max
        }
        guard sequence > 0 else { return false }
        switch self["kind"].text {
        case "input":
            guard fields.count == 6, self["data"].text.utf8.count <= 21_848,
                  let bytes = Data(base64Encoded: self["data"].text), (1...16_384).contains(bytes.count) else { return false }
            return bytes.base64EncodedString() == self["data"].text
        case "message":
            guard fields.count == 7, (self["expected_output"].number ?? 0) > 0, self["data"].text.utf8.count <= 21_848,
                  let bytes = Data(base64Encoded: self["data"].text), (1...16_384).contains(bytes.count),
                  bytes.base64EncodedString() == self["data"].text,
                  let text = String(data: bytes, encoding: .utf8) else { return false }
            return text.validChatMessage
        case "resize":
            return fields.count == 7 && (20...360).contains(self["columns"].number ?? 0) &&
                (10...120).contains(self["rows"].number ?? 0)
        case "detach": return fields.count == 5
        default: return false
        }
    }
}

extension DesktopRequest {
    static let chatCloseReceiptPath = "/api/chat/close-receipt"
    var chatCommand: Bool { path == "/api/chat/command" }
    var closesChat: Bool { chatCommand && kind == "close" }

    func matchesChatCloseLookup(_ response: J) -> Bool {
        guard response.fields.count == 1, let result = response.fields["result"] else { return false }
        return result.isNull || (result.fields.count == 6 && result["detail"] == .object([:]) && matchesChatReceipt(result))
    }

    func chatReview(in snapshot: J) -> [J]? {
        let chat = snapshot["chat"]
        guard chatCommand, let body, body.validChatCommand, chat.validChatProjection else { return nil }
        var pins = [body, snapshot["incarnation"]]
        let version = body["expected_version"]
        switch kind {
        case "open":
            guard chat["version"] == version, chat["available"].flag,
                  Int64(chat.chatActiveCount) < (chat["open_limit"].number ?? 0) else { return nil }
            if body["project_id"].present {
                let review = body["project_review"]
                guard let project = snapshot.chatProject(body["project_id"].text), project["version"] == review["version"],
                      ["repository_path", "repository_identity", "display_name"].allSatisfy({
                          project[$0].text.utf8.elementsEqual(review[$0].text.utf8)
                      }) else { return nil }
            }
            guard chat.chatProfiles.contains(body.chatProfile) else { return nil }
            pins += [chat.chatLimitRequest, chat["full"], chat["provider"], body.chatProfile]
        case "limits":
            guard chat["version"] == version else { return nil }
            pins.append(chat.chatLimitRequest)
        case _ where opensNativeChat:
            guard let native = nativeReviewPins(in: snapshot) else { return nil }
            pins += native
        default:
            let row = chat.row("rows", body["chat_id"].text)
            guard row.matches(body, "epoch"), row["version"] == version,
                  row.nativeChat == nil || kind == "close" || kind == "delete_recording" else { return nil }
            switch kind {
            case "close": guard row["state"].oneOf("open", "opening", "held") else { return nil }
            case "pause", "resume":
                guard row["state"] == "open", row["paused"].flag == (kind == "resume"),
                      kind == "pause" || !chat["full"].flag else { return nil }
            case "delete_recording": guard row["state"] == "closed" else { return nil }
            default: return nil
            }
            pins += [row["title"], row["project_id"], row["folder"], row["state"], row["paused"], row["limited"], row.chatProfile]
            if kind == "delete_recording" { pins += [row["used_bytes"], row["dropped_bytes"], row["gaps"]] }
            if let native = row.nativeChat { pins.append(native) }
        }
        return pins
    }

    func matchesChatReceipt(_ result: J) -> Bool {
        guard let body, body.validChatCommand, result.matches(body, "operation_id") else { return false }
        if opensNativeChat { return matchesNativeReceipt(result) }
        if kind == "open" {
            return result["entity_kind"] == "chat" && result["entity_id"].chatIdentifier &&
                result["version"] == 1 && result["state"] == "opening" &&
                (body.fields["profile"] == nil || result["detail"]["profile"] == body.chatProfile)
        }
        guard result["version"].follows(body["expected_version"]) else { return false }
        if kind == "limits" {
            return result["entity_kind"] == "chat_settings" && result["entity_id"] == "chat" && result["state"] == "saved"
        }
        let states = ["close": "closing", "pause": "paused", "resume": "recording", "delete_recording": "deleted"]
        return result["entity_kind"] == "chat" && result["entity_id"] == body["chat_id"] &&
            states[kind] == result["state"].text
    }

    func chatOutcome(_ result: J, before: J, after: J) -> String? {
        let chat = after["chat"]
        guard let body, matchesChatReceipt(result), chat.validChatProjection, before.matches(after, "incarnation"),
              let version = result["version"].number else { return nil }
        if kind == "limits" {
            guard chat.matches(body, "open_limit", "per_chat_bytes", "total_bytes"),
                  (chat["version"].number ?? -1) >= version else { return nil }
            for old in before["chat"]["rows"].items where old["used_bytes"] != 0 {
                guard (ChatTarget(old).row(in: after)["used_bytes"].number ?? 0) > 0 else { return nil }
            }
            return "Chat limits saved."
        }
        let row = chat.row("rows", result["entity_id"].text)
        if opensNativeChat { return nativeOutcome(result, row: row, before: before) }
        let native = before["chat"].row("rows", result["entity_id"].text).nativeChat != nil || row.nativeChat != nil
        if kind == "delete_recording" && row.isNull { return native ? "Terminal removed from Chat." : "Recording deleted." }
        if closesChat && row.isNull {
            // The receipt alone proves the request was recorded. The missing row proves nothing about exit.
            guard matchesChatCloseLookup(["result": result]), result["entity_id"].sameChatBytes(body["chat_id"]),
                  after["incarnation"].present, before["chat"].validChatProjection else { return nil }
            let prior = before["chat"].row("rows", result["entity_id"].text)
            if !prior.isNull {
                guard prior["epoch"].sameChatBytes(body["epoch"]), let seen = prior["version"].number,
                      seen >= version - 1,
                      seen < version || prior["state"].oneOf("closing", "held", "closed") else { return nil }
            }
            return native ? "Close request recorded. This terminal is no longer listed. Its exit is unconfirmed." :
                "Close request recorded. This chat is no longer listed. Claude’s process exit is unconfirmed."
        }
        guard (row["version"].number ?? -1) >= version else { return nil }
        if kind == "open" {
            guard chatReview(in: before) != nil, before["chat"].row("rows", row.id).isNull, row.matches(body, "project_id", "title"),
                  row.chatProfile == body.chatProfile,
                  !row["keyboard_available"].flag || body["text_only"].flag,
                  !row["limited"].flag || body["allow_limited"].flag else { return nil }
            let location = body["path"].isNull ? body["project_review"]["repository_path"] : body["path"]
            if location.present && !row["folder"].text.utf8.elementsEqual(location.text.utf8) { return nil }
        } else if !row.matches(body, "epoch") { return nil }
        switch kind {
        case "open": return "Chat · " + row.chatStatus
        case "close":
            guard row["state"].oneOf("closing", "held", "closed") else { return nil }
            return "Close request recorded. Current status · " + row.chatStatus + "."
        case "pause": return row["state"] == "open" && row["paused"].flag ? "Recording paused. Output during the pause will be missing." : nil
        case "resume": return row["state"] == "open" && row["paused"] == false && !chat["full"].flag ? "Recording resumed." : nil
        case "delete_recording":
            return !native && row["state"] == "closed" && row["used_bytes"] == 0 ? "Recording deleted." : nil
        default: return nil
        }
    }
}

extension NativeClient {
    func chatCloseReceipt(for saved: SavedMutation) async throws -> J? {
        guard saved.identity == identity, let request = saved.request, request.closesChat,
              request.operationID == saved.operationID, saved.recovery == .inspect else { return nil }
        do {
            let response = try await read(DesktopRequest.chatCloseReceiptPath, body: request.body)
            return response["result"]
        } catch DesktopError.changed { throw DesktopError.changed }
        catch {
            // A failed lookup leaves the original write uncertain. Still refresh the workspace.
            try Task.checkCancellation()
            return nil
        }
    }
}

extension DesktopRequest {
    static let chatReviewPath = "/api/workspace/chat-review"
}

extension J {
    private static let chatReviewKeys: Set = [
        "version", "project_id", "project_version", "checkout_id", "checkouts", "branches", "default_branch",
        "checkout_issue", "branch_issue", "chat_hold", "task_hold",
    ]

    static func chatReviewQuery(project: J, checkout: J) -> J {
        ["version": 1, "project_id": project["id"], "project_version": project["version"], "checkout_id": checkout["id"]]
    }

    var validChatReviewQuery: Bool {
        fields.count == 4 && self["version"] == 1 && self["project_id"].chatReviewText(limit: 256) &&
            self["project_version"].chatCount && fields["checkout_id"] != nil &&
            (self["checkout_id"].isNull || self["checkout_id"].validWorkspaceKey)
    }

    func matchesChatReview(_ query: J) -> Bool {
        guard query.validChatReviewQuery, Set(fields.keys) == Self.chatReviewKeys,
              matches(query, "version", "project_version", "checkout_id"),
              self["project_id"].sameChatBytes(query["project_id"]),
              case .array(let checkouts) = self["checkouts"], checkouts.count <= 32,
              case .array(let branches) = self["branches"], branches.count <= 256,
              checkouts.allSatisfy(\.validChatCheckout), branches.allSatisfy(\.validChatBranch),
              checkouts.uniqueChatBytes("id"), checkouts.uniqueChatBytes("path"), branches.uniqueChatBytes("name"),
              checkouts.filter({ $0["current"].flag }).count <= 1,
              ["checkout_issue", "branch_issue"].allSatisfy({
                  self[$0].isNull || self[$0].oneOf("unavailable", "changed", "limited")
              }),
              ["chat_hold", "task_hold"].allSatisfy({ self[$0].isNull || self[$0].chatBoolean }) else { return false }
        let base = self["default_branch"], selected = self["checkout_id"]
        return (base.isNull || branches.contains { $0["name"].sameChatBytes(base) }) &&
            (selected.isNull || !self["checkout_issue"].isNull || checkouts.contains { $0["id"] == selected })
    }

    // Swift String equality normalizes Unicode. Git and the file system compare bytes.
    func sameChatBytes(_ other: J) -> Bool {
        isString && other.isString && text.utf8.elementsEqual(other.text.utf8)
    }

    func sameChatRow(_ other: J) -> Bool {
        Set(fields.keys) == Set(other.fields.keys) && fields.allSatisfy { key, value in
            value.isString ? value.sameChatBytes(other[key]) : value == other[key]
        }
    }

    private func chatReviewText(limit: Int) -> Bool {
        !text.isEmpty && text.utf8.count <= limit &&
            text.unicodeScalars.allSatisfy { $0.properties.generalCategory != .control }
    }

    private var validChatCheckout: Bool {
        fields.count == 6 && self["id"].validWorkspaceKey && self["path"].chatReviewText(limit: 4096) &&
            self["path"].text.utf8.first == UInt8(ascii: "/") && self["current"].chatBoolean &&
            fields["branch"] != nil && (self["branch"].isNull || self["branch"].chatReviewText(limit: 255)) &&
            self["head"].validWorkspaceCommit &&
            fields["managed"] != nil && (self["managed"].isNull || self["managed"].chatBoolean)
    }

    private var validChatBranch: Bool {
        fields.count == 2 && self["name"].chatReviewText(limit: 255) && self["head"].validWorkspaceCommit
    }
}

private extension Array where Element == J {
    func uniqueChatBytes(_ key: String) -> Bool { Set(map { Data($0[key].text.utf8) }).count == count }
}

@MainActor
final class ChatWorkspaceReview: ObservableObject {
    struct Scope: Hashable {
        let instance: String
        let project: String
    }

    struct Selection: Equatable {
        var checkout = J.null
        var branch = J.null
        var project = J.null

        var isEmpty: Bool { checkout.isNull && branch.isNull }

        static func == (left: Selection, right: Selection) -> Bool {
            left.checkout.sameChatRow(right.checkout) && left.branch.sameChatRow(right.branch) &&
                left.project.sameChatRow(right.project)
        }
    }

    // Only these changes may start a read. Each read makes the service inspect Git.
    struct Origin: Equatable {
        let generation, freshness: UUID
        let scope: Scope?
        let selection: Selection
    }

    // Changed evidence hides a reply until the user checks again.
    struct Context: Equatable {
        let origin: Origin
        let project: J
        let evidence: [J]
        let query: J
    }

    private struct Checked {
        let context: Context
        let reply: J
        let date: Date
    }

    @Published private var checked: Checked?
    @Published private var notes: [Scope: String] = [:]
    @Published private var selections: [Scope: Selection] = [:]
    @Published private var clearedReasons: [Scope: String] = [:]
    @Published private(set) var checking = false
    @Published private(set) var failure: String?
    private var attempt = UUID()

    func scope(in model: DesktopModel) -> Scope? {
        model.identity.map { Scope(instance: $0.instanceKey, project: model.projectID) }
    }

    func origin(in model: DesktopModel) -> Origin {
        let route = model.preparationRoute, scope = self.scope(in: model)
        return Origin(generation: route.generation, freshness: route.freshness, scope: scope,
                      selection: scope.map { selection(for: $0) } ?? Selection())
    }

    func context(in model: DesktopModel) -> Context? {
        let origin = self.origin(in: model)
        guard model.page == .chat, model.chatClient != nil, let scope = origin.scope,
              let project = model.state.chatProject(scope.project) else { return nil }
        let sharing = Set(model.state["projects"].items.filter {
            $0["repository_identity"].sameChatBytes(project["repository_identity"])
        }.map(\.id))
        let chats = model.state["chat"]["rows"].items.map { row -> J in
            ["id": row["id"], "epoch": row["epoch"], "state": row["state"], "folder": row["folder"]]
        }
        let tasks = model.state["tasks"].items.filter { sharing.contains($0["project_id"].text) }.map { task -> J in
            ["id": task["id"], "version": task["version"]]
        }
        return Context(origin: origin, project: project.chatProjectReview, evidence: [.array(chats), .array(tasks)],
                       query: J.chatReviewQuery(project: project, checkout: origin.selection.checkout))
    }

    func reply(for context: Context?) -> (value: J, date: Date)? {
        guard let checked, checked.context == context else { return nil }
        return (checked.reply, checked.date)
    }

    func note(for scope: Scope) -> String { notes[scope] ?? "" }
    func setNote(_ text: String, for scope: Scope) { notes[scope] = text.isEmpty ? nil : text }

    func selection(for scope: Scope) -> Selection { selections[scope] ?? Selection() }
    func clearedReason(for scope: Scope) -> String? { clearedReasons[scope] }

    func select(checkout: J, for context: Context) {
        var selection = context.origin.selection
        selection.checkout = checkout
        choose(selection, for: context)
    }

    func select(branch: J, for context: Context) {
        var selection = context.origin.selection
        selection.branch = branch
        choose(selection, for: context)
    }

    func clearSelections(for context: Context) { choose(Selection(), for: context) }

    private func choose(_ selection: Selection, for context: Context, cleared reason: String? = nil) {
        guard let scope = context.origin.scope else { return }
        var selection = selection
        selection.project = selection.isEmpty ? .null : context.project
        selections[scope] = selection
        clearedReasons[scope] = reason
    }

    func clearStatus() {
        attempt = UUID()
        checked = nil
        failure = nil
        checking = false
    }

    func check(_ model: DesktopModel) async {
        clearStatus()
        guard let context = self.context(in: model) else { return }
        let selection = context.origin.selection
        if !selection.isEmpty, !selection.project.sameChatRow(context.project) {
            choose(Selection(), for: context, cleared: "The project changed, so the earlier selection was cleared. Choose again.")
            return
        }
        let token = attempt
        checking = true
        do {
            let reply = try await model.read(DesktopRequest.chatReviewPath, body: context.query)
            guard token == attempt else { return }
            guard context == self.context(in: model) else { throw CancellationError() }
            var kept = selection
            if Self.outdated(selection.checkout, key: "path", in: reply["checkouts"].items, issue: reply["checkout_issue"]) {
                kept.checkout = .null
            }
            if Self.outdated(selection.branch, key: "name", in: reply["branches"].items, issue: reply["branch_issue"]) {
                kept.branch = .null
            }
            if kept == selection {
                checked = Checked(context: context, reply: reply, date: Date())
            } else {
                // The changed selection starts another check, so this reply is no longer shown.
                choose(kept, for: context, cleared: "A selected checkout or branch changed, so that selection was cleared. Choose again.")
            }
        } catch {
            guard token == attempt else { return }
            failure = error is CancellationError ? "The workspace changed during this check. Choose Check again." :
                (error as? DesktopError ?? .unavailable).localizedDescription
        }
        checking = false
    }

    // A row missing from a limited or unreadable list may still exist, so that choice stays unverified.
    nonisolated private static func outdated(_ selected: J, key: String, in rows: [J], issue: J) -> Bool {
        guard !selected.isNull else { return false }
        if let row = rows.first(where: { $0[key].sameChatBytes(selected[key]) }) { return !row.sameChatRow(selected) }
        return issue.isNull || issue == "changed"
    }

    nonisolated static func hold(_ selected: J, key: String, in rows: [J], issue: J) -> String? {
        guard !selected.isNull else { return nil }
        guard let row = rows.first(where: { $0[key].sameChatBytes(selected[key]) }) else {
            return "This selection isn’t in the partial list, so its current state is unknown. Check again or choose another."
        }
        if !row.sameChatRow(selected) { return "This selection changed. Review the current entry and choose it again." }
        return issue.oneOf("changed", "unavailable") ? "This selection couldn’t be fully checked. Check again." : nil
    }
}

extension J {
    var chatStatus: String {
        switch self["state"].text {
        case "opening": return "Opening"
        case "open": return "Open"
        case "closing": return "Closing"
        case "closed": return "Closed"
        case "held": return "Closure unverified"
        default: return "Check status"
        }
    }
}
