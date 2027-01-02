import Combine
import SwiftUI

extension DesktopRequest {
    static let nativeReviewPath = "/api/chat/native-review"

    var opensNativeChat: Bool {
        chatCommand && ["open_native_claude", "open_native_shell", "continue_native_claude"].contains(kind)
    }
    var opensChat: Bool { opensNativeChat || (chatCommand && kind == "open") }

    // Nil means that this path is not a Chat query.
    var validChatQuery: Bool? {
        guard let body else { return nil }
        switch path {
        case "/api/chat/read": return body.validChatRead
        case Self.nativeReviewPath: return body == J.nativeReviewQuery
        default: return nil
        }
    }

    func matchesChatQuery(_ value: J) -> Bool? {
        guard let body else { return nil }
        switch path {
        case "/api/chat/read": return value.chatChunk(for: body) != nil
        case Self.nativeReviewPath: return isRead && value.validNativeReview
        default: return nil
        }
    }

    func nativeReviewPins(in snapshot: J) -> [J]? {
        let chat = snapshot["chat"]
        guard opensNativeChat, let body, chat["version"] == body["expected_version"],
              Int64(chat.chatActiveCount) < (chat["open_limit"].number ?? 0) else { return nil }
        if kind == "continue_native_claude" {
            let prior = body["prior"], row = chat.row("rows", prior["chat_id"].text)
            guard row.matches(prior, "epoch", "version"), row["state"] == "closed",
                  let native = row.nativeChat, native["can_continue"].flag, row["profile"] == body["profile"]
            else { return nil }
            return [chat.chatLimitRequest, row["title"], row["folder"], row["project_id"], native]
        }
        let location = body["location"]
        guard location["kind"] == "checkout" else { return [chat.chatLimitRequest] }
        guard let project = snapshot.chatProject(location["project_id"].text),
              project["version"] == location["project_version"] else { return nil }
        return [chat.chatLimitRequest, project.chatProjectReview]
    }

    func matchesNativeReceipt(_ result: J) -> Bool {
        guard opensNativeChat, let body, body.validNativeCommand, result.fields.count == 6,
              result.matches(body, "operation_id"), result["entity_kind"] == "chat", result["entity_id"].chatIdentifier,
              result["version"] == 1, result["state"] == "opening", result["detail"].fields.count == 1
        else { return false }
        return result["detail"]["native"].matchesNativeOpening(body)
    }

    func nativeOutcome(_ result: J, row: J, before: J) -> String? {
        let opening = result["detail"]["native"], place = opening["location"]
        guard let body, matchesNativeReceipt(result), chatReview(in: before) != nil,
              before["chat"].row("rows", row.id).isNull, let native = row.nativeChat, native["verified"].flag,
              row["title"].sameChatBytes(body["title"]), row["folder"].sameChatBytes(place["path"]),
              row["project_id"] == place["project"]["id"], row["profile"] == opening["profile"],
              native["mode"] == opening["mode"], native["location"]["kind"] == place["kind"],
              native["continued_from"] == opening["predecessor"] else { return nil }
        return row.chatModeLabel + " · " + row.chatStatus
    }
}

extension J {
    static let nativeReviewQuery: J = ["version": 1]
    static let nativeChatProfile: J = ["model": "claude-opus-5-6", "effort": "medium"]

    var nativeChat: J? { fields["native"] }

    var chatModeLabel: String {
        guard let native = nativeChat else { return chatProfile.chatModelLabel }
        switch native["mode"].text {
        case "claude": return "Claude session · " + self["profile"].chatModelLabel
        case "shell": return "Workspace terminal"
        default: return "Terminal · Unverified"
        }
    }

    var validNativeReview: Bool {
        guard fields.count == 6, self["version"] == 1,
              self["claude"].validNativeCapability(profiles: true), self["shell"].validNativeCapability(profiles: false),
              self["environment_note"].present,
              case .array(let disclosures) = self["disclosures"], (1...16).contains(disclosures.count),
              disclosures.allSatisfy(\.present),
              case .array(let environment) = self["environment"], (1...16).contains(environment.count) else { return false }
        return Set(environment.map { $0["name"].text }).count == environment.count && environment.allSatisfy {
            $0.fields.count == 3 && $0.has("name", "origin") && $0["value"].isString
        }
    }

