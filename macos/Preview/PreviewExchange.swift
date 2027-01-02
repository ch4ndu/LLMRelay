import Foundation

@MainActor
final class PreviewExchange {
    enum Refusal: LocalizedError {
        case workflow(PreviewTaskDetails.PlanAdmission)
        case mobile, probe, missingRoute

        var errorDescription: String? {
            switch self {
            case .workflow(let decision): return decision.rawValue
            case .mobile, .probe: return "Preview only. No request was sent."
            case .missingRoute: return "This request has no Preview data."
            }
        }
    }

    private let snapshot: PreviewSnapshot
    private let chat: PreviewChat
    private weak var owner: DesktopModel?
    private var issued = false
    private var generation: UUID?
    private(set) var missingRoute = false

    init(snapshot: PreviewSnapshot) throws {
        self.snapshot = snapshot
        chat = try PreviewChat(snapshot: snapshot)
    }

    func client(for model: DesktopModel) throws -> NativeClient {
        guard !issued else { throw DesktopError.stale }
        issued = true
        owner = model
        return NativeClient(identity: snapshot.identity) { input, timeout in
            try await self.exchange(input, timeout: timeout)
        }
    }

    func retire() {
        issued = true
        owner = nil
    }

    func invalidate() async {
        retire()
        await chat.invalidate()
    }

    private func check(_ model: DesktopModel) throws {
        try Task.checkCancellation()
        guard owner === model else { throw CancellationError() }
        guard model.identity == snapshot.identity else { throw DesktopError.changed }
        guard generation == model.generation else { throw DesktopError.stale }
    }

    private func details(_ model: DesktopModel) throws -> PreviewTaskDetails {
        let selection = model.binding
        let scope = ReportScope(identity: snapshot.identity, projectID: selection.project, taskID: selection.task)
        guard scope.isCurrent(model), current(selection.project, in: model),
              selection.target.isNull || (selection.target["task_id"].text == selection.task &&
                model.state.offers(selection.target, attentionID: selection.attentionID) &&
                model.state.resolves(selection.target)) else { throw DesktopError.stale }
        return try PreviewTaskDetails(snapshot: snapshot, scope: scope, task: model.task)
    }

    private func current(_ projectID: String, in model: DesktopModel) -> Bool {
        let project = snapshot.state.row("projects", projectID)
        return !model.readOnly && !project.isNull && model.binding.revision == snapshot.state["revision"].text &&
            model.state.row("projects", projectID) == project
    }

    // Detached comparisons and the Chat report picker name their own task, whatever the main window selects.
    private func details(_ model: DesktopModel, project: J, task: J) throws -> PreviewTaskDetails {
        let scope = ReportScope(identity: snapshot.identity, projectID: project.text, taskID: task.text)
        guard scope.isCurrent(model), current(project.text, in: model) else { throw DesktopError.stale }
        return try PreviewTaskDetails(snapshot: snapshot, scope: scope, task: model.state.row("tasks", scope.taskID))
    }

    private func reports(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard model.binding.page == .chat else { return try details(model).reports(request) }
        let body = request.body ?? .null
        guard model.chatTarget == snapshot.initialChat, body["project_id"] == snapshot.savedPlan["thread"]["project_id"]
        else { throw DesktopError.stale }
        return try details(model, project: body["project_id"], task: body["task_id"]).reports(request)
    }

    private func notes(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        let selection = model.binding, task = model.task
        guard selection.page == .automation || selection.page == .ledger, current(selection.project, in: model),
              model.project.id == selection.project, task.isNull || task == snapshot.state.row("tasks", selection.task)
        else { throw DesktopError.stale }
        if request.path == "/api/knowledge/read" {
            return try snapshot.notes.read(request, project: model.project, task: task)
        }
        return try snapshot.notes.preview(request, project: model.project, task: task)
    }

    private func chatReview(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard request.isRead, let query = request.body else { throw DesktopError.invalid }
        let selection = model.binding
        guard selection.page == .chat, current(selection.project, in: model),
              var review = snapshot.chatReviews.first(where: { $0.matches(query, "project_id", "project_version") }),
              review["project_id"].text == selection.project,
              query["checkout_id"].isNull || review["checkouts"].items.contains(where: { $0["id"] == query["checkout_id"] })
        else { throw DesktopError.stale }
        review["checkout_id"] = query["checkout_id"]
        return review
    }

    // Read access has its own envelope. The sample has no requests, so only the list can be read.
    private func applicationReads(_ input: Data, timeout: TimeInterval, for model: DesktopModel) throws -> J? {
        guard let envelope = try? JSONDecoder().decode(J.self, from: input), envelope["path"] == "/desktop/reads"
        else { return nil }
        guard input.count <= DesktopRequest.inputLimit, timeout == 15, envelope.fields.count == 4,
              envelope["method"] == "POST" else { throw DesktopError.invalid }
        guard envelope["incarnation"].text == snapshot.identity.incarnation else { throw DesktopError.changed }
        try check(model)
        guard envelope["body"] == ["kind": "list"] else { throw Refusal.probe }
        guard model.binding.page == .projects, current(model.binding.project, in: model) else { throw DesktopError.stale }
        return ["kind": "requests", "requests": []]
    }

