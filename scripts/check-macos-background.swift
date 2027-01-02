import Darwin
import Foundation

private final class PendingRead {
    let done = DispatchSemaphore(value: 0)
    var reply: BackgroundControl.Reply?
}

private actor BoardService {
    static let stamp = "v1:" + desktopDigest("board")
    let identity = DesktopIdentity(instanceKey: desktopDigest(UUID().uuidString), incarnation: UUID().uuidString)
    static let alert: J = ["kind": "project_setup", "project_id": "a", "setup_operation_id": .null]
    private var revision = 83, taskVersion = 1, attempt = J.null, displayStamp = J.null
    private var draft = false
    private var heldRoute: String?
    private var held: CheckedContinuation<Void, Error>?
    private(set) var fullReads = 0
    private var chat = J.null, chatReview = J.null
    private(set) var chatReviewReads = 0
    var holding: Bool { held != nil }

    func offer(chat: J, review: J) { (self.chat, chatReview) = (chat, review) }

    // Holds only the next reply on the route, with the state it read before waiting.
    func advance(to revision: Int, taskVersion: Int = 1, attempt: J = .null, stamp: String? = BoardService.stamp,
                 draft: Bool = false, holding route: String? = nil) {
        (self.revision, self.taskVersion, self.attempt, self.draft, heldRoute) = (revision, taskVersion, attempt, draft, route)
        displayStamp = stamp.map { .string($0) } ?? .null
    }

    func release(_ result: Result<Void, Error>) {
        held?.resume(with: result)
        held = nil
    }

    func reply(_ data: Data) async throws -> Data {
        let request = try JSONDecoder().decode(J.self, from: data)
        let route = String(request["path"].text.prefix { $0 != "?" })
        var body = request["body"]
        if route == "/api/state" {
            fullReads += 1
            body = state
        } else if route == "/api/desktop-target" {
            body = ["outcome": "current", "attention_id": "setup", "target": Self.alert,
                    "incarnation": .string(identity.incarnation), "revision": .string(String(revision))]
        } else if route == DesktopRequest.chatReviewPath {
            chatReviewReads += 1
            for (key, value) in chatReview.fields { body[key] = value }
        } else {
            precondition(route == BoardBaseline.path, "A stale action reached the service")
            body["revision"] = .string(String(revision))
            body["task_count"] = 1
            body["ready_count"] = 0
            body["rows"] = .array(body["task_ids"].items.map {
                ["id": $0, "version": .int(Int64(taskVersion)), "title": "Title", "priority": 0, "lifecycle": "backlog",
                 "attention": "none", "attempt": .null]
            })
        }
        if heldRoute == route {
            heldRoute = nil
            try await withCheckedThrowingContinuation { held = $0 }
        }
        return try JSONEncoder().encode(["status": 200, "instance_key": .string(identity.instanceKey),
                                         "incarnation": .string(identity.incarnation), "body": body] as J)
    }

    private var state: J {
        let empty = ["ideas", "start_requests", "active_sessions", "attention", "task_actions", "permission_requests",
                     "permission_rules", "trip_setups", "trip_explorer", "trip_lanes", "trip_checks", "trip_task_verification",
                     "decisions", "continuation_actions", "recovery", "profile_sets", "task_recipes", "recipe_schedules",
                     "production_role_restrictions", "capabilities", "controls", "guidance", "check_suites", "checks",
                     "switches", "history", "restart_candidates", "workflow_execution", "workspace_cleanup"]
        var state = J.object(Dictionary(uniqueKeysWithValues: empty.map { ($0, J.array([])) }))
        let ids = ["a", "b"].map { J.string($0) }
        state["schema"] = 8
        state["incarnation"] = .string(identity.incarnation)
        state["revision"] = .string(String(revision))
        state["display_stamp"] = displayStamp
        state["attention"] = [["id": "setup", "title": "Setup", "category": "setup", "reason": "", "held_tasks": [],
                               "target": Self.alert, "action": ["kind": "open_setup", "label": "Open"]]]
        state["provider_validation"] = ["batches": [], "proofs": []]
        state["capacity"] = ["maximum": 4, "global_limit": 1, "version": 0, "active": 0, "parked": [], "providers": [],
                             "projects": .array(ids.map { ["project_id": $0, "limit": 1, "active": 0] })]
        state["projects"] = .array(ids.map { ["id": $0, "display_name": $0, "repository_path": "/work", "repository_identity": $0,
                                              "version": 1, "queue_paused": true, "archived": false] })
        let cards = [("task-a", "a"), ("task-b", "b")] + (draft ? [("draft", "a")] : [])
        state["tasks"] = .array(cards.map { ["id": .string($0.0), "project_id": .string($0.1), "title": "Title", "priority": 0,
                                             "lifecycle": "backlog", "attention": "none", "version": .int(Int64(taskVersion)),
                                             "archived": false, "can_archive": false, "active_attempt": attempt] })
        if !chat.isNull { state["chat"] = chat }
        return state
    }
}

struct BackgroundFixture {
    @MainActor static func run() async throws {
        alarm(30)
        try await Task.detached { try exercise() }.value
        try await verifyBoardSwitches()
        verifyChatReviewMatching()
        verifyChatCloseOutcome()
        verifyReleaseHold()
        try verifyPermissionRecovery()
        try await verifyBackgroundInstallation()
        print("Background control, attention and installation checks passed")
    }

    private static let chatCheckout: J = [
        "id": .string(desktopDigest("checkout")), "path": "/work", "current": true, "branch": "main",
        "head": .string(String(repeating: "a", count: 40)), "managed": .null,
    ]
    private static let chatReview: J = [
        "checkouts": [chatCheckout], "branches": [["name": "main", "head": .string(String(repeating: "a", count: 40))]],
        "default_branch": "main", "checkout_issue": .null, "branch_issue": .null, "chat_hold": .null, "task_hold": false,
    ]

    private static func chatProjection(available: Bool, rows: [J]) -> J {
        ["available": .bool(available), "reason": "", "full": false, "provider": "claude", "model": "claude-opus-5-6",
         "effort": "high", "open_limit": 2, "per_chat_bytes": .int(J.chatMiB), "total_bytes": .int(J.chatMiB),
         "version": 1, "used_bytes": 0, "rows": .array(rows)]
    }

    private static func chatRow(_ state: String, version: Int64) -> J {
        ["id": "chat", "epoch": "epoch", "project_id": "a", "version": .int(version), "state": .string(state), "reason": "",
         "title": "Title", "folder": "/work", "keyboard_available": false, "keyboard_reason": "", "paused": false,
         "limited": false, "used_bytes": 0, "dropped_bytes": 0, "gaps": 0, "attachment_revision": 0]
    }