    private func validNativeCapability(profiles: Bool) -> Bool {
        guard fields.count == (profiles ? 5 : 4), self["available"].chatBoolean, self["reason"].isString,
              fields["review_key"] != nil, fields["executable"] != nil,
              !profiles || self["profiles"] == .array([Self.nativeChatProfile]) else { return false }
        if self["available"].flag {
            return self["reason"].text.isEmpty && self["review_key"].validWorkspaceKey && self["executable"].chatPath
        }
        return self["reason"].present && self["review_key"].isNull && self["executable"].isNull
    }

    var validNativeRow: Bool {
        let native = self["native"], place = native["location"], prior = native["continued_from"]
        guard Set(native.fields.keys) == ["verified", "mode", "location", "continued_from", "can_continue", "continue_reason"],
              native["verified"].chatBoolean, native["can_continue"].chatBoolean, native["continue_reason"].isString,
              native["can_continue"].flag != native["continue_reason"].present,
              !native["can_continue"].flag || self["state"] == "closed",
              self["limited"] == false, self["paused"] == true, self["used_bytes"] == 0, self["dropped_bytes"] == 0
        else { return false }
        guard native["verified"].flag else {
            return native["mode"].isNull && place.isNull && prior.isNull && self["profile"].isNull &&
                !native["can_continue"].flag && !self["keyboard_available"].flag
        }
        guard place.fields.count == 2, place["kind"].oneOf("checkout", "folder", "scratch"), place["linked"].chatBoolean,
              (place["kind"] == "checkout") != self["project_id"].isNull else { return false }
        if native["mode"] == "shell" {
            return self["profile"].isNull && prior.isNull && !native["can_continue"].flag
        }
        return native["mode"] == "claude" && self["profile"] == Self.nativeChatProfile &&
            (prior.isNull || prior.chatIdentifier)
    }

    var validNativeCommand: Bool {
        let consent = self["consent"], shell = self["kind"] == "open_native_shell"
        guard self["title"].validChatTitle, consent.fields.count == 2, consent["review_key"].validWorkspaceKey,
              consent["allow_account_access"] == true, shell || self["profile"] == Self.nativeChatProfile else { return false }
        if self["kind"] == "continue_native_claude" {
            let prior = self["prior"]
            return fields.count == 7 && prior.fields.count == 3 && prior["chat_id"].chatIdentifier &&
                prior["epoch"].chatIdentifier && (prior["version"].number ?? 0) > 0
        }
        return fields.count == (shell ? 6 : 7) && self["location"].validNativeLocation
    }

    private var validNativeLocation: Bool {
        switch self["kind"].text {
        case "checkout":
            return fields.count == 4 && self["project_id"].chatIdentifier && (self["project_version"].number ?? 0) > 0 &&
                self["checkout_id"].validWorkspaceKey
        case "folder": return fields.count == 2 && self["path"].chatPath
        case "scratch": return fields.count == 1
        default: return false
        }
    }

    fileprivate func matchesNativeOpening(_ command: J) -> Bool {
        let shell = command["kind"] == "open_native_shell", place = self["location"]
        guard Set(fields.keys) == ["version", "mode", "profile", "session_id", "executable", "executable_sha256",
                                   "location", "predecessor"],
              self["version"] == 1, self["mode"] == (shell ? "shell" : "claude"), self["executable"].chatPath,
              self["executable_sha256"].validWorkspaceKey, place.validOpenedLocation else { return false }
        if shell {
            guard self["profile"].isNull, self["session_id"].isNull else { return false }
        } else {
            guard self["profile"] == command["profile"], UUID(uuidString: self["session_id"].text) != nil else { return false }
        }
        if command["kind"] == "continue_native_claude" { return self["predecessor"] == command["prior"]["chat_id"] }
        let wanted = command["location"]
        guard self["predecessor"].isNull, place["kind"] == wanted["kind"] else { return false }
        switch wanted["kind"].text {
        case "checkout":
            return place["project"]["id"].sameChatBytes(wanted["project_id"]) &&
                place["project"]["version"] == wanted["project_version"]
        case "folder": return place["path"].sameChatBytes(wanted["path"])
        default: return true
        }
    }