    private func projectHead(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard request.path == "/api/project-inspection", request.kind == "head",
              let body = request.body, body.fields.count == 2 else { throw Refusal.probe }
        // String equality merges Unicode aliases, so require one match before comparing exact bytes.
        let matches = snapshot.state["projects"].items.filter { $0["repository_path"] == body["path"] }
        guard matches.count == 1, let project = matches.first, project.id == model.binding.project,
              project["repository_path"].text.hasPrefix("/Preview-Only/"),
              project["repository_path"].text.utf8.elementsEqual(body["path"].text.utf8) else { throw Refusal.probe }
        guard !model.readOnly, model.binding.revision == snapshot.state["revision"].text,
              model.project == project else { throw DesktopError.stale }
        return ["kind": "head", "path": project["repository_path"], "branch": .null, "commit": project["base_revision"],
                "identity": project["repository_identity"], "problem": .null]
    }

    private func compatibility(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard request.body == nil else { throw DesktopError.invalid }
        guard !model.readOnly, model.binding.page == .providers, model.providerTab == .overview,
              model.binding.revision == snapshot.state["revision"].text else { throw DesktopError.stale }
        return snapshot.compatibility
    }

    private func restartHistory(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        // The native validator fills in omitted nulls. Preview only serves the explicit first-page query.
        guard request.isRead, let scope = request.body, scope.fields.count == 8, scope["cursor"].isNull
        else { throw DesktopError.invalid }
        let state = snapshot.state, selection = model.binding
        guard !model.readOnly, selection.revision == state["revision"].text, scope["revision"] == state["revision"]
        else { throw DesktopError.stale }
        let projectID = scope["project_id"], taskID = scope["task_id"], sessionID = scope["session_id"]
        if !projectID.isNull {
            guard projectID.text == selection.project, !model.project.isNull,
                  model.project == state.row("projects", selection.project) else { throw DesktopError.stale }
        }
        if !taskID.isNull || !sessionID.isNull {
            let session = state.row("active_sessions", sessionID.text)
            let task = state.row("tasks", taskID.isNull ? session["task_id"].text : taskID.text)
            guard !task.isNull, task == model.state.row("tasks", task.id),
                  projectID.isNull || task["project_id"] == projectID else { throw DesktopError.stale }
            if !sessionID.isNull {
                guard session["task_id"] == task["id"], session["project_id"] == task["project_id"],
                      session == model.state.row("active_sessions", sessionID.text) else { throw DesktopError.stale }
            }
        }
        return ["instance_key": .string(snapshot.identity.instanceKey), "incarnation": .string(snapshot.identity.incarnation),
                "scope": scope, "cursor": .null, "next_cursor": .null, "rows": []]
    }

    private func sessionOutput(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard request.isRead, let body = request.body, let sequence = body["after_sequence"].number else { throw DesktopError.invalid }
        let session = snapshot.state.row("active_sessions", body["session_id"].text)
        guard !model.readOnly, !session.isNull, session == model.state.row("active_sessions", session.id),
              session["transcript_epoch"] == body["transcript_epoch"] else { throw DesktopError.stale }
        return ["result": try PreviewSnapshot.watchPage(epoch: body["transcript_epoch"], after: sequence)]
    }

    private func savedPlan(_ request: DesktopRequest, for model: DesktopModel) throws -> J {
        guard request.isRead, let body = request.body else { throw DesktopError.invalid }
        var saved = snapshot.savedPlan
        let thread = saved["thread"], projectID = thread["project_id"].text
        let target = snapshot.initialChat, selection = model.binding
        guard selection.page == .chat, selection.revision == snapshot.state["revision"].text,
              selection.project.isEmpty || selection.project == projectID, model.chatTarget == target,
              model.planClient?.identity == snapshot.identity, model.chatBlock() == nil,
              model.state.row("projects", projectID) == snapshot.state.row("projects", projectID),
              target.row(in: model.state).matches(target.row(in: snapshot.state), "id", "epoch", "version", "state",
                                                  "folder", "folder_unverified", "project_id"),
              saved.planLinksMatch(model.state) else { throw DesktopError.stale }
        let latest: J = ["thread": thread, "lookup": ["kind": "review"]]
        let exact: J = ["thread": thread, "lookup": ["kind": "review", "version": saved["head"]["version"]]]
        let end = target.row(in: model.state)["used_bytes"], captured = saved["context"]["output_end"]
        if body == ["thread": thread, "lookup": ["kind": "inputs", "request": body["lookup"]["request"]]] {
            return try planInputs(body["lookup"]["request"], saved: saved, output: end)
        }
        guard body == latest || body == exact else { throw Refusal.probe }
        if end != captured {
            saved["context"]["output_end"] = end
            saved["context"]["recording"] = "newer_output"
        }
        return saved
    }

