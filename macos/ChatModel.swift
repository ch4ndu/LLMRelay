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

    private var chatBoolean: Bool { self == true || self == false }
    private var chatCount: Bool { (number ?? -1) >= 0 }
    private var chatPath: Bool {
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
            let checked = row.fields["folder_unverified"] != nil
            return row.fields.count == (selectable ? 17 : 16) + (checked ? 1 : 0) &&
                (!checked || row["folder_unverified"].chatBoolean) &&
                (!row["folder_unverified"].flag || row["state"] != "closed") &&
                (row.fields["profile"] != nil) == selectable &&
                row.chatProfile.validChatProfile && row["id"].chatIdentifier && seen.insert(row.id).inserted && row["epoch"].chatIdentifier &&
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

    var showsChat: Bool { self["available"].flag || !self["rows"].items.isEmpty }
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
        let live = request["mode"] == "live"
        guard request.validChatRead, fields.count == (live ? 8 : 7),
              !live || self["turn_pending"].chatBoolean, matches(request, "chat_id", "epoch", "cursor"),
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
            return sequence == 0 && fields.count == 7 && (self["expected_output"].number ?? 0) > 0 &&
                self["expected_attachment_revision"].chatCount &&
                self["expected_attachment_revision"].number != Int64.max
        }
        guard sequence > 0 else { return false }
        switch self["kind"].text {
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
        default:
            let row = chat.row("rows", body["chat_id"].text)
            guard row.matches(body, "epoch"), row["version"] == version else { return nil }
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
        }
        return pins
    }

    func matchesChatReceipt(_ result: J) -> Bool {
        guard let body, body.validChatCommand, result.matches(body, "operation_id") else { return false }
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
        if kind == "delete_recording" && row.isNull { return "Recording deleted." }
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
            return row["state"] == "closed" && row["used_bytes"] == 0 ? "Recording deleted." : nil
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