    private var validOpenedLocation: Bool {
        let project = self["project"], repository = self["repository"]
        guard Set(fields.keys) == ["kind", "path", "folder_key", "project", "repository"],
              self["path"].chatPath, self["folder_key"].present,
              repository.isNull || (repository.fields.count == 4 && repository.has("identity", "evidence") &&
                repository["root"].chatPath && repository["common_directory"].chatPath) else { return false }
        if self["kind"] == "checkout" {
            return project.fields.count == 2 && project["id"].chatIdentifier && (project["version"].number ?? 0) > 0 &&
                repository["root"].sameChatBytes(self["path"])
        }
        return self["kind"].oneOf("folder", "scratch") && project.isNull
    }

    fileprivate func nativeCheckoutIssue(_ selected: J) -> String? {
        if let reason = ChatWorkspaceReview.hold(selected, key: "id", in: self["checkouts"].items, issue: self["checkout_issue"]) {
            return reason
        }
        switch selected["managed"] {
        case .bool(false): return nil
        case .bool(true): return "This checkout belongs to an Argus Prime workspace. Choose another checkout."
        default: return "This checkout’s origin is unknown. Check it again or choose another."
        }
    }
}

extension String {
    var chatTitleIssue: String? {
        if trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "Give this chat a title." }
        return J.string(self).validChatTitle ? nil :
            "Use one line without control characters, up to 200 Unicode scalars and 512 UTF-8 bytes."
    }
}

extension NativeClient {
    // Reads the terms and checkout again before the one opening request is sent.
    func recheckNativeChat(_ request: DesktopRequest, reviewed: J?) async throws {
        guard let reviewed, let command = request.body else { throw DesktopError.stale }
        let shell = command["kind"] == "open_native_shell", location = command["location"]
        let latest = try await read(DesktopRequest.nativeReviewPath, body: J.nativeReviewQuery)
        guard latest == reviewed["review"],
              latest[shell ? "shell" : "claude"].matches(command["consent"], "review_key") else { throw DesktopError.stale }
        guard location["kind"] == "checkout" else { return }
        let checkout = reviewed["checkout"], query = reviewed["query"]
        guard checkout["id"] == location["checkout_id"], query.matches(location, "project_id", "project_version", "checkout_id")
        else { throw DesktopError.stale }
        let page = try await read(DesktopRequest.chatReviewPath, body: query)
        guard page.nativeCheckoutIssue(checkout) == nil else { throw DesktopError.stale }
    }
}

@MainActor
protocol TerminalKeyboard: TerminalDisplay {
    func type(_ input: String)
    func acceptsPaste() -> Bool
}

extension WatchTerminal: TerminalKeyboard {
    func acceptsPaste() -> Bool { acceptsInput(.paste) }
}

enum NativeChatPlace: Equatable {
    case checkout, folder(String), scratch
}

@MainActor
extension DesktopModel {
    func nativeContextMatches(_ body: J) -> Bool {
        if body["kind"] == "continue_native_claude" {
            let prior = body["prior"]
            return chatTarget?.id == prior["chat_id"].text && chatTarget?.epoch == prior["epoch"].text && !hasOpenWork
        }
        let location = body["location"]
        return chatTarget == nil && (location["kind"] != "checkout" || location["project_id"].text == projectID)
    }
}

@MainActor
final class NativeChatReview: ObservableObject {
    struct Origin: Equatable {
        let generation, freshness, request: UUID
        let project, checkout: J

        @MainActor
        init(_ model: DesktopModel, request: UUID, project: J = .null, checkout: J = .null) {
            let route = model.preparationRoute
            generation = route.generation
            freshness = route.freshness
            self.request = request
            self.project = project
            self.checkout = checkout
        }
    }

    // Holds the reviewed reply with the checkout and query that it covers.
    @Published private(set) var evidence = J.null
    @Published private(set) var checkoutIssue: String?
    @Published private(set) var failure: String?
    @Published private(set) var checking = false
    private var attempt = UUID()

    func capability(shell: Bool) -> J { evidence["review"][shell ? "shell" : "claude"] }