    private func planInputs(_ request: J, saved: J, output: J) throws -> J {
        let plan = saved["review"]["plan"], head = saved["head"], comparing = request.fields["compare"] != nil
        guard request.matches(saved["project"], "project_version", "repository_digest"),
              !comparing || request["compare"] == head else { throw DesktopError.stale }
        func row(_ change: J, item: J, state: J) throws -> J {
            ["item_id": item, "path": change["path"], "source": change["source"], "state": state, "reason": "",
             "plan_bytes": try PreviewSnapshot.planBytes(change), "change": change]
        }
        let changes: [J], reports: [J]
        if comparing {
            changes = try plan["handoff"]["briefs"].items.flatMap { brief in
                try brief["changes"].items.map { try row($0, item: brief["item_id"], state: "unchanged") }
            }
            reports = saved["context"]["reports"].items
        } else {
            changes = try request["changes"].items.map { selected -> J in
                if let change = plan.planChanges.first(where: { $0.matches(selected, "path", "source") }) {
                    return try row(change, item: .null, state: "available")
                }
                return ["item_id": .null, "path": selected["path"], "source": selected["source"], "state": "not_unfinished",
                        "reason": "This file has no unfinished changes.", "plan_bytes": 0, "change": .null]
            }
            let documents = snapshot.savedReports
            reports = try request["reports"].items.map { pin -> J in
                for document in documents["documents"].items {
                    let report = PreviewSnapshot.planReport(document, task: documents["task_id"])
                    guard report["pin"] == pin else { continue }
                    if document["superseded"].flag {
                        return ["item_id": .null, "pin": pin, "state": "superseded", "plan_bytes": 0, "report": .null]
                    }
                    return ["item_id": .null, "pin": pin, "state": "current",
                            "plan_bytes": try PreviewSnapshot.planBytes(report), "report": report]
                }
                throw DesktopError.stale
            }
        }
        var source = plan["handoff"]["source"]
        source["output_end"] = output
        let inputs: J = ["compared": request["compare"], "source": source, "changes": .array(changes), "reports": .array(reports),
                         "limits": ["plan_bytes": .int(Int64(planByteLimit)), "changes": 8, "reports": 8]]
        return ["thread": saved["thread"], "project": saved["project"], "head": head, "review": .null,
                "items": [], "receipt": .null, "inputs": inputs]
    }

    func admit(_ intent: DesktopIntent, for model: DesktopModel) throws {
        try check(model)
        guard !model.readOnly, model.binding.revision == snapshot.state["revision"].text else {
            throw DesktopError.stale
        }
        switch intent {
        case .submit(let request):
            if request.kind == "approve_plan" {
                let decision = try details(model).planAdmission(request, selection: model.binding)
                throw Refusal.workflow(decision)
            }
            try request.validateMutation()
        case .probe(let request):
            guard request.isRead else { throw DesktopError.invalid }
            _ = try projectHead(request, for: model)
            return
        case .check(let saved), .stop(let saved), .recover(let saved), .remove(let saved):
            guard saved.identity == snapshot.identity, model.pending == saved else { throw DesktopError.stale }
        }
        throw Refusal.workflow(.decline)
    }

    private func decode(_ input: Data, timeout: TimeInterval) throws -> DesktopRequest {
        guard input.count <= DesktopRequest.inputLimit else { throw DesktopError.tooLarge }
        guard let box = try? JSONDecoder().decode(J.self, from: input), box.fields.count == 4,
              box.has("incarnation", "method", "path"), let body = box.fields["body"],
              box["method"] == (body.isNull ? "GET" : "POST") else { throw DesktopError.invalid }
        guard box["incarnation"].text == snapshot.identity.incarnation else { throw DesktopError.changed }
        // Both mobile clients call the byte exchange directly, with different encoders.
        if box["path"] == "/desktop/mobile" { throw Refusal.mobile }
        let request = DesktopRequest(path: box["path"].text, body: body.isNull ? nil : body)
        guard timeout == request.commandTimeout, try request.encoded(for: snapshot.identity) == input else {
            throw DesktopError.invalid
        }
        return request
    }