    private static func verifyChatReviewMatching() {
        let project: J = ["id": "a", "version": 1]
        func reply(_ checkout: J = .null, _ changes: [String: J] = [:]) -> Bool {
            let query = J.chatReviewQuery(project: project, checkout: checkout)
            var body = query
            for (key, value) in chatReview.fields.merging(changes, uniquingKeysWith: { $1 }) { body[key] = value }
            return body.matchesChatReview(query)
        }
        let head = chatCheckout["head"], missing: J = ["id": .string(desktopDigest("missing"))]
        precondition(reply() && reply(chatCheckout))
        precondition(!reply(missing) && reply(missing, ["checkout_issue": "changed"]))
        precondition(!reply(.null, ["project_version": 2]) && !reply(.null, ["detail": "extra"]))
        precondition(!reply(.null, ["checkout_id": chatCheckout["id"]]) && !reply(.null, ["chat_hold": "unknown"]))

        // Git treats these canonically equal names as two branches.
        let composed: J = "caf\u{e9}", decomposed: J = "cafe\u{301}"
        let both: J = [["name": composed, "head": head], ["name": decomposed, "head": head]]
        precondition(reply(.null, ["branches": both, "default_branch": decomposed]))
        precondition(!reply(.null, ["branches": [["name": composed, "head": head]], "default_branch": decomposed]))
        precondition(ChatWorkspaceReview.Selection(branch: both.items[0]) != ChatWorkspaceReview.Selection(branch: both.items[1]))

        var moved = chatCheckout
        moved["head"] = .string(String(repeating: "b", count: 40))
        precondition(ChatWorkspaceReview.hold(chatCheckout, key: "id", in: [chatCheckout], issue: .null) == nil)
        precondition(ChatWorkspaceReview.hold(chatCheckout, key: "id", in: [moved], issue: .null) != nil)
        precondition(ChatWorkspaceReview.hold(chatCheckout, key: "id", in: [], issue: "limited") != nil)
    }

    // Uses the caller's connected model, and returns the scope whose note must survive its disconnect.
    @MainActor private static func verifyChatReviewScope(_ service: BoardService, _ model: DesktopModel)
        async throws -> ChatWorkspaceReview.Scope {
        let review = model.chatWorkspace
        let chat = chatProjection(available: false, rows: []), ready = chatProjection(available: true, rows: [])
        func current() -> J? { review.reply(for: review.context(in: model))?.value }
        func refresh(to revision: Int, taskVersion: Int = 1) async throws {
            await service.advance(to: revision, taskVersion: taskVersion)
            model.refresh()
            try await settle { !model.refreshing && model.state["revision"].text == String(revision) }
        }

        model.showChats(project: "a")
        precondition(model.page != .chat, "Chat opened without a projection")
        await service.offer(chat: chat, review: chatReview)
        try await refresh(to: 110)
        model.showChats(project: "a")
        guard model.page == .chat, let scope = review.scope(in: model) else { preconditionFailure() }
        review.setNote("Keep this", for: scope)
        await review.check(model)
        precondition(current() != nil)

        let open = DesktopRequest(path: "/api/chat/command", body: [
            "kind": "open", "operation_id": .string(UUID().uuidString), "expected_version": 1, "title": "Title",
            "project_id": .null, "path": .null, "project_review": .null, "text_only": true, "allow_limited": true,
        ])
        precondition(open.chatReview(in: ["incarnation": "service", "chat": ready]) != nil)
        precondition(open.chatReview(in: model.state) == nil && !model.chatContextMatches(open))

        // The panel starts a read only when the origin changes. A task update must hide the reply instead.
        let origin = review.origin(in: model), reads = await service.chatReviewReads
        try await refresh(to: 111, taskVersion: 2)
        precondition(current() == nil && !review.checking && review.origin(in: model) == origin)
        model.showChats(project: "")
        await review.check(model)
        guard model.page == .chat, let scratch = review.scope(in: model) else { preconditionFailure() }
        precondition(review.context(in: model) == nil && review.note(for: scratch).isEmpty)
        let unread = await service.chatReviewReads
        precondition(unread == reads, "Scratch or a task update reached the service")
        model.showChats(project: "a")
        precondition(review.note(for: scope) == "Keep this")
        await review.check(model)
        precondition(current() != nil)

        guard let context = review.context(in: model) else { preconditionFailure() }
        review.select(checkout: chatCheckout, for: context)
        precondition(current() == nil, "A new selection kept the old status")
        var changed = chatReview
        changed["checkouts"] = []
        changed["checkout_issue"] = "changed"
        await service.offer(chat: chat, review: changed)
        await review.check(model)
        precondition(current() == nil && review.selection(for: scope).checkout.isNull)
        precondition(review.clearedReason(for: scope) != nil)

        // A partial list cannot prove the selected checkout changed.
        await service.offer(chat: chat, review: chatReview)
        await review.check(model)
        guard let fresh = review.context(in: model), current() != nil else { preconditionFailure() }
        review.select(checkout: chatCheckout, for: fresh)
        changed["checkout_issue"] = "limited"
        await service.offer(chat: chat, review: changed)
        await review.check(model)
        precondition(current()?["checkout_issue"] == "limited" && review.selection(for: scope).checkout == chatCheckout)
        precondition(review.clearedReason(for: scope) == nil)

        await service.advance(to: 111, taskVersion: 2, holding: DesktopRequest.chatReviewPath)
        let late = Task { await review.check(model) }
        try await settle { await service.holding }
        model.showChats(project: "b")
        await service.release(.success(()))
        await late.value
        guard let other = review.scope(in: model), other != scope else { preconditionFailure() }
        precondition(current() == nil && review.note(for: other).isEmpty && review.selection(for: other).checkout.isNull)

        changed["detail"] = "extra"
        await service.offer(chat: chat, review: changed)
        model.showChats(project: "a")
        await review.check(model)
        precondition(current() == nil && review.failure != nil && !review.checking)
        await service.offer(chat: .null, review: .null)
        return scope
    }

    private static func verifyChatCloseOutcome() {
        let operation = J.string(UUID().uuidString)
        let request = DesktopRequest(path: "/api/chat/command", body: [
            "kind": "close", "operation_id": operation, "expected_version": 1, "chat_id": "chat", "epoch": "epoch",
        ])
        let receipt: J = ["operation_id": operation, "entity_kind": "chat", "entity_id": "chat", "version": 2,
                          "state": "closing", "detail": [:]]
        func snapshot(_ state: String, _ version: Int64) -> J {
            ["incarnation": "service", "chat": chatProjection(available: true, rows: [chatRow(state, version: version)])]
        }
        precondition(request.matchesChatCloseLookup(["result": .null]) && request.matchesChatCloseLookup(["result": receipt]))
        let before = snapshot("open", 1)
        precondition(request.chatOutcome(receipt, before: before, after: snapshot("closing", 2)) ==
            "Close request recorded. Current status · Closing.")
        precondition(request.chatOutcome(receipt, before: before, after: before) == nil)

        func history(_ rows: [J], service: J = "service") -> J {
            ["incarnation": service, "chat": chatProjection(available: true, rows: rows)]
        }
        func changing(_ value: J, _ key: String, _ replacement: J) -> J {
            var copy = value
            copy[key] = replacement
            return copy
        }
        let empty = history([]), unlisted = "Close request recorded. This chat is no longer listed. Claude’s process exit is unconfirmed."
        // A direct close still has the row it closed. A saved close may start from empty history.
        for prior in [before, snapshot("closing", 2), empty] {
            precondition(request.chatOutcome(receipt, before: prior, after: empty) == unlisted)
        }
        let otherEpoch = changing(chatRow("closing", version: 2), "epoch", "other")
        for prior in [history([otherEpoch]), snapshot("open", 2), snapshot("open", 0), ["incarnation": "service"]] {
            precondition(request.chatOutcome(receipt, before: prior, after: empty) == nil)
        }
        for latest in [history([otherEpoch]), history([], service: "other"), ["incarnation": "service"]] {
            precondition(request.chatOutcome(receipt, before: empty, after: latest) == nil)
        }
        let unnamed = history([], service: "")
        precondition(request.chatOutcome(receipt, before: unnamed, after: unnamed) == nil)
        let inexact = [J.null, changing(receipt, "extra", true), changing(receipt, "detail", ["exited": true]),
                       changing(receipt, "operation_id", .string(UUID().uuidString)), changing(receipt, "entity_id", "other"),
                       changing(receipt, "version", 3), changing(receipt, "state", "closed")]
        for result in inexact { precondition(request.chatOutcome(result, before: empty, after: empty) == nil) }

        guard let body = request.body else { preconditionFailure() }
        let later = DesktopRequest(path: request.path, body: changing(body, "expected_version", 2))
        precondition(later.chatOutcome(changing(receipt, "version", 3), before: before, after: empty) == nil)
        let pause = DesktopRequest(path: request.path, body: changing(body, "kind", "pause"))
        precondition(pause.chatOutcome(changing(receipt, "state", "paused"), before: before, after: empty) == nil)
    }