    func check(_ model: DesktopModel, origin: Origin) async {
        let token = UUID()
        attempt = token
        evidence = .null
        checkoutIssue = nil
        failure = nil
        checking = false
        guard let client = model.chatClient else {
            failure = "Reconnect to review this terminal."
            return
        }
        let route = model.preparationRoute
        checking = true
        do {
            let reply = try await client.read(DesktopRequest.nativeReviewPath, body: J.nativeReviewQuery)
            var reviewed: J = ["review": reply, "query": .null, "checkout": .null]
            var issue: String?
            if !origin.checkout.isNull {
                let query = J.chatReviewQuery(project: origin.project, checkout: origin.checkout)
                let page = try await client.read(DesktopRequest.chatReviewPath, body: query)
                issue = page.nativeCheckoutIssue(origin.checkout)
                if issue == nil {
                    reviewed["query"] = query
                    reviewed["checkout"] = origin.checkout
                }
            }
            guard token == attempt else { return }
            guard !Task.isCancelled, route == model.preparationRoute, model.chatClient?.identity == client.identity
            else { throw DesktopError.stale }
            evidence = reviewed
            checkoutIssue = issue
        } catch {
            guard token == attempt else { return }
            failure = (error as? DesktopError ?? .unavailable).localizedDescription
        }
        checking = false
    }

    func issue(in model: DesktopModel, shell: Bool) -> String? {
        if let reason = model.chatBlock() { return reason }
        if checking { return "Checking this Mac…" }
        if let failure { return failure }
        let program = capability(shell: shell), chat = model.state["chat"]
        if program.isNull { return "Check this Mac before opening." }
        if !program["available"].flag { return program["reason"].text }
        if Int64(chat.chatActiveCount) >= (chat["open_limit"].number ?? 0) {
            return "Close a chat or increase the open chat limit in Settings."
        }
        return nil
    }

    func consent(shell: Bool, allowed: Bool) -> J {
        ["review_key": capability(shell: shell)["review_key"], "allow_account_access": .bool(allowed)]
    }

    func terms(shell: Bool, location: J) -> [String] {
        [NativeChatText.access, "Program · " + capability(shell: shell)["executable"].text,
         shell ? NativeChatText.foreground : "Argus Prime sends no first message. Claude’s own prompts appear in the terminal.",
         NativeChatText.holds(location)] + evidence["review"]["disclosures"].items.map(\.text)
    }
}

private enum NativeChatText {
    static let access = "This is your own terminal with your normal Mac account access. The starting folder doesn’t limit what it can reach. Background jobs can keep running after you close it."
    static let consent = "Open with my normal Mac account access"
    static let foreground = "When another program comes to the front, Argus Prime releases the keyboard. Take it again to type into that program."

    static func holds(_ location: J) -> String {
        let waits = "Setup that copies live files or runs commands waits until this terminal closes. Target checkpoints, publication, merge, relinking and workspace cleanup wait too."
        switch location["kind"].text {
        case "checkout":
            return "Selected checkout · Managed tasks can continue in separate worktrees, including local review commits. Other projects that overlap this folder or share its repository wait until the terminal closes. " + waits
        case "folder":
            return "Chosen folder · Managed work pauses in every project that contains the folder, sits inside it or shares its Git repository through a linked checkout until this terminal closes. " + waits
        case "scratch":
            return "Scratch folder · It belongs to no project, so it holds no project work."
        default:
            return "Choose a starting folder to see which project work waits."
        }
    }
}