    private func exchange(_ input: Data, timeout: TimeInterval) async throws -> Data {
        try Task.checkCancellation()
        guard let model = owner else { throw CancellationError() }
        if let page = try applicationReads(input, timeout: timeout, for: model) { return try reply(page) }
        let request = try decode(input, timeout: timeout)
        // connect replaces the generation before issuing the first state read.
        if generation == nil {
            guard model.identity == snapshot.identity, request.path == "/api/state", request.body == nil else {
                throw DesktopError.stale
            }
            generation = model.generation
        }
        try check(model)
        let selection = model.binding
        let identity = snapshot.identity
        let page: J
        switch request.path {
        case "/api/state":
            page = try await chat.state(request, identity: identity)
        case "/api/chat/read", "/api/chat/terminal":
            guard selection.page == .chat, selection.revision == snapshot.state["revision"].text,
                  let target = model.chatTarget, model.chatClient?.identity == identity,
                  let body = request.body else { throw DesktopError.stale }
            let row = target.row(in: model.state)
            guard row.matches(target.row(in: snapshot.state), "id", "epoch", "version", "state", "folder", "project_id"),
                  selection.project.isEmpty || row["project_id"].text == selection.project else { throw DesktopError.stale }
            if request.path == "/api/chat/read" {
                page = try await chat.read(request, identity: identity, target: target)
            } else {
                guard body.validChatTerminal else { throw DesktopError.invalid }
                // Handback clears the local owner before sending its last sequenced frame.
                if request.kind != "detach" {
                    guard model.terminalOwner == body["binding"].text, !model.busy, model.confirmation == nil,
                          model.chatBlock(typing: true) == nil else { throw DesktopError.stale }
                }
                if request.kind == "attach", body["expected_attachment_revision"] != row["attachment_revision"] {
                    throw DesktopError.stale
                }
                page = try await chat.terminal(request, identity: identity, target: target)
                guard request.kind == "detach" || model.terminalOwner == body["binding"].text else {
                    throw DesktopError.stale
                }
            }
            guard model.binding == selection, model.chatTarget == target, model.chatClient?.identity == identity else {
                throw DesktopError.stale
            }
        case "/api/tasks/\(desktopSegment(selection.task))/content":
            page = try details(model).content(request)
        case "/api/tasks/\(desktopSegment(selection.task))/activity":
            page = try details(model).activity(request)
        case "/api/ledger/read", "/api/ledger/lessons":
            guard selection.page == .inbox, selection.queue == nil, model.ticketFilters.taskTab == .context
            else { throw DesktopError.stale }
            page = try details(model).context(request)
        case "/api/task-reports/read":
            page = try reports(request, for: model)
        case "/api/knowledge/read", "/api/knowledge/preview":
            page = try notes(request, for: model)
        case DesktopRequest.chatReviewPath:
            page = try chatReview(request, for: model)
        case DesktopRequest.nativeReviewPath:
            guard request.isRead, selection.page == .chat else { throw DesktopError.stale }
            page = PreviewSnapshot.nativeReview
        case "/api/workspace/rounds":
            page = try details(model).rounds(request)
        case "/api/snapshot-diff":
            let review = snapshot.review
            page = try details(model, project: review["project_id"], task: review["id"]).diff(request)
        case "/api/project-inspection":
            page = try projectHead(request, for: model)
        case "/api/compatibility":
            page = try compatibility(request, for: model)
        case "/api/history/restarts":
            page = try restartHistory(request, for: model)
        case "/api/restart/receipt":
            guard request.isRead else { throw DesktopError.invalid }
            throw Refusal.probe
        case "/api/chat-plan/status":
            page = try savedPlan(request, for: model)
        case "/api/providers/agy/installation", "/api/providers/agy/models", "/api/delivery/preview", "/api/permission-coverage":
            throw Refusal.probe
        case "/api/operation" where request.kind == "history_page":
            page = try sessionOutput(request, for: model)
        case "/api/operation" where request.kind == "provider_validation_preview" || request.kind == "provider_validation_inspect":
            throw Refusal.probe
        case "/api/operation" where !request.isRead:
            try request.validateMutation()
            throw Refusal.workflow(.decline)
        case "/api/command", "/api/chat/command", "/api/delivery/command",
             "/api/knowledge/command", "/api/ledger/correction", "/api/ledger/memory":
            try request.validateMutation()
            throw Refusal.workflow(.decline)
        default:
            if request.isCompatibilityChange { throw Refusal.workflow(.decline) }
            missingRoute = true
            throw Refusal.missingRoute
        }
        try check(model)
        guard selection.freshness == model.binding.freshness else { throw DesktopError.stale }
        return try reply(page)
    }

    private func reply(_ page: J) throws -> Data {
        let identity = snapshot.identity
        let response: J = ["instance_key": .string(identity.instanceKey), "incarnation": .string(identity.incarnation),
                           "status": 200, "body": page]
        let bytes = try JSONEncoder().encode(response)
        guard bytes.count <= NativeClient.responseLimit else { throw DesktopError.tooLarge }
        try Task.checkCancellation()
        return bytes
    }
}