    @MainActor private static func settle(_ ready: () async -> Bool) async throws {
        while !(await ready()) { try await Task.sleep(nanoseconds: 1_000_000) }
    }

    @MainActor private static func verifyFullReads(_ service: BoardService, _ client: NativeClient, _ model: DesktopModel) async throws {
        let changed = "v1:" + desktopDigest("changed"), replaced: J = ["id": "new", "status": "running", "phase": "planning"]
        func poll(_ revision: String, _ stamp: String?) {
            model.connect(client, revision: revision, targetObservation: TargetObservation(digest: nil), displayStamp: stamp)
        }
        func supersede(by revision: Int, holding route: String? = nil, releasing outcome: Result<Void, Error> = .success(())) async {
            await service.advance(to: revision, attempt: replaced, stamp: changed, holding: route)
            poll(String(revision), changed)
            await service.release(outcome)
        }
        func loaded(_ revision: String) -> Bool { !model.refreshing && model.state["revision"].text == revision }
        await service.advance(to: 84)
        poll("84", BoardService.stamp)
        try await settle { loaded("84") }
        precondition(model.storageAvailable, "The journal refused the fixture's private storage")
        model.filterWorkspace("a")

        guard let ticket = model.workspaceTickets.first else { preconditionFailure() }
        await service.advance(to: 85, holding: "/api/state")
        model.openBoardTicket(ticket, revision: "84")
        try await settle { await service.holding }
        await supersede(by: 86)
        try await settle { loaded("86") }
        precondition(model.page == .board && !model.message.isEmpty)

        // The card never changes here. Only the second supersession refuses it, whether or not either read failed.
        let failed = Result<Void, Error>.failure(DesktopError.unavailable), read = Result<Void, Error>.success(())
        for (shown, first, second) in [(86, failed, read), (89, read, failed), (92, read, read)] {
            model.showError("")
            guard let current = model.workspaceTickets.first else { preconditionFailure() }
            await service.advance(to: shown + 1, attempt: replaced, stamp: changed, holding: "/api/state")
            model.openBoardTicket(current, revision: String(shown))
            try await settle { await service.holding }
            await supersede(by: shown + 2, holding: "/api/state", releasing: first)
            try await settle { await service.holding }
            precondition(model.state["revision"].text == String(shown) && model.page == .board && model.message.isEmpty)
            await supersede(by: shown + 3, releasing: second)
            try await settle { loaded(String(shown + 3)) }
            precondition(model.page == .board && !model.message.isEmpty && model.problem == nil)
        }

        // Readiness can keep changing without a new revision while the service withholds its stamp.
        let reads = await service.fullReads
        await service.advance(to: 95, taskVersion: 2, attempt: replaced, stamp: nil, holding: "/api/state")
        poll("95", nil)
        try await settle { await service.holding }
        poll("95", nil)
        await service.release(.success(()))
        try await settle { loaded("95") }
        let coalescedReads = await service.fullReads
        precondition(coalescedReads == reads + 1 && model.workspaceTickets.first?.task["version"] == 2)
        await service.advance(to: 95, taskVersion: 3, attempt: replaced, stamp: nil)
        poll("95", nil)
        try await settle { loaded("95") }
        let repeatedReads = await service.fullReads
        precondition(repeatedReads == reads + 2 && model.workspaceTickets.first?.task["version"] == 3)

        guard let hash = DesktopActivation.fingerprint(BoardService.alert) else { preconditionFailure() }
        let alert = DesktopActivation(identity: service.identity, attentionID: "setup", episode: "v1:" + hash, targetHash: hash)
        let moves: [(project: String, opens: Bool, move: @MainActor () -> Void)] = [
            ("a", true, {}),
            ("b", false, { model.filterWorkspace("b") }),
            ("a", false, { model.filterWorkspace("b"); model.filterWorkspace("a") }),
            ("a", false, { model.ticketFilters.highPriority = true }),
            ("a", false, { model.ticketFilters.highPriority = true; model.ticketFilters.highPriority = false }),
            ("a", false, { model.dismissWorkspace() })
        ]
        for route in ["/api/state", "/api/desktop-target"] {
            for (project, opens, move) in moves {
                model.filterWorkspace("a")
                model.ticketFilters.highPriority = false
                var tapped = alert
                tapped.navigation = model.navigationID
                await service.advance(to: 95, holding: route)
                model.activate(tapped)
                try await settle { await service.holding }
                move()
                await service.release(.success(()))
                try await settle { loaded("95") }
                precondition(model.page == (opens ? .projects : .board) && model.workspaceProjectID == project)
                if opens { continue }
                // The same tap may still be queued behind a poll.
                model.activate(tapped)
                precondition(!model.refreshing)
            }
        }

        // The failed read started before the click, and the alert before both.
        model.filterWorkspace("a")
        model.ticketFilters.highPriority = false
        guard let clicked = model.workspaceTickets.first else { preconditionFailure() }
        var outranked = alert
        outranked.navigation = model.navigationID
        await service.advance(to: 95, holding: "/api/state")
        model.refresh()
        try await settle { await service.holding }
        model.openBoardTicket(clicked, revision: "95")
        model.activate(outranked)
        await service.release(.failure(DesktopError.unavailable))
        try await settle { loaded("95") }
        precondition(model.page == .inbox && model.taskID == clicked.id)

        // Back leaves the draft selected, and the read that removes it overlaps the next click.
        func click(_ id: String) {
            guard let ticket = model.workspaceTickets.first(where: { $0.id == id }) else { preconditionFailure() }
            model.openBoardTicket(ticket, revision: model.state["revision"].text)
        }
        let clicks: [(shown: Int, first: String, next: String?, filters: Bool, opens: Bool)] = [
            (96, "task-a", nil, false, true), (98, "draft", "task-a", false, true),
            (100, "draft", nil, false, false), (102, "task-a", nil, true, false)
        ]
        for (shown, first, next, filters, opens) in clicks {
            model.filterWorkspace("a")
            model.ticketFilters.highPriority = false
            await service.advance(to: shown, draft: true)
            model.refresh()
            try await settle { loaded(String(shown)) }
            click("draft")
            try await settle { loaded(String(shown)) }
            model.goBack()
            model.showError("")
            await service.advance(to: shown + 1, holding: "/api/state")
            model.refresh()
            try await settle { await service.holding }
            click(first)
            await service.advance(to: shown + 1, holding: "/api/state")
            await service.release(.success(()))
            try await settle { await service.holding }
            precondition(model.page == .board && model.taskID == "draft" && model.message.isEmpty)
            if let next { click(next) }
            if filters { model.ticketFilters.highPriority = true }
            await service.release(.success(()))
            try await settle { loaded(String(shown + 1)) }
            precondition(model.page == (opens ? .inbox : .board) && model.taskID == (opens ? "task-a" : ""))
            precondition(model.message.isEmpty == (opens || filters))
        }
        let scope = try await verifyChatReviewScope(service, model), review = model.chatWorkspace
        model.disconnect()
        precondition(review.context(in: model) == nil && review.note(for: scope) == "Keep this")
        precondition(review.selection(for: scope).checkout == chatCheckout)
    }