@MainActor
struct NativeChatForm: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var workspace: ChatWorkspaceReview
    let shell: Bool
    @Binding var title: String
    @Binding var place: NativeChatPlace?
    let chooseFolder: () -> Void
    let inspect: () -> Void
    @Environment(\.studio) private var studio
    @StateObject private var review = NativeChatReview()
    @State private var allowed = false
    @State private var request = UUID()

    private var chat: J { model.state["chat"] }
    private var project: J { model.state.chatProject(model.projectID) ?? .null }
    private var selection: ChatWorkspaceReview.Selection {
        workspace.scope(in: model).map { workspace.selection(for: $0) } ?? ChatWorkspaceReview.Selection()
    }
    private var checkout: J {
        let chosen = self.selection
        guard place == .checkout, !chosen.checkout.isNull, !project.isNull,
              chosen.project.sameChatRow(project.chatProjectReview) else { return .null }
        return chosen.checkout
    }
    private var reviewedProject: J {
        guard !checkout.isNull else { return .null }
        var reviewed = project.chatProjectReview
        reviewed["id"] = project["id"]
        return reviewed
    }
    private var location: J? {
        switch place {
        case .checkout?:
            let reviewed = review.evidence["checkout"]
            guard !reviewed.isNull, reviewed.sameChatRow(checkout) else { return nil }
            return ["kind": "checkout", "project_id": project["id"], "project_version": project["version"],
                    "checkout_id": reviewed["id"]]
        case .folder(let path)?: return ["kind": "folder", "path": .string(path)]
        case .scratch?: return ["kind": "scratch"]
        case nil: return nil
        }
    }
    private var placeLabel: String {
        switch place {
        case .checkout?:
            let chosen = self.checkout
            if chosen.isNull { return "No current checkout selected. Choose one in Inspect workspace." }
            let branch = chosen["branch"].isNull ? "Detached" : chosen["branch"].text
            return chosen["path"].text + "\n" + branch + " · " + String(chosen["head"].text.prefix(12))
        case .folder(let path)?: return path
        case .scratch?: return "New scratch folder with no project"
        case nil: return "No starting folder chosen"
        }
    }
    private var issue: String? {
        if let reason = review.issue(in: model, shell: shell) { return reason }
        if let reason = title.chatTitleIssue { return reason }
        if place == nil { return "Choose a starting folder." }
        if location == nil { return review.checkoutIssue ?? "Choose a current checkout in Inspect workspace." }
        return allowed ? nil : "Review the account access before opening."
    }

    var body: some View {
        let origin = NativeChatReview.Origin(model, request: request, project: reviewedProject, checkout: checkout)
        VStack(alignment: .leading, spacing: studio.gap) {
            TextField("Chat title", text: $title).textFieldStyle(.roundedBorder)
            HStack {
                if !model.projectID.isEmpty { Button("Selected checkout") { place = .checkout } }
                Button("Choose folder…", action: chooseFolder)
                Button("Scratch folder") { place = .scratch }
                if place == .checkout { Button("Inspect workspace", action: inspect) }
            }
            Text(verbatim: "Starting folder · " + placeLabel).textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            ChatWarning(NativeChatText.access)
            Toggle(NativeChatText.consent, isOn: $allowed).disabled(review.capability(shell: shell)["review_key"].isNull)
            HStack {
                Button(shell ? "Open workspace terminal…" : "Open Claude session…") { open() }
                    .desktopAction(.primary).disabled(issue != nil)
                Button("Check again") { request = UUID() }.disabled(review.checking)
            }
            if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true) }
            if shell {
                Text("Runs your Mac login shell. It’s separate from Claude and has no model setting.")
            } else {
                Text("Runs your installed Claude Code with Opus 5.6 at Medium effort, the only verified choice. Its own skills, slash commands, tools and permission prompts appear in the terminal.")
            }
            NativeChatTerms(review: review, shell: shell, location: location ?? .null)
            Text("Argus Prime can’t create a new worktree here. Create one with Git, then choose it in Inspect workspace.")
                .font(studio.secondary).foregroundColor(studio.muted)
        }.task(id: origin) { await review.check(model, origin: origin) }
            .onChange(of: [review.capability(shell: shell)["review_key"], location ?? .null]) { _ in allowed = false }
    }

    private func open() {
        guard issue == nil, let location, model.chatTarget == nil else { return }
        let name = title.trimmingCharacters(in: .whitespacesAndNewlines)
        var body: J = ["kind": shell ? "open_native_shell" : "open_native_claude", "expected_version": chat["version"],
                       "title": .string(name), "location": location]
        body["consent"] = review.consent(shell: shell, allowed: allowed)
        if !shell { body["profile"] = J.nativeChatProfile }
        let mode = shell ? "Workspace terminal · Your login shell" : "Claude session · " + J.nativeChatProfile.chatModelLabel
        let detail = [name, mode, "Starting folder · " + placeLabel] + review.terms(shell: shell, location: location)
        model.submitChat(body, title: shell ? "Open workspace terminal" : "Open Claude session",
                         detail: detail.joined(separator: "\n\n"), preview: review.evidence)
    }
}

@MainActor
private struct NativeChatTerms: View {
    @ObservedObject var review: NativeChatReview
    let shell: Bool
    let location: J
    @Environment(\.studio) private var studio

    var body: some View {
        let reply = review.evidence["review"]
        if !reply.isNull {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text("Before you open").font(studio.heading(.headline)).accessibilityAddTraits(.isHeader)
                ForEach(reply["disclosures"].items.indices, id: \.self) { index in
                    Text(verbatim: reply["disclosures"].items[index].text)
                }
                if shell { Text(NativeChatText.foreground) }
                Text(verbatim: NativeChatText.holds(location))
                let program = review.capability(shell: shell)["executable"]
                if program.present { Text(verbatim: "Program · " + program.text).textSelection(.enabled) }
                StudioDisclosure("Terminal environment") {
                    VStack(alignment: .leading, spacing: studio.rowGap) {
                        Text(verbatim: reply["environment_note"].text)
                        ForEach(reply["environment"].items, id: \.["name"].text) { variable in
                            Text(verbatim: variable["name"].text + " · " + variable["value"].text + "\nFrom " + variable["origin"].text)
                                .textSelection(.enabled)
                        }
                    }
                }
            }.font(studio.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }
}

@MainActor
struct NativeChatClosed: View {
    @ObservedObject var model: DesktopModel
    let row: J
    @Environment(\.studio) private var studio

    var body: some View {
        let native = row["native"]
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("This terminal is closed. Argus Prime kept no output from it.")
            if native["can_continue"].flag {
                NativeChatContinuation(model: model, row: row)
            } else if native["continue_reason"].present {
                Text(verbatim: native["continue_reason"].text)
            }
            Button("Remove from Chat…") { model.changeChat("delete_recording", row: row) }
                .desktopAction(.destructive).disabled(model.chatBlock() != nil || model.busy || model.confirmation != nil)
        }
    }
}

@MainActor
private struct NativeChatContinuation: View {
    @ObservedObject var model: DesktopModel
    let row: J
    @Environment(\.studio) private var studio
    @StateObject private var review = NativeChatReview()
    @State private var allowed = false
    @State private var request = UUID()

    private var issue: String? {
        review.issue(in: model, shell: false) ?? (allowed ? nil : "Review the account access before continuing.")
    }

    var body: some View {
        let origin = NativeChatReview.Origin(model, request: request)
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("Continue conversation").font(.headline).accessibilityAddTraits(.isHeader)
            Text("Opens a new terminal in the same folder and asks Claude to resume this exact conversation. Claude may decline. Nothing you typed earlier is sent again.")
            ChatWarning(NativeChatText.access)
            Toggle(NativeChatText.consent, isOn: $allowed).disabled(review.capability(shell: false)["review_key"].isNull)
            HStack {
                Button("Continue conversation…") { open() }.desktopAction(.primary).disabled(issue != nil)
                Button("Check again") { request = UUID() }.disabled(review.checking)
            }
            if let issue { Text(verbatim: issue).foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true) }
            NativeChatTerms(review: review, shell: false, location: row["native"]["location"])
        }.task(id: origin) { await review.check(model, origin: origin) }
            .onChange(of: review.capability(shell: false)["review_key"]) { _ in allowed = false }
    }

    private func open() {
        guard issue == nil, model.chatTarget == ChatTarget(row), row["native"]["can_continue"].flag else { return }
        let body: J = ["kind": "continue_native_claude", "expected_version": model.state["chat"]["version"],
                       "title": row["title"], "profile": row["profile"],
                       "prior": ["chat_id": row["id"], "epoch": row["epoch"], "version": row["version"]],
                       "consent": review.consent(shell: false, allowed: allowed)]
        let detail = [row["title"].text, row.chatModeLabel, "Starting folder · " + row["folder"].text,
                      "Claude is asked to resume this exact conversation. It may decline. Nothing you typed earlier is sent again."]
            + review.terms(shell: false, location: row["native"]["location"])
        model.submitChat(body, title: "Continue conversation", detail: detail.joined(separator: "\n\n"), preview: review.evidence)
    }
}