    @MainActor private static func verifyBoardSwitches() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("agentpane-board-\(UUID().uuidString)")
        let privateFolder: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false, attributes: privateFolder)
        defer { try? FileManager.default.removeItem(at: root) }
        // The journal creates its own folders, but expects Application Support to exist.
        try FileManager.default.createDirectory(at: root.appendingPathComponent("Library/Application Support"),
                                                withIntermediateDirectories: true, attributes: privateFolder)
        let suite = root.lastPathComponent
        guard let defaults = UserDefaults(suiteName: suite) else { throw DesktopError.storage }
        defer { defaults.removePersistentDomain(forName: suite) }
        let preferences = MacPreferences(store: defaults, copyText: { _, _ in nil })
        @MainActor func makeModel() -> DesktopModel {
            DesktopModel(preferences: preferences, journal: LiveJournal(home: root), admission: { _, _ in },
                         makeWatchConnection: { nil })
        }
        let service = BoardService()
        let client = NativeClient(identity: service.identity) { data, _ in try await service.reply(data) }
        try await verifyFullReads(service, client, makeModel())
        let cases: [(home: String, away: String, late: Result<Void, Error>, changes: Bool)] =
            [("a", "b", .success(()), true), ("b", "a", .failure(DesktopError.unavailable), false)]
        for (home, away, late, changes) in cases {
            await service.advance(to: 82)
            let model = makeModel()
            func loaded(_ revision: String) -> Bool { !model.refreshing && model.state["revision"].text == revision }
            model.connect(client, revision: "82", displayStamp: BoardService.stamp)
            try await settle { loaded("82") }
            precondition(model.storageAvailable, "The journal refused the fixture's private storage")
            model.filterWorkspace(home)
            model.boardCardAppeared("task-" + home)

            guard let unpolled = model.workspaceTickets.first else { preconditionFailure() }
            await service.advance(to: 83, taskVersion: 2)
            model.openBoardTicket(unpolled, revision: "82")
            try await settle { loaded("83") }
            precondition(model.page == .board && !model.message.isEmpty)
            model.showError("")

            await service.advance(to: 84, holding: BoardBaseline.path)
            model.connect(client, revision: "84", displayStamp: BoardService.stamp)
            try await settle { await service.holding }
            model.filterWorkspace(away)
            model.filterWorkspace(home)
            await service.release(late)
            try await settle { loaded("84") }
            precondition(model.problem == nil && model.boardConfirmation == nil && model.workspaceProjectID == home)

            await service.advance(to: 86)
            model.connect(client, revision: "85", displayStamp: BoardService.stamp)
            try await settle { model.boardConfirmation?.revision == 86 }
            precondition(model.state["revision"] == "84")
            model.submit("/api/command", body: ["kind": "stale"], confirm: "Stale", detail: "", onSuccess: { _ in preconditionFailure() })
            precondition(model.confirmation == nil && model.pending == nil && !model.message.isEmpty)
            try await settle { loaded("86") }

            await service.advance(to: 87)
            model.connect(client, revision: "87", displayStamp: BoardService.stamp)
            try await settle { model.boardConfirmation?.revision == 87 }
            let epoch = model.selectionEpoch
            model.dismissWorkspace()
            precondition(model.boardConfirmation == nil && !model.refreshing && model.selectionEpoch != epoch)
            model.connect(client, revision: "87", displayStamp: BoardService.stamp)
            try await settle { model.boardConfirmation?.revision == 87 }
            model.boardCardAppeared("unchecked")
            precondition(model.boardConfirmation == nil)
            guard let ticket = model.workspaceTickets.first else { preconditionFailure() }
            await service.advance(to: 88, taskVersion: changes ? 2 : 1)
            model.openBoardTicket(ticket, revision: "87")
            precondition(model.page == .board)
            model.openBoardTicket(ticket, revision: "86")
            try await settle { loaded("88") }
            precondition(model.page == (changes ? .board : .inbox) && (changes || model.taskID == ticket.id))
            model.disconnect()
        }
    }

    private static func exercise() throws {
        let root = "/private/tmp/agentpane-read-\(UUID().uuidString)"
        let key = desktopDigest(root)
        let directory = "/private/tmp/agentpane-\(key.prefix(20))"
        let path = directory + "/control.sock"
        let control = BackgroundControl(root: root, instanceKey: key)
        let boot = UUID().uuidString, next = UUID().uuidString
        let attention = BackgroundControl.Request.attention(incarnation: boot)
        let workspace = BackgroundControl.Request.workspace(incarnation: boot)

        func read(_ request: BackgroundControl.Request, timeout: TimeInterval = 15,
                  serve: () throws -> Void = {}) throws -> BackgroundControl.Reply {
            let pending = PendingRead()
            DispatchQueue.main.async {
                control.read(request, deadline: .now() + timeout) { reply in
                    dispatchPrecondition(condition: .onQueue(.main))
                    pending.reply = reply
                    pending.done.signal()
                }
            }
            try serve()
            precondition(pending.done.wait(timeout: .now() + 3) == .success)
            guard let reply = pending.reply else { preconditionFailure() }
            return reply
        }

        precondition(mkdir(directory, 0o700) == 0)
        defer { rmdir(directory) }
        guard case .missing = try read(.status) else { preconditionFailure() }
        precondition(mkdir(root, 0o700) == 0)
        defer { rmdir(root) }
        let listener = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        precondition(listener >= 0)
        defer { Darwin.close(listener) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        withUnsafeMutableBytes(of: &address.sun_path) { target in
            path.utf8CString.withUnsafeBytes { target.copyBytes(from: $0) }
        }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        precondition(bound == 0)
        defer { unlink(path) }
        precondition(chmod(path, 0o600) == 0)
        guard case .refused = try read(.status) else { preconditionFailure() }
        precondition(Darwin.listen(listener, 2) == 0)

        var peer: Int32 = -1
        var connections = 0, operations = [String]()
        func drop() {
            if peer >= 0 { Darwin.close(peer) }
            peer = -1
        }
        defer { drop() }
        func expect(_ kind: String, _ response: String = "") throws {
            if kind == "hello" {
                drop()
                peer = Darwin.accept(listener, nil, nil)
                precondition(peer >= 0)
                connections += 1
            }
            var byte: UInt8 = 0, request = Data()
            while Darwin.recv(peer, &byte, 1, 0) == 1, byte != 10 {
                request.append(byte)
                precondition(request.count <= 512)
            }
            precondition(byte == 10)
            let message = try JSONDecoder().decode(J.self, from: request)
            if kind == "hello" {
                precondition(message == ["kind": "hello", "generation": 6, "client_kind": "human_cli",
                                         "required_features": ["control_requests_v1", "single_agent_presets_v1", "native_companion_v1"]])
            } else {
                precondition(message == ["kind": .string(kind)])
            }
            operations.append(kind)
            if !response.isEmpty {
                let handle = FileHandle(fileDescriptor: peer, closeOnDealloc: false)
                let bytes = Data(response.utf8)
                if let split = bytes.firstIndex(of: 0xe2) {
                    try handle.write(contentsOf: bytes[...split])
                    try handle.write(contentsOf: bytes[(split + 1)...])
                } else {
                    try handle.write(contentsOf: bytes)
                }
            }
        }

        let hello = #"{"ok":true,"descriptor":{"generation":6,"instance_id":"fixture","server_version":"1","supported_features":["control_requests_v1","single_agent_presets_v1","native_companion_v1"]}}"# + "\n"
        func result(_ json: String) -> String { #"{"ok":true,"result":\#(json),"error":null}"# + "\n" }
        func status(_ id: String, draining: Bool = false) -> String {
            result(#"{"instance":{"instance_id":"fixture","boot_id":"\#(id)","data_dir":"\#(root)","control_socket":"\#(path)"},"coordinator":{"draining":\#(draining)}}"#)
        }
        let identity = #""instance_key":"\#(key)","incarnation":"\#(boot)","revision":"7""#
        let snapshot = result(#"{\#(identity),"projects":[],"tasks":[],"attention":[],"sessions":[]}"#)
        let empty = result(#"{\#(identity),"count":0,"state":"complete","entries":[]}"#)
        let digest = desktopDigest("first target")
        let observed = #"{\#(identity),"count":0,"state":"complete","entries":[],"target_observation":"\#(digest)"}"#
        let episode = "v1:" + String(repeating: "a", count: 64)
        func padded(_ size: Int) -> String {
            let body = #"{\#(identity),"count":1,"state":"complete","entries":[{"attention_id":"item…","category":"decision","episode_key":"\#(episode)","target":{"kind":"diagnostics"}}]"#
            return result(body + String(repeating: " ", count: size - body.utf8.count - 1) + "}")
        }

        func freshStatus(_ id: String, draining: Bool = false) throws {
            try expect("hello", hello)
            try expect("status", status(id, draining: draining))
        }
        let initial = try read(.status) { try freshStatus(boot) }
        guard case .status(let first) = initial, first.incarnation == boot, !first.draining else { preconditionFailure() }
        guard case .attention(let baseline) = try read(attention, serve: { try expect("attention_snapshot", empty) }),
              case .status = try read(.status, serve: { try expect("status", status(boot)) }),
              case .attention(let repeated) = try read(attention, serve: { try expect("attention_snapshot", result(observed)) }),
              case .workspace(let loaded) = try read(workspace, serve: { try expect("desktop_workspace", snapshot) })
        else { preconditionFailure() }
        precondition(connections == 1 && operations == [
            "hello", "status", "attention_snapshot", "status", "attention_snapshot", "desktop_workspace"
        ])

        var alerts = BackgroundAttention()
        alerts.observe(boot: first.incarnation)
        alerts.reconcile([])
        precondition(alerts.consume(baseline, enabled: true) == .save)
        precondition(alerts.consume(repeated, enabled: true) == .unchanged)
        try verifyTargetObservation(baseline, repeated, payload: observed)
        precondition(alerts.accept(boot: loaded.incarnation, revision: loaded.revision))
        drop()
        let recovered = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(128 * 1024))
        }
        guard case .attention(let current) = recovered, current.entries.first?.episode_key == episode,
              current.incarnation == boot, current.revision == baseline.revision, connections == 2,
              case .deliver(let delivery) = alerts.consume(current, enabled: true),
              delivery.episode == episode, delivery.incarnation == boot, delivery.attempts == 1,
              delivery.state == .attempted, alerts.ledger.entries[episode] == delivery else { preconditionFailure() }
        drop()
        let refreshed = try read(.status) { try freshStatus(boot) }
        guard case .status(let again) = refreshed, again == first,
              connections == 3, operations.count == 11 else { preconditionFailure() }
        precondition(!alerts.observe(boot: again.incarnation))
        drop()
        let changed = try read(workspace) { try freshStatus(next) }
        guard case .status(let new) = changed, new.incarnation == next, !new.draining else { preconditionFailure() }
        try verifyEpisodes(alerts, first: delivery, current: current, nextBoot: new.incarnation)
        drop()
        let stopping = try read(.attention(incarnation: next)) {
            try freshStatus(next, draining: true)
        }
        guard case .status(let draining) = stopping, draining.draining else { preconditionFailure() }
        let oversized = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(128 * 1024 + 1))
        }
        guard case .failure(.tooLarge) = oversized else { preconditionFailure() }
        let denied = try read(.status) { try expect("hello", #"{"ok":false,"protocol_error":{"reason":"refused"}}"# + "\n") }
        guard case .failure(.protocolRefused) = denied else { preconditionFailure() }

        var workspaceAlerts = BackgroundAttention()
        workspaceAlerts.reconcile([])
        let good = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", padded(512))
        }
        guard case .attention(let before) = good else { preconditionFailure() }
        precondition(workspaceAlerts.consume(before, enabled: true) == .save)
        let refusals: [(String, BackgroundControl.Failure, String)] = [
            ("snapshot unavailable", .failed, "c"),
            ("This workspace is too large to load. Open Diagnostics and check the service data size.", .workspaceTooLarge, "d"),
            ("malformed control request", .incompatible, "e")
        ]
        for (message, expected, digit) in refusals {
            let failedWorkspace = try read(workspace) {
                try expect("desktop_workspace", #"{"ok":false,"result":null,"error":"\#(message)"}"# + "\n")
            }
            guard case .failure(let failure) = failedWorkspace, failure == expected else { preconditionFailure() }
            switch (failure, failure.problem) {
            case (.failed, _): break
            case (.workspaceTooLarge, .tooLarge), (.incompatible, .incompatible):
                precondition(!failure.problem.invalidatesStatus)
            default: preconditionFailure()
            }
            precondition(!workspaceAlerts.gap(afterWorkspaceFailure: failure))
            let newEpisode = "v1:" + String(repeating: digit, count: 64)
            let following = try read(attention) {
                try freshStatus(boot)
                try expect("attention_snapshot", padded(512).replacingOccurrences(of: episode, with: newEpisode))
            }
            guard case .attention(let after) = following, after.incarnation == before.incarnation,
                  after.revision == before.revision, case .deliver(let eligible) = workspaceAlerts.consume(after, enabled: true),
                  eligible.episode == newEpisode else { preconditionFailure() }
            precondition(workspaceAlerts.ledger.entries[episode]?.state == .baseline)
            precondition(workspaceAlerts.complete(eligible, accepted: true))
        }
        let wrongWorkspace = try read(workspace) {
            try expect("desktop_workspace", snapshot.replacingOccurrences(of: boot, with: next))
        }
        guard case .failure(let mismatch) = wrongWorkspace, case .changed = mismatch else { preconditionFailure() }
        precondition(workspaceAlerts.gap(afterWorkspaceFailure: mismatch))
        precondition(workspaceAlerts.ledger.needsBaseline)

        let wrong = try read(attention) {
            try freshStatus(boot)
            try expect("attention_snapshot", empty.replacingOccurrences(of: boot, with: next))
        }
        guard case .failure(.changed) = wrong else { preconditionFailure() }
        let reopened = try read(.status) { try freshStatus(boot) }
        guard case .status = reopened else { preconditionFailure() }
        let partial = try read(attention) {
            try expect("attention_snapshot", "{\"ok\":")
            drop()
        }
        guard case .failure(.invalid) = partial else { preconditionFailure() }
        let timeout = try read(.status, timeout: 1) {
            try expect("hello", hello)
            try expect("status")
        }
        guard case .failure(.timedOut) = timeout else { preconditionFailure() }

        DispatchQueue.main.async {
            control.read(.status) { _ in preconditionFailure("Cancelled callback") }
            control.read(attention) { _ in preconditionFailure("Cancelled queued read") }
        }
        try expect("hello", hello)
        try expect("status")
        DispatchQueue.main.async { control.cancel() }
        var closed = pollfd(fd: peer, events: Int16(POLLIN), revents: 0)
        var byte: UInt8 = 0
        precondition(Darwin.poll(&closed, 1, 1500) == 1 && Darwin.recv(peer, &byte, 1, 0) == 0)
        let replacement = try read(.status) { try freshStatus(next) }
        guard case .status(let renewed) = replacement, renewed.incarnation == next else { preconditionFailure() }
        precondition(connections == 16 && operations.count == 47)
        guard case .failure(.invalid) = try read(.workspace(incarnation: next), serve: {
            try expect("desktop_workspace", #"{"ok":false,"error":"malformed control request"}"# + "\n")
        }) else { preconditionFailure() }
        precondition(chmod(path, 0o666) == 0)
        guard case .failure(.unsafeEndpoint) = try read(.status) else { preconditionFailure() }
        precondition(chmod(path, 0o600) == 0)
        let previous = directory + "/previous"
        precondition(rename(root, previous) == 0)
        defer { rmdir(previous) }
        precondition(mkdir(root, 0o700) == 0)
        guard case .failure(.changed) = try read(.status) else { preconditionFailure() }
        var pending = pollfd(fd: listener, events: Int16(POLLIN), revents: 0)
        precondition(Darwin.poll(&pending, 1, 0) == 0)
    }

    private static func verifyTargetObservation(_ baseline: BackgroundControl.Attention,
                                                _ repeated: BackgroundControl.Attention, payload: String) throws {
        var body = try JSONDecoder().decode(J.self, from: Data(payload.utf8))
        let digest = body["target_observation"]
        precondition(baseline.revision == repeated.revision && repeated.target_observation == digest.text)
        let missing = TargetObservation(digest: baseline.target_observation)
        let first = TargetObservation(digest: repeated.target_observation)
        let next = desktopDigest("second target")
        let second = TargetObservation(digest: next)
        var displayed: J = ["revision": .string(baseline.revision)]
        precondition(displayed.validTargetNotices && !missing.needsRefresh(in: displayed))
        precondition(first.needsRefresh(in: displayed))
        displayed["target_observation"] = digest
        precondition(displayed.validTargetNotices && !first.needsRefresh(in: displayed))
        precondition(second.needsRefresh(in: displayed) && missing.needsRefresh(in: displayed))
        displayed["target_observation"] = .string(next)
        precondition(!second.needsRefresh(in: displayed) && first.needsRefresh(in: displayed))
        for invalid in [J.null, .string("v1:" + digest.text), .string(digest.text.uppercased())] {
            displayed["target_observation"] = invalid
            precondition(!displayed.validTargetNotices)
            body["target_observation"] = invalid
            let bytes = try JSONEncoder().encode(body)
            precondition((try? JSONDecoder().decode(BackgroundControl.Attention.self, from: bytes)) == nil)
        }
    }

    private static func verifyPermissionRecovery() throws {
        let identity = DesktopIdentity(instanceKey: desktopDigest("fixture"), incarnation: UUID().uuidString)
        let command = DesktopRequest(path: "/api/command", body: ["kind": "decide_permission", "operation_id": "op",
            "request_id": "a", "expected_revision": 1, "decision": "deny", "reason": "private"])
        let client = NativeClient(identity: identity) { _, _ in preconditionFailure() }
        let conflict: J = ["error": "refused", "operation_id": "op", "outcome_unknown": false]
        let cases: [(J, J, Bool)] = [(409, conflict, true), (422, ["error": "invalid"], true), (422, conflict, false),
            (409, ["error": "refused", "operation_id": "op"], false), (409, ["error": "refused"], false)]
        for (status, body, refused) in cases {
            let reply: J = ["status": status, "body": body, "instance_key": .string(identity.instanceKey),
                            "incarnation": .string(identity.incarnation)]
            do {
                _ = try client.decode(JSONEncoder().encode(reply), for: command)
                preconditionFailure()
            } catch DesktopError.refused(false) { precondition(refused) }
            catch DesktopError.uncertain { precondition(!refused) }
        }
        var session: J = ["id": "s", "role": "manager", "role_generation_id": "g", "task_id": "t", "attempt_id": "x",
            "provider": "codex", "launch": ["cwd": "/work", "provider": "codex"], "native_session_id": "n",
            "status": "running", "generation_status": "running", "has_newer_generation": false, "transcript_epoch": "e",
            "permission_coverage": ["transcript_epoch": "e", "actionable_count": 1, "pending_delivery_count": 0, "unverified_ids": []]]
        let row: J = ["id": "a", "session_id": "s", "task_id": "t", "project_id": "p", "attempt_id": "x",
            "role_generation_id": "g", "native_session_id": "n", "actor": "manager", "provider": "codex", "tool_name": "tool",
            "revision": 1, "deadline_at": "2099-01-01T00:00:00Z", "native_resolution": .null, "state": "pending",
            "actionable": true, "delivery_state": "not_reserved"]
        let task: J = ["id": "t", "project_id": "p", "active_attempt": ["id": "x"], "version": 1]
        var state: J = ["projects": [["id": "p", "repository_path": "/work"]], "tasks": [task], "revision": "7",
            "incarnation": .string(identity.incarnation), "active_sessions": [session], "permission_requests": [row]]
        let saved = try SavedMutation(identity: identity, revision: "7", projectID: "", taskID: "", request: command,
                                      title: "private", detail: "private", snapshot: state)
        let bytes = try JSONEncoder().encode(saved)
        let decoded = try SavedMutation.decodeJournal(bytes, key: identity.instanceKey)
        precondition(decoded == saved && decoded.request == nil && decoded.permissionInspection?.request == "a")
        let generation = Data("\"journalGeneration\":\(saved.journalGeneration)".utf8)
        guard let field = bytes.range(of: generation) else { preconditionFailure() }
        var floating = bytes
        floating.insert(contentsOf: ".0".utf8, at: field.upperBound)
        do {
            _ = try SavedMutation.decodeJournal(floating, key: identity.instanceKey)
            preconditionFailure()
        } catch DesktopError.storage {}
        var record = try JSONDecoder().decode(J.self, from: bytes).fields
        let legacy = try JSONEncoder().encode(record.filter { $0.key != "ticketReview" })
        guard try JSONDecoder().decode(SavedMutation.self, from: legacy).permissionInspection == nil else { preconditionFailure() }
        record["paneGeneration"] = "other"
        precondition((try? JSONDecoder().decode(SavedMutation.self, from: JSONEncoder().encode(record))) == nil)
        session["permission_coverage"]["pending_delivery_count"] = 201
        state["active_sessions"] = [session]
        precondition(PermissionCoverage(session: session, in: state)?.outstanding == .multiple)
        session["transcript_epoch"] = "new"
        state["active_sessions"] = [session]
        precondition(state.permissionOwner(row) == nil)
        let first: J = ["id": "a", "target": ["project_id": "p", "task_id": "t", "request_id": "a"]]
        let second: J = ["id": "b", "target": ["project_id": "p", "task_id": "t", "request_id": "b"]]
        state["attention"] = [first, second]
        let index = WorkspaceIndex(state)
        precondition(index.attentionCounts["p"] == 2)
        let marker = AwayMarker(index.tickets, date: Date())
        state["attention"] = [second, first]
        precondition(marker.changes(WorkspaceIndex(state).tickets).isEmpty)
        state["attention"] = [second]
        precondition(marker.changes(WorkspaceIndex(state).tickets).count == 1)
    }

    private static func verifyReleaseHold() {
        let scope: J = ["project_id": "project", "task_id": "task", "attempt_id": "attempt", "task_version": 3]
        let key = J.string(desktopDigest("fixture"))
        let base = J.string(String(repeating: "a", count: 40)), head = J.string(String(repeating: "b", count: 40))
        let tree = J.string(String(repeating: "c", count: 40))
        let source: J = [
            "task_id": "task", "attempt_id": "attempt", "task_version": 3, "workspace_id": "workspace",
            "workspace_generation": key, "branch": .string("agentpane/task-" + String(desktopDigest("task").prefix(20))),
            "branch_generation": "generation", "base": base, "head": head, "round_id": "round", "snapshot_id": "snapshot",
            "candidate_hash": key, "accepted_snapshot_id": .null, "review": ["request_id": "review", "verdict": "request_changes"],
            "cleared": true, "prior_hold": "needs_input"
        ]
        let target: J = ["registration": key, "branch": "main", "local": base, "remote": .null]
        let point: J = ["source": source, "target": target, "method": "merge", "git_hash": key, "configuration_hash": key,
                        "selected_input_hash": .null, "checks": [], "combined_tree": tree]
        let comparison: J = ["target_changes": [], "task_changes": [], "affected_inputs": [],
                             "original": [["parent": base, "commit": head, "tree": tree, "changes": []]],
                             "combined": ["clean": ["tree": tree, "changes": []]]]
        let report: J = [
            "target": scope, "stage": "held", "reason": .null, "actions": [["action": "release_hold", "blocked": .null]],
            "live_blocked": .null, "active_operation_id": .null, "proposal_id": .string(UUID().uuidString.lowercased()),
            "approval_id": .null, "observed": .null, "checkpoint": point, "commands": [], "selected_input": .null,
            "comparison": comparison, "evidence": .null, "quote": .null, "changed_scope": true, "replay_options": [],
            "replacement": .null, "inspection": .null
        ]
        let offer: J = ["kind": "target_review", "authorization": key, "report": report, "receipt": .null]
        var view = offer
        let command = view.targetReviewCommand(["action": "release_hold"])
        precondition(view.matchesTargetReviewView(scope.targetReviewQuery()) && view.permitsTargetReview(command))
        precondition(view["report"].rejectedOnOriginalTarget)
        precondition(!view.targetReviewCommand(["action": "release_hold", "live": false]).validTargetReviewCommand)
        view["report"]["checkpoint"]["target"]["local"] = head
        precondition(!view.matchesTargetReviewView(scope.targetReviewQuery()))
        view["report"] = report
        view["report"]["checkpoint"]["selected_input_hash"] = key
        precondition(!view.matchesTargetReviewView(scope.targetReviewQuery()))
        view["report"] = report
        view["receipt"] = ["request": command, "state": "refused", "reason": "refresh_comparison"]
        precondition(view.matchesTargetReviewView(command) && !view.permitsTargetReview(command))
        view["receipt"] = ["request": command, "state": "applied", "reason": .null]
        precondition(!view.matchesTargetReviewView(command))
        view["report"]["actions"] = [["action": "release_hold", "blocked": "check_status"]]
        precondition(view.matchesTargetReviewView(command))
        view["report"]["actions"] = [["action": "hold", "blocked": .null]]
        precondition(view.matchesTargetReviewView(command))
        precondition(view.matchesTargetReviewView(scope.targetReviewQuery(lookup: command["operation_id"])))
        view["report"]["proposal_id"] = .string(UUID().uuidString.lowercased())
        precondition(!view.matchesAppliedTargetReview(command))

        let approved: J = ["request_id": "review", "verdict": "approved"]
        for review in [approved, .null] {
            var current = offer
            current["report"]["checkpoint"]["source"]["review"] = review
            precondition(!current.matchesTargetReviewView(scope.targetReviewQuery()))
            current["report"]["checkpoint"]["source"]["cleared"] = false
            if review == approved {
                current["report"]["checkpoint"]["source"]["prior_hold"] = .null
                current["report"]["changed_scope"] = false
            }
            let release = current.targetReviewCommand(["action": "release_hold"])
            precondition(current.matchesTargetReviewView(scope.targetReviewQuery()) && current.permitsTargetReview(release))
            precondition(!current["report"].rejectedOnOriginalTarget)
            current["report"]["actions"] = [["action": "hold", "blocked": .null]]
            precondition(!current.permitsTargetReview(release))
            if review == approved { current["report"]["stage"] = "idle" }
            current["receipt"] = ["request": release, "state": "applied", "reason": .null]
            precondition(current.matchesTargetReviewView(release))
            precondition(current.matchesTargetReviewView(scope.targetReviewQuery(lookup: release["operation_id"])))
            precondition(!current.matchesTargetReviewView(scope.targetReviewQuery(lookup: release["proposal_id"])))
            precondition(current.matchesAppliedTargetReview(release))
        }
    }

    private static func verifyEpisodes(_ pending: BackgroundAttention, first: BackgroundAttention.Delivery,
                                       current: BackgroundControl.Attention, nextBoot: String) throws {
        let secondKey = "v1:" + String(repeating: "b", count: 64)
        let second = BackgroundControl.Attention.Entry(attention_id: "second", category: "decision",
                                                       episode_key: secondKey, target: ["kind": "diagnostics"])
        let pair = BackgroundControl.Attention(instance_key: current.instance_key, incarnation: current.incarnation,
                                               revision: current.revision, count: 2, state: "complete",
                                               entries: current.entries + [second])
        var active = pending
        precondition(active.consume(pair, enabled: true) == .unchanged)
        var stalled = pending
        guard case .deliver(let later) = stalled.consume(pair, enabled: true, now: first.updated.addingTimeInterval(30)),
              later.episode == secondKey, !stalled.complete(first, accepted: true),
              stalled.complete(later, accepted: true) else { preconditionFailure() }
        precondition(stalled.consume(pair, enabled: true) == .unchanged)
        precondition(active.ledger.entries[secondKey] == nil)
        precondition(active.complete(first, accepted: true))
        precondition(active.ledger.entries[first.episode]?.state == .accepted)
        try verifyHistory(active, current: current)
        verifyGap(active, pair: pair, secondKey: secondKey)

        guard case .deliver(let attempt) = active.consume(pair, enabled: true),
              attempt.episode == secondKey, attempt.attempts == 1 else { preconditionFailure() }
        precondition(active.complete(attempt, accepted: false))
        precondition(active.ledger.entries[secondKey]?.state == .failed)
        guard case .deliver(let retry) = active.consume(pair, enabled: true),
              retry.requestID == attempt.requestID, retry.attempts == 2 else { preconditionFailure() }
        precondition(!active.complete(attempt, accepted: true))
        precondition(active.complete(retry, accepted: false))
        precondition(active.ledger.entries[secondKey]?.state == .failed && active.ledger.entries[secondKey]?.attempts == 2)
        precondition(active.consume(pair, enabled: true) == .unchanged)

        // Restart with the first attempt saved and its outcome unknown.
        var restored = BackgroundAttention(ledger: pending.ledger)
        precondition(restored.consume(current, enabled: true) == .save)
        precondition(restored.consume(pair, enabled: true) == .unchanged)
        restored.reconcile([])
        precondition(restored.consume(current, enabled: true) == .unchanged)
        precondition(restored.ledger.entries[first.episode] == first)
        guard case .deliver(let delayed) = restored.consume(pair, enabled: true),
              delayed.episode == secondKey else { preconditionFailure() }
        precondition(restored.observe(boot: nextBoot))
        precondition(!restored.complete(delayed, accepted: true))
        precondition(restored.ledger.entries[secondKey] == delayed)
        precondition(!restored.accept(boot: current.incarnation, revision: "9"))
        precondition(restored.accept(boot: nextBoot, revision: "1"))
    }

    private static func verifyHistory(_ afterFirst: BackgroundAttention, current: BackgroundControl.Attention) throws {
        var alerts = afterFirst
        let now = Date()
        func episode(_ index: Int) -> String { String(format: "v1:%064x", UInt32(index)) }
        func snapshot(_ index: Int) -> BackgroundControl.Attention {
            let entry = BackgroundControl.Attention.Entry(attention_id: "item-\(index)", category: "decision",
                                                          episode_key: episode(index), target: ["kind": "diagnostics"])
            return BackgroundControl.Attention(instance_key: current.instance_key, incarnation: current.incarnation,
                                                revision: current.revision, count: 2, state: "complete",
                                                entries: [entry] + current.entries)
        }

        for index in 1...1024 {
            let next = snapshot(index)
            guard case .deliver(let attempt) = alerts.consume(next, enabled: true, now: now),
                  attempt.episode == next.entries.first?.episode_key,
                  attempt.attempts == 1 else { preconditionFailure() }
            precondition(alerts.ledger.entries.count == min(512, index + 1))
            if index == 511 {
                // Restart with a full ledger before the last attempt's callback.
                let data = try JSONEncoder().encode(alerts.ledger)
                let saved = try JSONDecoder().decode(BackgroundAttention.Ledger.self, from: data)
                alerts = BackgroundAttention(ledger: saved)
                precondition(alerts.consume(next, enabled: true) == .save)
                precondition(alerts.consume(snapshot(index + 1), enabled: true) == .unchanged)
                precondition(alerts.ledger.entries.count == 512)
                alerts.reconcile([])
            } else {
                precondition(alerts.complete(attempt, accepted: true, now: now))
            }
            if index == 512 { precondition(alerts.ledger.entries[episode(1)] == nil) }
            precondition(alerts.consume(next, enabled: true) == .unchanged)
        }
        precondition(alerts.ledger.entries[episode(511)]?.state == .attempted)
        precondition(alerts.gap())
        let resumed = snapshot(1025)
        precondition(alerts.consume(resumed, enabled: true) == .save)
        precondition(alerts.ledger.entries[episode(1025)]?.state == .baseline)
        precondition(alerts.ledger.entries.count == 512 && !alerts.ledger.needsBaseline)
        precondition(alerts.consume(resumed, enabled: true) == .unchanged)
    }

    private static func verifyGap(_ afterFirst: BackgroundAttention, pair: BackgroundControl.Attention, secondKey: String) {
        var interrupted = afterFirst
        precondition(interrupted.gap())
        precondition(interrupted.consume(pair, enabled: true) == .save)
        precondition(interrupted.ledger.entries[secondKey]?.state == .baseline)
        interrupted = afterFirst
        precondition(interrupted.accept(boot: pair.incarnation, revision: "8"))
        let unavailable = BackgroundControl.Attention(instance_key: pair.instance_key, incarnation: pair.incarnation,
                                                      revision: "0", count: 0, state: "unavailable", entries: [])
        precondition(interrupted.consume(unavailable, enabled: true) == .unavailable)
        precondition(interrupted.consume(pair, enabled: true) == .stale)
        precondition(!interrupted.ledger.needsBaseline)
        let recovered = BackgroundControl.Attention(instance_key: pair.instance_key, incarnation: pair.incarnation,
                                                    revision: "8", count: 2, state: "complete", entries: pair.entries)
        precondition(interrupted.consume(recovered, enabled: nil) == .unchanged)
        precondition(interrupted.ledger.entries[secondKey] == nil)
        guard case .deliver(let attempt) = interrupted.consume(recovered, enabled: true),
              attempt.episode == secondKey, interrupted.complete(attempt, accepted: true) else { preconditionFailure() }
        precondition(interrupted.consume(recovered, enabled: true) == .unchanged)
        precondition(!interrupted.ledger.needsBaseline)
    }
}
