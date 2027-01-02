import Foundation
#if AGENTPANE_PREVIEW_FIXTURE
import Combine
#endif

@main
struct MacFixtures {
    @MainActor static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        do {
#if AGENTPANE_PREVIEW_FIXTURE
            guard arguments == ["preview"] else {
                FileHandle.standardError.write(Data("Usage: check-macos-fixtures preview\n".utf8))
                exit(2)
            }
            try await preview(PreviewBuild(bundle: .main))
#else
            if arguments == ["background"] {
                try await BackgroundFixture.run()
            } else if arguments == ["trip-roles"] {
                checkTripRoles()
            } else if arguments.count == 2, arguments[0] == "slack", !arguments[1].isEmpty {
                try await OfflineFixture.run(fixtureURL: URL(fileURLWithPath: arguments[1]))
            } else if arguments == ["queue"] {
                queue()
            } else if arguments == ["watch"] {
                try watch()
            } else if arguments == ["reads"] {
                try readDecisions()
            } else {
                let usage = "Usage: check-macos-fixtures background | trip-roles | slack <fixture.json> | queue | watch | reads\n"
                FileHandle.standardError.write(Data(usage.utf8))
                exit(2)
            }
#endif
        } catch {
            let message = "check-macos-fixtures: \(error.localizedDescription)\n"
            FileHandle.standardError.write(Data(message.utf8))
            exit(1)
        }
    }

#if AGENTPANE_PREVIEW_FIXTURE
    private enum Refusal: Equatable { case stale, invalid, unsupported, declined, probe, missing, cancelled }

    @MainActor
    private static func refuse<T>(_ expected: Refusal, line: UInt = #line,
                                  _ operation: @MainActor () async throws -> T) async throws {
        do {
            _ = try await operation()
            preconditionFailure("Preview unexpectedly succeeded at line \(line)")
        } catch DesktopError.stale where expected == .stale {}
        catch DesktopError.invalid where expected == .invalid {}
        catch DesktopError.unsupported where expected == .unsupported {}
        catch PreviewExchange.Refusal.workflow(.decline) where expected == .declined {}
        catch PreviewExchange.Refusal.probe where expected == .probe {}
        catch PreviewExchange.Refusal.missingRoute where expected == .missing {}
        catch is CancellationError where expected == .cancelled {}
    }

    @MainActor
    private static func preview(_ build: PreviewBuild) async throws {
        let seed = try PreviewSnapshot(routes: build.routes, origin: Date(), incarnation: UUID())
        let settings = PreviewSettings()
        let effects = try PreviewEffects(snapshot: seed, settings: settings, label: build.label)
        let journal = PreviewJournal(identity: seed.identity)
        let model = DesktopModel(preferences: effects.preferences, journal: journal, admission: effects.admit,
                                 makeWatchConnection: PreviewEffects.makeWatchConnection)
        guard case .bound(_, _, let bind) = effects.source else { throw DesktopError.invalid }
        let workspace = try bind(model)
        let observation = TargetObservation(digest: workspace.attention.target_observation)
        guard workspace.connect(model, force: true, observation: observation) else { throw DesktopError.stale }
        for await refreshing in model.$refreshing.values where !refreshing { break }
        guard let client = model.chatClient, client.identity == seed.identity, model.problem == nil,
              model.storageAvailable, model.formsAvailable else { throw DesktopError.unavailable }

        try await previewReview(seed, model, client)
        try await previewRestarts(seed, model, client)
        try await previewRefusals(seed, model, client, journal)
        try await previewChat(seed, model, client)
        try await previewRecovery(seed, model, workspace, observation)

        let preferences = effects.preferences
        let savedAppearance = preferences.appearance
        @MainActor func style(_ density: StudioDensity, dark: Bool) -> StudioStyle {
            StudioStyle(appearance: preferences.appearance, reading: preferences.reading, density: density,
                        dark: dark, increased: false, textScale: 1)
        }
        func textSizes(_ style: StudioStyle) -> [CGFloat] {
            [style.bodySize, style.textMetrics.secondarySize, style.textMetrics.titleSize, style.codeSize, style.codeLineHeight]
        }
        func spacing(_ style: StudioStyle) -> [CGFloat] {
            let metrics = style.metrics
            return [style.row, style.gap, style.inset, style.radius, metrics.navigationHeight, metrics.taskRowHeight,
                    metrics.terminalHeaderHeight, metrics.queueSidebarFraction,
                    metrics.queueSidebarBounds.lowerBound, metrics.queueSidebarBounds.upperBound]
        }
        let ordinarySizes: [StudioDensity: [CGFloat]] = [
            .comfortable: [15, 13, 26, 14, 23], .trim: [14, 12.5, 24, 13, 21],
            .compact: [13, 12, 22, 12.5, 19], .dense: [12.5, 11.5, 19, 12, 17]
        ]
        let trials: [(reading: StudioReading, sizes: [CGFloat])] = [
            (.folio13, [13, 12, 22, 12.5, 19]), (.folio15, [15, 13, 26, 14, 23])
        ]
        @MainActor func reopened() -> MacPreferences { MacPreferences(store: settings) { _, _ in nil } }
        precondition(preferences.reading == nil)
        settings.set("unknown", forKey: "workspaceReading")
        precondition(reopened().reading == nil)
        for density in StudioDensity.allCases {
            for dark in [false, true] {
                let ordinary = style(density, dark: dark)
                precondition(textSizes(ordinary) == ordinarySizes[density])
                precondition(ordinary.colors.canvas == savedAppearance.colors(dark: dark).canvas)
                for trial in trials {
                    preferences.select(reading: trial.reading)
                    precondition(reopened().reading == trial.reading)
                    let folio = style(density, dark: dark)
                    precondition(textSizes(folio) == trial.sizes && spacing(folio) == spacing(ordinary))
                    precondition(folio.colors.canvas == StudioColors.folio.canvas && folio.colors.canvas != ordinary.colors.canvas)
                }
                preferences.select(reading: nil)
                precondition(settings["workspaceReading"] == nil && reopened().reading == nil)
                let restored = style(density, dark: dark)
                precondition(textSizes(restored) == textSizes(ordinary) && restored.colors.canvas == ordinary.colors.canvas)
            }
        }
        precondition(preferences.appearance == savedAppearance && settings.studioAppearance == savedAppearance)
        precondition(settings["workspaceAppearance"] == nil && settings["workspaceSpacing"] == nil)

        // Exercise the session-owned part of Reset without creating windows.
        settings.set("temporary", forKey: "workspacePalette")
        precondition(settings.string(forKey: "workspacePalette") == "temporary")
        model.pollInterrupted()
        precondition(model.deferChatUntilRecovered())
        effects.retire()
        precondition(!model.deferChatUntilRecovered())
        precondition(!workspace.connect(model, force: true, observation: observation) && !model.refreshing)
        journal.invalidate()
        settings.invalidate()
        preferences.select(reading: .folio15)
        precondition(preferences.reading == nil && settings["workspaceReading"] == nil)
        precondition(model.identity == nil && !workspace.isCurrent(for: model))
        precondition(settings.string(forKey: "workspacePalette") == nil)
        try await refuse(.cancelled) { try await client.read("/api/state") }
        try await refuse(.cancelled) { try await client.applicationReads(.list) }
        await effects.invalidate()
        let fresh = try PreviewSnapshot(routes: build.routes, origin: Date(), incarnation: UUID())
        precondition(fresh.identity != seed.identity && fresh.chatOutput == seed.chatOutput)
        print("Preview fixture passed")
    }

    @MainActor
    private static func previewRestarts(_ seed: PreviewSnapshot, _ model: DesktopModel, _ client: NativeClient) async throws {
        let state = model.state, selection = model.binding
        let task = seed.review
        guard let session = state["active_sessions"].items.first(where: { $0["task_id"] == task["id"] }) else {
            throw DesktopError.invalid
        }
        let query: J = ["revision": state["revision"], "stream": "candidates", "all_projects": false,
                        "project_id": task["project_id"], "task_id": task["id"], "session_id": session["id"],
                        "search": "", "cursor": .null]
        var all = query
        all["all_projects"] = true
        all["project_id"] = .null
        for stream: J in ["candidates", "refusals"] {
            for var scope in [query, all] {
                scope["stream"] = stream
                var unfiltered = scope
                unfiltered["task_id"] = .null
                unfiltered["session_id"] = .null
                for page in [scope, unfiltered] {
                    let result = try await model.restartHistory(page)
                    let expected: J = ["instance_key": .string(seed.identity.instanceKey),
                                       "incarnation": .string(seed.identity.incarnation),
                                       "scope": page, "cursor": .null, "next_cursor": .null, "rows": []]
                    precondition(result == expected)
                }
                scope["task_id"] = seed.plan["id"]
                try await refuse(.stale) { try await model.restartHistory(scope) }
            }
        }
        var other = query
        other["session_id"] = .null
        other["task_id"] = seed.implementation["id"]
        try await refuse(.stale) { try await model.restartHistory(other) }
        for (field, value, reason): (String, J, Refusal) in [
            ("revision", "0", .stale), ("session_id", "no-session", .stale), ("cursor", "next", .invalid),
            ("limit", 40, .unsupported), ("stream", "current", .unsupported)
        ] {
            var changed = all
            changed[field] = value
            try await refuse(reason) { try await model.restartHistory(changed) }
        }
        let receipt: J = ["operation_id": "preview-absent-restart", "session_ids": [session["id"]],
                          "reviews": [["session_id": session["id"], "review_digest": .string(desktopDigest("no-restart"))]],
                          "cursor": .null]
        try await refuse(.probe) { try await client.read("/api/restart/receipt", body: receipt) }
        precondition(model.binding == selection && model.state == state && model.pending == nil && !model.busy)
    }

    @MainActor
    private static func previewReview(_ seed: PreviewSnapshot, _ model: DesktopModel, _ client: NativeClient) async throws {
        let task = seed.review, project = task["project_id"].text, revision = model.binding.revision
        model.openQueue(project: project)
        guard let row = model.queueRequests.first(where: {
            $0.taskID == task.id && $0.item["action"]["kind"] == "review_result"
        }) else { throw DesktopError.invalid }
        model.selectQueueEntry(row, revision: revision)
        guard let queued = DecisionContext(model, page: .inbox).queueReviewTarget(row) else { throw DesktopError.stale }
        model.openOverview(.inbox, revision: revision, project: project, task: task.id)
        let context = DecisionContext(model, page: .inbox)
        guard context.showsResultDecision, context.reviewingResult, context.exactSnapshot,
              let current = ChangeTarget(context), let scope = current.reviewScope,
              let evidence = EvidenceResult.current(context) else { throw DesktopError.invalid }
        precondition(queued.key == current.key && !current.inspectionOnly && model.reviewIssue(current) == nil)
        let publication = context.attempt["candidate_publication"]
        precondition(evidence.resultID == publication.id && evidence.snapshotID == publication["snapshot_id"].text)
        precondition(evidence.snapshotID != context.snapshot.id)
        precondition(evidence.revision == context.attempt["selected_checks_revision"].number)
        var changed = task
        changed["active_attempt"]["candidate_publication"]["snapshot_id"] = context.snapshot["id"]
        precondition(DesktopForm.Scope.review(identity: seed.identity, project: context.project, task: changed) != scope)
        changed = task
        changed["snapshots"] = .array(task["snapshots"].items.filter { $0.id != context.snapshot.id })
        precondition(DesktopForm.Scope.review(identity: seed.identity, project: context.project, task: changed) == nil)

        let reports = ReportScope(identity: seed.identity, projectID: project, taskID: task.id)
        let content = try await context.readReports()
        let page = try await reports.page(model, source: nil, cursor: nil)
        precondition(content["records"].items == seed.reportRecords && !seed.reportRecords.isEmpty)
        precondition(page.documents.map(\.superseded) == [false, true])
        guard let entry = page.documents.first, entry.saved else { throw DesktopError.invalid }
        let source = ReportSource(scope: reports, attemptID: entry.attemptID, kind: .report, id: entry.resultID)
        let selected = try await reports.page(model, source: source, cursor: nil)
        precondition(selected.documents == [entry])
        let document: J = ["kind": "document", "document_id": .string(entry.id), "sha256": .string(entry.sha256)]
        let reference: J = ["kind": "reference", "source_kind": "report", "source_id": .string(source.id),
                            "reference": .string(entry.path)]
        for var query in [document, reference] {
            query["attempt_id"] = .string(entry.attemptID)
            query["task_id"] = task["id"]
            query["project_id"] = task["project_id"]
            try await refuse(.unsupported) { try await client.read("/api/task-reports/read", body: query) }
        }

        let rounds = try await model.read("/api/workspace/rounds", body: task.roundsQuery)
        guard let first = ChangeTarget(rounds: rounds, index: 0, sincePrevious: false, task: task, model: model),
              let last = ChangeTarget(rounds: rounds, index: 1, sincePrevious: false, task: task, model: model),
              let delta = ChangeTarget(rounds: rounds, index: 1, sincePrevious: true, task: task, model: model),
              let previous = delta.roundComparison?.previous else { throw DesktopError.invalid }
        precondition([first, last, delta].allSatisfy { $0.inspectionOnly && $0.reviewScope == nil })
        precondition(Set([first.key, last.key, delta.key, current.key]).count == 4)
        let ranges: [(ChangeTarget, String?)] = [
            (first, nil), (last, nil), (delta, previous), (current, nil), (current, previous)
        ]
        for (target, prior) in ranges {
            let list = try await model.readChanges(target, previous: prior)
            let file = try await model.readChanges(target, index: 0, previous: prior)
            let baseline = prior.map(J.string) ?? model.state.workspacePlan(for: task)["reserved_base"]
            precondition(list["baseline"] == baseline && file["baseline"] == baseline)
            precondition(list["files"].items.first == file["file"] && file["file"]["path"] == "ServiceDay.kt")
            let cutoff = target.key == first.key ? "portTime.hour <= 3" : "portTime.hour < 3"
            precondition(file["content"]["after"].text.contains(cutoff))
        }
        try await refuse(.stale) { try await model.readChanges(current, previous: context.snapshot.id) }
        let second = try await model.readChanges(delta, index: 1, previous: previous)
        let assertion = #"assertEquals(today, day("03:00"))"#
        precondition(second["file"]["path"] == "ServiceDayTest.kt")
        precondition(second["content"]["before"].text.contains("02:59"))
        precondition(!second["content"]["before"].text.contains(assertion))
        precondition(second["content"]["after"].text.contains(assertion))
        guard let review = task["reviews"].items.first(where: { $0.id == "code-2" }) else { throw DesktopError.invalid }
        precondition(TaskReport.references(in: review["feedback"].text) == ["reviews/service-day.md"])

        model.openOverview(.board, revision: revision, project: project)
        guard let ticket = model.workspaceTickets.first(where: { $0.id == task.id }) else { throw DesktopError.stale }
        model.openBoardTicket(ticket, revision: revision)
        precondition(model.page == .board && model.refreshing)
        for await refreshing in model.$refreshing.values where !refreshing { break }
        precondition(model.problem == nil && model.page == .inbox && model.task == task && model.projectID == project)
        let board = DecisionContext(model, page: .inbox)
        precondition(ChangeTarget(board)?.key == current.key && ChangeTarget(board)?.reviewScope == scope)
        precondition(EvidenceResult.current(board)?.resultID == evidence.resultID)
        let activity = try await client.read("/api/tasks/\(desktopSegment(task.id))/activity")
        let ids = ["final-2", "code-2", "check-cutoff-2", "code-1", "check-cutoff-1"]
        precondition(activity["events"].items.map { $0["entity_id"].text } == ids && activity["next_cursor"].isNull)
        let query: J = ["project_id": task["project_id"], "task_id": task["id"], "query": " 03:00 "]
        try await refuse(.stale) { try await client.read("/api/ledger/read", body: query) }
        model.ticketFilters.taskTab = .context
        let ledger = try await client.read("/api/ledger/read", body: query)
        precondition(ledger["entries"].items.map(\.id) == ["finding-code-1"] && ledger["next"].isNull)
        let lessons = try await client.read("/api/ledger/lessons", body: [
            "project_id": task["project_id"], "task_id": task["id"], "view": "context"
        ])
        precondition(lessons["items"] == [] && lessons["next"].isNull)
        var cursor = query
        cursor["cursor"] = "unexpected"
        try await refuse(.invalid) { try await client.read("/api/ledger/read", body: cursor) }
        var range = query
        range["from_date"] = "not a date"
        try await refuse(.invalid) { try await client.read("/api/ledger/read", body: range) }
        let other = seed.implementation
        model.openOverview(.inbox, revision: revision, project: other["project_id"].text, task: other.id)
        model.ticketFilters.taskTab = .context
        try await refuse(.stale) { try await client.read("/api/ledger/read", body: query) }
        let quay = try await client.read("/api/ledger/read", body: [
            "project_id": other["project_id"], "task_id": .null, "query": ""
        ])
        precondition(quay["entries"] == [] && quay["project_id"] == other["project_id"])

        // Detached comparisons keep reading their own files after the main window moves on.
        let base = model.state.workspacePlan(for: task)["reserved_base"]
        for (target, prior) in [(first, nil), (current, nil), (current, previous)] as [(ChangeTarget, String?)] {
            let file = try await model.readChanges(target, index: 1, previous: prior)
            precondition(file["file"]["path"] == "ServiceDayTest.kt" && file["baseline"] == (prior.map(J.string) ?? base))
            precondition(file["content"]["after"].text.contains(assertion) == (target.key != first.key))
        }
        try await refuse(.stale) {
            try await model.readChanges(current, index: 1, previous: current.request["snapshot_id"].text)
        }
        var mismatched = current.request
        mismatched["snapshot_id"] = first.request["snapshot_id"]
        mismatched["index"] = 1
        try await refuse(.stale) { try await client.read("/api/snapshot-diff", body: mismatched) }
        precondition(model.taskID == other.id)

        model.openOverview(.automation, revision: revision, project: project, task: task.id)
        guard let summary = task["knowledge"]["manifests"].items.first else { throw DesktopError.invalid }
        func note(_ kind: J, attempt: J? = nil) -> J {
            var read: J = ["kind": kind, "manifest_id": summary["id"]]
            if kind != "manifest" {
                read["task_id"] = task["id"]
                read["attempt_id"] = attempt ?? summary["binding"]["attempt_id"]
            }
            return ["project_id": task["project_id"], "read": read]
        }
        let frozen = try await client.read("/api/knowledge/read", body: note("manifest"))
        let status = try await client.read("/api/knowledge/read", body: note("decision_status"))
        guard let facts = frozen["preview"]["items"].items.first?["decision"], let decision = status["items"].items.first
        else { throw DesktopError.invalid }
        precondition(frozen["preview"]["block_hash"] == summary["block_hash"])
        precondition(KnowledgeApprovalWindow(facts)?.state(at: Date()) == .current && decision["current"] == true)
        precondition(decision["expires_at"] == facts["expires_at"] && decision["delivery"] == "partial")
        try await refuse(.stale) {
            try await client.read("/api/knowledge/read", body: note("decision_status", attempt: "earlier-attempt"))
        }
        // The frozen request named an earlier version of this task.
        try await refuse(.stale) { try await client.read("/api/knowledge/preview", body: frozen["request"]) }
        model.openOverview(.automation, revision: revision, project: project, task: seed.plan.id)
        try await refuse(.stale) { try await client.read("/api/knowledge/read", body: note("manifest")) }

        func accessIssue(_ draft: J) -> String? {
            taskAccessIssue(providers: draft["role_settings"].items.map { $0["config"]["provider"].text })
        }
        precondition(accessIssue(seed.draft) == nil && seed.draft["task_access"]["state"] == "available")
        precondition(accessIssue(seed.defaultDraft) != nil && seed.defaultDraft["task_access"]["state"] == "unavailable")
        model.openOverview(.inbox, revision: revision, project: project, task: seed.plan.id)
        try await refuse(.stale) { try await reports.page(model, source: nil, cursor: nil) }
        print("Preview review and report metadata passed")
    }

    @MainActor
    private static func previewRefusals(_ seed: PreviewSnapshot, _ model: DesktopModel, _ client: NativeClient,
                                        _ journal: PreviewJournal) async throws {
        let baseline = model.state, revision = model.binding.revision
        let busy = model.$busy.sink { precondition(!$0, "Preview began a mutation") }
        let pending = model.$pending.sink { precondition($0 == nil, "Preview persisted a request") }
        defer { busy.cancel(); pending.cancel() }
        let plan = seed.plan, attempt = plan["active_attempt"]
        model.openQueue(project: plan["project_id"].text)
        guard let row = model.queueRequests.first(where: {
            $0.taskID == plan.id && $0.item["action"]["kind"] == "review_plan"
        }) else { throw DesktopError.invalid }
        model.selectQueueEntry(row, revision: revision)
        model.openQueueDecision(row.item, revision: revision)
        let context = DecisionContext(model)
        let action = context.decision["next_action"]
        precondition(context.current && context.targetMatches && context.task == plan && context.attentionID == row.item.id)
        precondition(action["operation"] == "approve_plan" && context.offered(action))
        for selection in baseline["trip_task_verification"].items {
            let check = baseline.row("trip_checks", selection["check_id"].text), command = selection["command"]
            precondition(check["category"].present && command["kind"] == "structured_argv")
            precondition(command["executable"].text.hasPrefix("/Preview-Only/") && !command["arguments"].items.isEmpty)
            precondition(command["cwd"].present && !command["cwd"].text.hasPrefix("/"))
            precondition(selection["authorization"]["action_state"] == "inactive")
            precondition(selection["authorization"]["authorized"] == false)
        }
        let approval: J = ["kind": "approve_plan", "task_id": plan["id"], "attempt_id": attempt["id"],
                           "expected_version": plan["version"], "plan_hash": attempt["plan_hash"],
                           "operation_id": .string(UUID().uuidString)]
        let selection = model.binding
        model.submit("/api/command", body: approval, confirm: "Approve plan", detail: "Approve this reviewed plan.",
                     onSuccess: { _ in preconditionFailure("Preview approved the plan") })
        precondition(model.confirmation?.title == "Approve plan")
        model.confirm()
        precondition(model.message == PreviewTaskDetails.PlanAdmission.decline.rawValue)
        precondition(model.confirmation == nil && model.binding == selection && model.task == plan)

        model.openProviders(.overview)
        let status = try await model.compatibility(CompatibilityUpdates.statusRequest)
        precondition(status == seed.compatibility && status["sequence"].isNull && status["automatic"] == false)
        let update = DesktopRequest(path: "/api/compatibility/refresh", body: [:])
        try await refuse(.declined) { try await model.compatibility(update) }
        let after = try await model.compatibility(CompatibilityUpdates.statusRequest)
        precondition(after == status)
        model.openProviders(.usage)
        try await refuse(.stale) { try await model.compatibility(CompatibilityUpdates.statusRequest) }

        try await refuse(.stale) { try await client.applicationReads(.list) }
        model.openOverview(.projects, revision: revision, project: plan["project_id"].text)
        guard case .requests(let requests) = try await client.applicationReads(.list), requests.isEmpty else {
            throw DesktopError.invalid
        }
        try await refuse(.probe) { try await client.applicationReads(.deny(request: "absent")) }

        // Challenge the independent byte exchange even for controls absent from this executable.
        let workflow: J = ["kind": "workflow", "command": [
            "kind": "set_project_workflow_default", "project_id": plan["project_id"], "expected_version": 0,
            "family": "trip", "operation_id": .string(UUID().uuidString)
        ]]
        for request in [DesktopRequest(path: "/api/command", body: approval), update,
                        DesktopRequest(path: "/api/operation", body: workflow)] {
            try request.validateMutation()
            let bytes = try request.encoded(for: client.identity)
            try await refuse(.declined) { try await client.exchange(bytes, request.commandTimeout) }
        }
        guard let session = baseline["active_sessions"].items.first else { throw DesktopError.invalid }
        let history: J = ["kind": "history_export_text", "session_id": session["id"],
                          "transcript_epoch": .string(session["transcript_epoch"].text)]
        let task = seed.review, active = task["active_attempt"]
        let patch: J = ["task_id": task["id"], "attempt_id": active["id"],
                        "snapshot_id": active["accepted_snapshot_id"], "candidate_hash": active["candidate_hash"]]
        var file = patch
        file["project_id"] = task["project_id"]
        file["index"] = 0
        for (path, query) in [("/api/accepted-patch", patch), ("/api/accepted-files", file), ("/api/operation", history)] {
            try await refuse(.missing) { try await client.read(path, body: query) }
        }
        let saved = try await journal.load(seed.identity.instanceKey, checkForms: true, finishTransitions: true)
        let forms = try await journal.loadForms(seed.identity.instanceKey)
        let state = try await client.read("/api/state")
        precondition(saved == nil && forms.isEmpty && model.state == baseline && state == baseline)
        print("Preview confirmation and export refusals passed")
    }

    @MainActor
    private static func previewRecovery(_ seed: PreviewSnapshot, _ model: DesktopModel, _ workspace: BoundWorkspace,
                                        _ observation: TargetObservation) async throws {
        let generation = model.generation, task = seed.review
        // Chat is already open with a conversation on the first pass.
        for page in [DesktopPage.chat, .board] {
            if model.page != page { model.navigate(page) }
            let conversation = model.chatTarget
            precondition(model.page == page && (page != .chat || conversation != nil))
            precondition(!model.deferChatUntilRecovered())
            model.pollInterrupted()
            model.showChats(project: "")
            precondition(model.page == page && model.awaitingServicePoll && model.deferChatUntilRecovered())
            guard workspace.connect(model, force: true, observation: observation) else { throw DesktopError.stale }
            // Choosing Chat again during the read must not start another.
            precondition(model.page == page && model.refreshing && !model.awaitingServicePoll)
            precondition(model.deferChatUntilRecovered())
            for await refreshing in model.$refreshing.values where !refreshing { break }
            precondition(model.page == .chat && model.chatTarget == conversation)
            precondition(model.generation == generation && model.chatClient?.identity == seed.identity)
        }
        model.openOverview(.inbox, revision: model.binding.revision, project: task["project_id"].text, task: task.id)
        precondition(model.page == .inbox && model.task == task)
        model.refresh()
        for await refreshing in model.$refreshing.values where !refreshing { break }
        precondition(model.page == .inbox && model.task == task)
    }

    @MainActor
    private static func previewChat(_ seed: PreviewSnapshot, _ model: DesktopModel, _ client: NativeClient) async throws {
        let target = seed.initialChat, row = target.row(in: seed.state)
        model.showChats(project: row["project_id"].text, target: target)
        precondition(model.chatTarget == target && model.chatBlock() == nil)
        let thread = row.planThread
        let plan = try await client.readPlan(thread, lookup: ["kind": "review"])
        let version = try await client.readPlan(thread, lookup: ["kind": "review", "version": 1])
        precondition(plan == seed.savedPlan && version == plan && plan.planLinksMatch(model.state))
        precondition(plan["project"]["eligible"].flag && plan["review"]["approval_id"].isNull && plan["receipt"].isNull)
        try await refuse(.probe) { try await client.readPlan(thread, lookup: ["kind": "review", "version": 2]) }
        guard let other = seed.state["chat"]["rows"].items.first(where: { $0.id != target.id && $0["state"] == "open" }) else {
            throw DesktopError.invalid
        }
        try await refuse(.probe) { try await client.readPlan(other.planThread, lookup: ["kind": "review"]) }

        let saved = plan["review"]["plan"], request = saved.planInputRequest()
        let inputs = try await client.readPlan(thread, lookup: ["kind": "inputs", "request": request])
        precondition(inputs["inputs"]["changes"].items.map { $0["change"] } == saved.planChanges)
        precondition(inputs["inputs"]["reports"].items.map { $0["report"] } == saved.planReports)
        var comparison = request
        comparison["changes"] = []
        comparison["reports"] = []
        comparison["compare"] = plan["head"]
        let compared = try await client.readPlan(thread, lookup: ["kind": "inputs", "request": comparison])
        precondition(saved.matchesPlanComparison(compared["inputs"]))
        comparison["compare"]["version"] = 2
        try await refuse(.stale) { try await client.readPlan(thread, lookup: ["kind": "inputs", "request": comparison]) }

        // The Chat report picker chooses its own task.
        precondition(model.taskID != seed.review.id)
        let reports = ReportScope(identity: seed.identity, projectID: seed.review["project_id"].text, taskID: seed.review.id)
        let page = try await reports.page(model, source: nil, cursor: nil)
        precondition(page.documents.map(\.superseded) == [false, true])
        let elsewhere = ReportScope(identity: seed.identity, projectID: seed.implementation["project_id"].text,
                                    taskID: seed.implementation.id)
        try await refuse(.stale) { try await elsewhere.page(model, source: nil, cursor: nil) }

        let review = model.chatWorkspace
        await review.check(model)
        precondition(review.reply(for: review.context(in: model))?.value["checkouts"].items.count == 2 && review.failure == nil)
        var missing = J.chatReviewQuery(project: model.project, checkout: .null)
        missing["checkout_id"] = .string(desktopDigest("missing checkout"))
        try await refuse(.stale) { try await client.read(DesktopRequest.chatReviewPath, body: missing) }

        var current = target
        @MainActor func read(_ cursor: Int64) async throws -> (bytes: Data, next: Int64, pending: Bool) {
            let body: J = ["chat_id": .string(current.id), "epoch": .string(current.epoch),
                           "cursor": .int(cursor), "mode": "live"]
            let page = try await client.read("/api/chat/read", body: body)
            guard let bytes = page.chatChunk(for: body), let next = page["next"].number,
                  next == cursor + Int64(bytes.count), !page["gap"].flag else { throw DesktopError.invalid }
            return (bytes, next, page["turn_pending"].flag)
        }
        let initial = try await read(0)
        precondition(initial.bytes == seed.chatOutput[target] && !initial.pending)
        var binding = UUID().uuidString.lowercased()
        func frame(_ kind: String, _ sequence: Int64) -> J {
            var frame = current.request(kind)
            frame["binding"] = .string(binding)
            frame["sequence"] = .int(sequence)
            return frame
        }
        @MainActor func connect(_ cursor: Int64) async throws {
            binding = UUID().uuidString.lowercased()
            var attach = frame("attach", 0)
            attach["expected_output"] = .int(cursor)
            attach["expected_attachment_revision"] = current.row(in: model.state)["attachment_revision"]
            try await refuse(.stale) { try await client.chatTerminal(attach) }
            // The key-window handoff itself stays in the signed walkthrough.
            model.terminalOwner = binding
            try await client.chatTerminal(attach)
        }
        func message(_ sequence: Int64, _ cursor: Int64, _ text: String = "Which pier?") -> J {
            var body = frame("message", sequence)
            body["expected_output"] = .int(cursor)
            body["data"] = .string(Data(text.utf8).base64EncodedString())
            return body
        }
        @MainActor func finish(_ start: Int64) async throws -> (String, Int64) {
            var reply = Data(), cursor = start
            for _ in 0..<128 {
                let chunk = try await read(cursor)
                precondition(chunk.next > cursor && chunk.bytes.count <= 64)
                precondition(String(data: chunk.bytes, encoding: .utf8) != nil)
                reply.append(chunk.bytes)
                cursor = chunk.next
                if !chunk.pending { break }
            }
            let end = try await read(cursor)
            precondition(!end.pending && end.next == cursor && end.bytes.isEmpty)
            return (String(decoding: reply, as: UTF8.self), cursor)
        }

        try await connect(initial.next)
        let attached = try await client.read("/api/state")
        precondition(target.row(in: attached)["attachment_revision"] == 1)
        try await refuse(.stale) { try await client.readPlan(thread, lookup: ["kind": "review"]) }
        // Neither a skipped sequence nor a stale cursor can be fixed by replaying on the same binding.
        for (sequence, offset) in [(Int64(2), initial.next), (1, initial.next - 1)] {
            try await refuse(.stale) { try await client.chatTerminal(message(sequence, offset)) }
            try await refuse(.stale) { try await client.chatTerminal(message(1, initial.next)) }
            model.terminalOwner = ""
            model.refresh()
            for await refreshing in model.$refreshing.values where !refreshing { break }
            let latest = target.row(in: model.state)
            precondition(latest["used_bytes"].number == initial.next)
            try await connect(initial.next)
        }
        var resize = frame("resize", 1)
        resize["columns"] = 46
        resize["rows"] = 18
        try await client.chatTerminal(resize)
        let short = "\r\nTry “North Pier · 00:15”. Keep the date on its own line.\r\n❯ "
        var cursor = initial.next
        for (index, prefix) in [short, "\r\nA passenger", "\r\nHere is a draft", "\r\nA bell", short].enumerated() {
            let send = message(Int64(index + 2), cursor)
            try await client.chatTerminal(send)
            try await refuse(.stale) { try await client.chatTerminal(send) }
            let (reply, next) = try await finish(cursor)
            precondition(prefix == short ? reply == short : reply.hasPrefix(prefix))
            precondition(!reply.contains("Which pier?") && reply.hasSuffix("\r\n❯ "))
            if index == 2 { precondition(reply.contains("val local =") && reply.contains("| Gate |")) }
            cursor = next
        }
        try await refuse(.stale) { try await read(initial.next) }
        model.terminalOwner = ""
        try await client.chatTerminal(frame("detach", 7))
        try await refuse(.stale) { try await client.chatTerminal(frame("detach", 8)) }

        current = ChatTarget(other)
        model.showChats(project: other["project_id"].text, target: current)
        precondition(model.chatTarget == current)
        let second = try await read(0)
        precondition(second.bytes == seed.chatOutput[current] && !second.pending)
        try await connect(second.next)
        try await client.chatTerminal(message(1, second.next, "乗り場はどこ？"))
        model.terminalOwner = ""
        try await client.chatTerminal(frame("detach", 2))
        model.showChats(project: row["project_id"].text, target: target)
        try await refuse(.stale) { try await read(second.next) }
        model.showChats(project: other["project_id"].text, target: current)
        let (reply, _) = try await finish(second.next)
        precondition(reply == short)
        let final = try await client.read("/api/state")
        precondition(target.row(in: final)["used_bytes"].number == cursor && model.chatBlock() == nil)
        print("Preview saved plan and Chat playback passed")
    }
#else
    @MainActor
    private static func checkTripRoles() {
        let manager: J = ["provider": "codex", "model": "example", "effort": "high", "trip_profile_issue": .null]
        var worker = manager
        worker["effort"] = "medium"
        let cli: J = ["provider": "codex", "executable_version": "1.0", "ready": false,
                      "trip_unavailable_reason": "Explorer unavailable", "manager_terminal_supported": false,
                      "trip_task_access": false, "trip_requires_worktree": true]

        func check(_ profile: J, only selected: String, version: J = "1.0", ordinal: J = 0) -> J {
            var result = profile
            result["ordinal"] = ordinal
            result["plan"] = "unavailable"
            result["trip_roles"] = .array(RunRole.tripOrder.reversed().map { role -> J in
                let eligible = role == selected
                return ["role": .string(role), "executable_version": version,
                        "profile_version": eligible ? "fixture" : .null, "issue": eligible ? .null : "Choose another tool.",
                        "requires_worktree": .bool(role != "manager"), "task_access": .bool(eligible && role == "manager"),
                        "manager_terminal_supported": .bool(eligible && role == "manager")]
            })
            return result
        }

        let first = check(manager, only: "manager"), second = check(worker, only: "explorer", ordinal: 1)
        func matches(_ a: J, _ b: J) -> Bool {
            let preview: J = ["model_calls_required": 0, "checks": [a, b], "installations": [cli]]
            return matchesLocalPreview(preview, [TicketRole(manager).config, TicketRole(worker).config], trip: true)
        }
        precondition(matches(second, first))
        var swapped = first, other = second
        swapped["ordinal"] = 1
        precondition(!matches(swapped, second))
        other["ordinal"] = 0
        precondition(!matches(swapped, other))
        swapped["ordinal"] = "0"
        precondition(!matches(swapped, second))

        let opus: J = ["provider": "claude", "model": "claude-opus-5-6", "effort": "high"]
        var claude = cli
        claude["provider"] = "claude"
        claude["writer_unavailable_reason"] = "Writer unavailable"
        let observed = ProviderObservation(installation: claude, checks: [check(opus, only: "manager")], hash: "fixture")
        precondition(observed.claudeSuggestions(for: "manager").choices == [TicketRole(opus)])
        precondition(observed.claudeSuggestions(for: "explorer").issue == "Choose another tool.")
        precondition(observed.claudeSuggestions(for: "single_agent").issue == "Unavailable · Writer unavailable")

        var refused = observed.checks[0]
        refused["trip_roles"] = .array(refused["trip_roles"].items.map { row in
            guard row["role"] == "manager" else { return row }
            var manager = row
            manager["issue"] = "Sign in through Claude Code."
            manager["task_access"] = false
            return manager
        })
        let setup = ProviderInspections(), standalone = ProviderInspections()
        setup.record(ProviderObservation(installation: claude, checks: [refused], hash: "signed-out"))
        let editor = ClaudeModelLookup(setup: setup, standalone: standalone)
        precondition(editor.suggestions(for: "manager")?.issue == "Sign in through Claude Code.")
        editor.inspections.record(observed)
        let recovered = editor.suggestions(for: "manager")
        precondition(recovered?.choices == [TicketRole(opus)] && recovered?.issue == nil)
        standalone.record(observed)
        setup.invalidateChecks()
        precondition(editor.suggestions(for: "manager") == nil)
        let outside = ClaudeModelLookup(setup: nil, standalone: standalone)
        precondition(outside.suggestions(for: "manager")?.choices == [TicketRole(opus)])

        func inspect(_ checks: [J], tools: [J]? = nil) -> RuntimeInspection {
            RuntimeInspection(preview: ["checks": .array(checks), "installations": .array(tools ?? [cli])])
        }
        let mixed = inspect([second, first])
        checkFreshRetry(mixed, worker: TicketRole(worker).config)
        precondition(mixed.issue(manager, role: "manager") == nil)
        precondition(mixed.issue(manager, role: "manager", main: true) == retiredCheckoutNotice)
        precondition(mixed.issue(manager, role: "manager", fullAccess: true) == nil)
        precondition(mixed.issue(manager, role: "explorer") == "Choose another tool.")
        precondition(mixed.issue(worker, role: "explorer") == nil)
        precondition(mixed.issue(worker, role: "manager") != nil)
        precondition(mixed.issue(worker, role: "explorer", main: true) != nil)
        precondition(mixed.issue(worker, role: "explorer", fullAccess: true) != nil)
        precondition(mixed.issue(manager, role: "manager", expectedVersion: "2.0") != nil)
        var wrong = manager
        wrong["model"] = "other"
        precondition(mixed.issue(wrong, role: "manager") != nil)
        precondition(inspect([first]).issue(worker, role: "manager") != nil)

        var old = cli
        old["ready"] = true
        old["trip_unavailable_reason"] = .null
        old["trip_supported_versions"] = ["1.0"]
        old["manager_terminal_supported"] = true
        precondition(inspect([manager], tools: [old]).issue(manager, role: "manager") == nil)
        precondition(inspect([manager]).issue(manager, role: "manager") == "Explorer unavailable")
        precondition(inspect([first], tools: [old, old]).issue(manager, role: "manager") != nil)
        for checks in [[first, first], [first, worker], [manager, second]] {
            precondition(inspect(checks, tools: [old]).issue(manager, role: "manager") != nil)
        }
        let rows = first["trip_roles"].items
        var broken = first
        let remaining = Array(rows.dropFirst())
        for value in [J.null, .array(remaining), .array([rows[1]] + remaining)] {
            broken["trip_roles"] = value
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }
        let changes: [(String, J?)] = [("executable_version", "2.0"), ("profile_version", .null),
                                       ("task_access", 1), ("issue", " "), ("issue", nil),
                                       ("requires_worktree", nil), ("manager_terminal_supported", false)]
        guard let index = rows.firstIndex(where: { $0["role"] == "manager" }) else { preconditionFailure() }
        for (key, value) in changes {
            var changed = rows
            var fields = rows[index].fields
            fields[key] = value
            changed[index] = .object(fields)
            broken["trip_roles"] = .array(changed)
            precondition(inspect([broken], tools: [old]).issue(manager, role: "manager") != nil)
        }

        let agy: J = ["provider": "agy", "model": "example", "effort": "high"]
        func agyIssue(_ version: J, installed: J, signIn: J) -> String? {
            let status: J = ["state": "installed", "version": installed, "runtime": "unqualified", "sign_in": signIn]
            let preview: J = ["model_calls_required": 0, "checks": [first, check(agy, only: "explorer", version: version, ordinal: 1)],
                              "installations": [["provider": "agy", "executable_version": version, "ready": false], cli]]
            precondition(matchesLocalPreview(preview, [TicketRole(manager).config, agy], trip: true))
            return RuntimeInspection(preview: preview, agyStatus: status).issue(agy, role: "explorer")
        }
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "cli_available") == nil)
        precondition(agyIssue("1.6.0", installed: "1.6.1", signIn: "cli_available") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "authentication_required") != nil)
        precondition(agyIssue("1.6.0", installed: "1.6.0", signIn: "unchecked") != nil)
        precondition(agyIssue("1.5.20", installed: "1.5.20", signIn: "cli_available") != nil)
        checkHoldRelease()
        print("TRIP role inspection checks passed")
    }

    private static func checkHoldRelease() {
        let hold: J = ["id": "hold", "task_id": "hidden", "task_version": 3, "attempt_id": "discovery", "session_id": "session",
                       "role_generation_id": "generation", "transcript_epoch": "epoch"]
        let session: J = ["id": "session", "task_id": "hidden", "attempt_id": "discovery", "role_generation_id": "generation",
                          "transcript_epoch": "epoch", "generation": 1, "role": "manager", "provider": "codex",
                          "status": "exited", "process_group_quiescent": 1, "setup_operation_id": "setup",
                          "validation_cell": "trip_setup_discovery", "runtime_admission_id": .null,
                          "provider_failure_holds": [hold]]
        let setup: J = ["setup_operation_id": "setup", "project_id": "project", "fixture_project_id": "fixture",
                        "validation_task_id": "hidden", "discovery_attempt_id": "discovery", "probe_attempt_id": .null,
                        "state": "discovery", "runtime_admissions": [],
                        "sessions": [["id": "session", "attempt_id": "discovery", "role": "manager", "provider": "codex",
                                      "generation": 1, "status": "exited", "process_group_quiescent": true]]]
        let tasks: J = [["id": "isolated", "project_id": "project", "workspace_mode": "isolated_worktree"],
                        ["id": "original", "project_id": "project", "workspace_mode": "main_checkout"]]
        let release: J = ["kind": "release_provider_failure_hold", "task_id": "hidden", "attempt_id": "discovery",
                          "session_id": "session", "hold_id": "hold", "expected_task_version": 3]

        func blocked(_ command: J, session: J, setup: J) -> Bool {
            let state: J = ["projects": [["id": "project", "repository_path": "/offline",
                                          "trip": ["setup_operation_id": "setup", "active_config_revision_id": "config"]]],
                            "tasks": tasks, "active_sessions": [session], "trip_setups": [setup]]
            return DesktopRequest(path: "/api/command", body: command).blocksWorkspaceEffect(in: state)
        }
        func changed(_ row: J, _ key: String, _ value: J) -> J {
            var row = row
            row[key] = value
            return row
        }

        precondition(!blocked(release, session: session, setup: setup))
        for (key, value) in [("task_id", "unknown"), ("task_id", "original"), ("attempt_id", "other"), ("session_id", "other"),
                             ("hold_id", "other"), ("expected_task_version", 2)] as [(String, J)] {
            precondition(blocked(changed(release, key, value), session: session, setup: setup), "Accepted another \(key)")
        }
        for (key, value) in [("status", "running"), ("process_group_quiescent", 0), ("transcript_epoch", "later"),
                             ("role_generation_id", "other"), ("generation", 2), ("setup_operation_id", "other"),
                             ("setup_operation_id", .null), ("validation_cell", "trip_runtime_probe")] as [(String, J)] {
            precondition(blocked(release, session: changed(session, key, value), setup: setup), "Accepted session \(key)")
        }
        for (key, value) in [("setup_operation_id", "other"), ("validation_task_id", "other"), ("discovery_attempt_id", "other"),
                             ("state", "superseded"), ("sessions", [])] as [(String, J)] {
            precondition(blocked(release, session: session, setup: changed(setup, key, value)), "Accepted setup \(key)")
        }

        func runtimeBlocked(owner: J) -> Bool {
            let profile: J = ["provider": "codex", "model": "example", "effort": "high"]
            var probe = session, active = setup
            probe["validation_cell"] = "trip_runtime_probe"
            probe["runtime_admission_id"] = "admission"
            probe["launch"] = profile
            active["state"] = "activated"
            active["discovery_attempt_id"] = "earlier"
            active["runtime_admissions"] = [["id": "admission", "project_id": "project", "task_id": owner,
                                             "scope_hash": "scope", "authorized_at": "now",
                                             "probes": [["role": "manager", "session_id": "session", "attempt_id": "discovery",
                                                         "session_status": "exited", "profile": profile, "capability_key": "key",
                                                         "project_config_revision_id": "config",
                                                         "settings_revision": owner.isNull ? .null : 1]]]]
            return blocked(release, session: probe, setup: active)
        }
        precondition(!runtimeBlocked(owner: .null) && !runtimeBlocked(owner: "isolated"))
        precondition(runtimeBlocked(owner: "original") && runtimeBlocked(owner: "unknown"))

        let ordinary = changed(session, "setup_operation_id", .null)
        precondition(!blocked(changed(release, "task_id", "isolated"), session: changed(ordinary, "task_id", "isolated"), setup: setup))
        precondition(blocked(changed(release, "task_id", "original"), session: changed(ordinary, "task_id", "original"), setup: setup))
        for task in ["hidden", "original"] as [J] {
            precondition(!blocked(["kind": "dismiss_native_prompt", "task_id": task, "session_id": "session"], session: session, setup: setup))
        }
        checkSetupResume(session: session, setup: setup, tasks: tasks)
    }

    private static func checkSetupResume(session: J, setup: J, tasks: J) {
        let resume: J = ["kind": "role_resume", "session_id": "session", "expected_epoch": "epoch", "prompt": "",
                         "operation_id": "team-resume-session-epoch"]
        let project: J = ["id": "project", "repository_path": "/offline",
                          "trip": ["readiness": "setup_in_progress", "setup_operation_id": "setup", "active_config_revision_id": .null]]
        let otherProject: J = ["id": "another", "repository_path": "/another",
                               "trip": ["readiness": "setup_in_progress", "setup_operation_id": "another-setup"]]
        var discovery: J = ["projects": [project, otherProject], "tasks": tasks]
        var stopped = session, member = setup["sessions"].items[0], paid = setup
        stopped["provider_failure_holds"] = []
        stopped["resume_count"] = 0
        stopped["has_newer_generation"] = 0
        member["launch_error"] = .null
        member["has_native_session"] = true
        member["resume_count"] = 0
        paid["sessions"] = [member]
        discovery["active_sessions"] = [stopped]
        discovery["trip_setups"] = [paid]

        func changed(_ state: J, _ collection: String, _ values: [String: J]) -> J {
            var state = state, row = state[collection].items[0]
            for (key, value) in values { row[key] = value }
            state[collection] = [row]
            return state
        }
        // The host projects session status and role in both places.
        func withSession(_ state: J, _ values: [String: J]) -> J {
            var members = state["trip_setups"].items[0]["sessions"].items
            for (key, value) in values where members[0].fields[key] != nil { members[0][key] = value }
            return changed(changed(state, "active_sessions", values), "trip_setups", ["sessions": .array(members)])
        }
        func request(_ body: J) -> DesktopRequest { DesktopRequest(path: "/api/operation", body: body) }
        func blocked(_ body: J, _ state: J) -> Bool { request(body).blocksWorkspaceEffect(in: state) }

        let probing = changed(withSession(discovery, ["attempt_id": "probe", "role": "explorer", "validation_cell": "trip_setup_probe"]),
                              "trip_setups", ["state": "probing", "probe_attempt_id": "probe"])
        precondition((try? request(resume).validateMutation()) != nil)
        for state in [discovery, probing] {
            precondition(!blocked(resume, state))
            precondition(!request(resume).blocksWorkspaceEffect(in: state, projectID: "project"))
            precondition(request(resume).blocksWorkspaceEffect(in: state, projectID: "another"), "Resumed for another project")
            for (key, value) in [("has_native_session", false), ("launch_error", "Launch failed"), ("resume_count", 1),
                                 ("process_group_quiescent", false), ("status", "running"), ("generation", 2)] as [(String, J)] {
                var member = state["trip_setups"].items[0]["sessions"].items[0]
                member[key] = value
                precondition(blocked(resume, changed(state, "trip_setups", ["sessions": [member]])), "Resumed with setup member \(key)")
            }
            for (key, value) in [("expected_epoch", "later"), ("expected_epoch", .null), ("session_id", "other"),
                                 ("prompt", "Continue")] as [(String, J)] {
                var other = resume
                other[key] = value
                precondition(blocked(other, state), "Accepted resume \(key)")
            }
            for (key, value) in [("status", "running"), ("process_group_quiescent", 0), ("resume_count", 1),
                                 ("has_newer_generation", 1), ("transcript_epoch", "later"), ("attempt_id", "other"),
                                 ("role", "final_verifier"), ("validation_cell", "trip_runtime_probe"),
                                 ("task_id", "unknown"), ("setup_operation_id", "other"), ("setup_operation_id", .null)] as [(String, J)] {
                precondition(blocked(resume, withSession(state, [key: value])), "Resumed with session \(key)")
            }
            precondition(blocked(resume, changed(state, "active_sessions", ["generation": 2])))
            for (key, value) in [("project_id", "other"), ("setup_operation_id", "other"), ("validation_task_id", "other"),
                                 ("state", "superseded"), ("state", "activated"), ("sessions", [])] as [(String, J)] {
                precondition(blocked(resume, changed(state, "trip_setups", [key: value])), "Resumed with setup \(key)")
            }
            precondition(blocked(["kind": "restart_resume", "session_ids": ["session"]], state))
        }
        precondition(blocked(resume, changed(discovery, "trip_setups", ["state": "probing", "probe_attempt_id": "probe"])))
        precondition(blocked(resume, changed(probing, "trip_setups", ["state": "discovery"])))

        var replaced = changed(discovery, "trip_setups", ["state": "activated"])
        replaced["projects"] = [["id": "project", "repository_path": "/offline",
                                 "trip": ["readiness": "ready", "setup_operation_id": "draft"]]]
        replaced["trip_setups"] = [replaced["trip_setups"].items[0],
                                   ["setup_operation_id": "draft", "project_id": "project", "state": "discovery",
                                    "supersedes_setup_operation_id": "setup"]]
        precondition(replaced.matchesTripSetup("setup", for: replaced["projects"].items[0]) && blocked(resume, replaced))

        let applied = withSession(discovery, ["status": "running", "process_group_quiescent": 0, "resume_count": 1])
        precondition(blocked(resume, applied) && request(resume).workspaceResendNotice(in: applied).contains("Check the setup session"))

        for (task, refused) in [("isolated", false), ("original", true)] as [(J, Bool)] {
            let ordinary = changed(discovery, "active_sessions", ["setup_operation_id": .null, "task_id": task])
            precondition(blocked(resume, ordinary) == refused)
            if refused { precondition(request(resume).workspaceResendNotice(in: changed(ordinary, "trip_setups", ["sessions": []])) == retiredCheckoutNotice) }
        }
    }

    private static func checkFreshRetry(_ inspection: RuntimeInspection, worker: J) {
        var session: J = ["role": "explorer", "provider": worker["provider"], "launch": worker]
        session["launch"]["role"] = "explorer"
        var task: J = ["workspace_mode": "isolated_worktree", "task_access": .null]
        guard let ordinary = TripSessionProbe(retrying: session, task: task) else { preconditionFailure() }
        precondition(ordinary.issue(in: inspection) == nil)
        task["task_access"] = ["state": "active", "grant_id": "fixture"]
        let granted = TripSessionProbe(retrying: session, task: task)
        precondition(granted?.issue(in: inspection)?.contains("usual prompts") == true)
        task["task_access"]["state"] = "blocked"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
        task["task_access"] = .null
        var original = task
        original["workspace_mode"] = "main_checkout"
        original["workflow"] = ["family": "trip", "workspace_mode": "main_checkout"]
        precondition(TripSessionProbe(retrying: session, task: original) == nil)
        guard let matching = TripSessionProbe(retrying: session, task: task) else { preconditionFailure() }
        precondition(matching.issue(in: inspection) == nil)
        session["launch"]["role"] = "manager"
        precondition(TripSessionProbe(retrying: session, task: task) == nil)
    }

    @MainActor
    private static func watch() throws {
        let root = "/offline-watch"
        let identity = DesktopIdentity(instanceKey: desktopDigest(root), incarnation: UUID().uuidString)
        let session: J = [
            "id": .string(UUID().uuidString), "role_generation_id": .string(UUID().uuidString),
            "transcript_epoch": .string(UUID().uuidString), "task_id": "task", "attempt_id": "run",
            "status": "running", "generation_status": "running", "has_newer_generation": false,
            "terminal_input_supported": true, "capture_state": "capturing", "provider": "claude", "role": "plan_reviewer",
            "launch": ["cwd": .string(root), "provider": "claude", "role": "plan_reviewer"],
            "process_identity": ["pid": 42, "process_group_id": 42, "native_start_marker": "fixture", "observed_started_at": "now"]
        ]
        @MainActor func permitted(_ changes: [String: J] = [:], requests: [J] = []) -> Bool {
            var row = session
            for (field, value) in changes { row[field] = value }
            let state: J = ["active_sessions": [row], "permission_requests": .array(requests)]
            let agent = AgentSession(session: row,
                                     task: ["id": "task", "project_id": "p", "version": 1, "active_attempt": ["id": "run"]],
                                     setup: .null, project: ["id": "p", "repository_path": .string(root)], currentSetup: false)
            return agent.permitsWatchInput(in: state, identity: identity, store: .standard)
        }
        let request: J = ["session_id": session["id"], "task_id": "task", "attempt_id": "run",
                          "role_generation_id": session["role_generation_id"], "actionable": true]
        precondition(permitted() && !permitted(requests: [request]))
        precondition(!permitted(["capture_state": "failed"]))
        precondition(!permitted(["native_prompt": ["dismissal": ["transcript_epoch": "old"]]]))
        precondition(!permitted(["generation_status": "launch_reserved"]))

        guard let run = WatchBinding(identity: identity, directory: root, session: session) else { preconditionFailure() }
        let view = WatchOutput.View(run: run, client: UUID(), display: UUID())
        // A confirmation belongs to one run and its exact visible attachment.
        var nextSession = session
        nextSession["transcript_epoch"] = .string(UUID().uuidString)
        guard let nextRun = WatchBinding(identity: identity, directory: root, session: nextSession) else { preconditionFailure() }
        precondition(view != WatchOutput.View(run: nextRun, client: view.client, display: view.display))
        precondition(view != WatchOutput.View(run: run, client: UUID(), display: view.display))
        precondition(view != WatchOutput.View(run: run, client: view.client, display: UUID()))
        var choice = PermissionSelection()
        precondition(choice.follow(["first"], previous: []))
        choice.expanded = false
        precondition(!choice.follow(["second", "first"], previous: ["first"]))
        precondition(choice.requestID == "first" && !choice.expanded)

        var display = WatchOutput.Presentation(view)
        var input = WatchOutput.InputQueue()
        func frame(_ n: Int64, _ value: String, gap: Bool = false) -> J {
            ["epoch": .string(run.epoch), "sequence": .int(n), "gap": .bool(gap),
             "captured_at": "2026-12-29T00:00:00Z", "encoding": gap ? "utf8" : "base64",
             "data": .string(gap ? value : Data(value.utf8).base64EncodedString())]
        }
        func page(_ next: Int64, _ frames: [J] = [], more: Bool = false) -> J {
            ["next_epoch": .string(run.epoch), "next_sequence": .int(next), "frames": .array(frames), "has_more": .bool(more)]
        }
        @MainActor @discardableResult
        func poll(_ page: J) throws -> WatchOutput.Update {
            let id = try display.beginPoll()
            return try display.receive(page, for: id)
        }
        @MainActor func decide(_ action: WatchOutput.Action) -> WatchOutput.Decision {
            display.decide(action, in: display.view, visible: true, owner: action != .take, focused: true, permitted: true)
        }
        @MainActor func rendered() -> String {
            var text = ""
            display.output.screen.render(cursor: false) { value, _ in text += value }
            return text
        }
        @MainActor func reject(_ page: J) throws {
            let cursor = display.output.sequence, before = rendered()
            do {
                try poll(page)
                preconditionFailure("Invalid Watch page accepted")
            } catch DesktopError.invalid {}
            precondition(!display.current && display.output.sequence == cursor && rendered() == before)
        }
        @MainActor func rejectStale(_ page: J, for id: UUID) throws {
            precondition(!display.awaiting(id) && !display.current)
            do {
                _ = try display.receive(page, for: id)
                preconditionFailure("Stale poll accepted")
            } catch DesktopError.stale {}
            precondition(!display.current && display.pendingDraw == nil && decide(.typing) == .deny)
        }

        precondition(decide(.take) == .deny && decide(.typing) == .deny)
        try poll(page(0))
        precondition(display.pendingDraw == nil && decide(.take) == .deny)
        try poll(page(1, [frame(1, "ready")]))
        precondition(decide(.take) == .deny)
        display.didDraw(display.pendingDraw!, visible: true)
        precondition(decide(.take) == .allow)
        try poll(page(255, [frame(254, "earlier loss", gap: true), frame(255, "prompt")], more: true))
        let backlog = display.pendingDraw!
        display.didDraw(backlog, visible: true, warningPainted: true)
        precondition(decide(.take) == .deny)
        try poll(page(255))
        let ready = display.pendingDraw!
        display.didDraw(ready, visible: false, warningPainted: true)
        display.didDraw(backlog, visible: true, warningPainted: true)
        precondition(decide(.take) == .deny)
        display.didDraw(ready, visible: true, warningPainted: true)
        precondition(decide(.take) == .allow && rendered() == "prompt")
        precondition(display.decide(.typing, in: view, visible: false, owner: true, focused: true, permitted: true) == .deny)
        precondition(display.decide(.paste, in: view, visible: true, owner: true, focused: false, permitted: true) == .deny)
        precondition(display.decide(.take, in: view, visible: true, owner: false, focused: false, permitted: false) == .deny)
        let echo = try display.beginPoll()
        precondition(decide(.typing) == .hold && decide(.paste) == .hold)
        precondition(input.append("a", action: .typing, screen: display.output.screen))
        precondition(input.next(in: display, decide: decide) == nil)
        let update = try display.receive(page(256, [frame(256, " echo")]), for: echo)
        precondition(update.recheckHeldInput && rendered() == "prompt echo")
        input.schedulePoll()
        precondition(input.append("b", action: .paste, screen: display.output.screen))
        precondition(input.ready(pollDue: true))
        let first = input.next(in: display, decide: decide)!
        precondition(first == ["kind": "attachment_send_input", "data_base64": "YQ=="])
        precondition(input.next(in: display, decide: decide) == nil && input.queued == 1)
        try input.confirm(["written": 1])
        precondition(!input.ready(pollDue: true))
        try poll(page(256))
        precondition(input.next(in: display, decide: decide)?["data_base64"] == "Yg==")
        try input.confirm(["written": 1])

        let loss = page(256, [frame(256, "torn", gap: true)])
        let lost = try display.beginPoll()
        display.bind(view)
        try rejectStale(loss, for: lost)
        precondition(display.output.sequence == 256 && rendered() == "prompt echo")
        try poll(loss)
        let warning = display.pendingDraw!
        let pending = try poll(loss)
        precondition(!pending.redraw && display.pendingDraw == warning && rendered().isEmpty)
        display.didDraw(warning, visible: true)
        precondition(display.pendingDraw == warning)
        display.didDraw(warning, visible: true, warningPainted: true)
        for _ in 0..<2 {
            let repeatLoss = try poll(loss)
            precondition(!repeatLoss.redraw && display.pendingDraw == nil && display.output.sequence == 256)
            precondition(decide(.typing) == .deny && decide(.handBack) == .allow)
        }
        var other = frame(256, "torn", gap: true)
        other["captured_at"] = "2026-12-29T00:00:01Z"
        try poll(page(256, [other]))
        let previous = display.pendingDraw!
        display.bind(.init(run: run, client: view.client, display: UUID()))
        try poll(page(256, [other]))
        display.didDraw(previous, visible: true, warningPainted: true)
        precondition(display.pendingDraw != nil && display.pendingDraw != previous)
        other["epoch"] = .string("transcript-recovery-" + UUID().uuidString)
        other["sequence"] = 1
        try poll(page(257, [other, frame(257, "\u{1b}crecovered")]))
        let mixed = display.pendingDraw!
        precondition(display.output.hasGap && rendered() == "recovered" && decide(.typing) == .deny)
        try poll(page(257))
        display.didDraw(mixed, visible: true, warningPainted: true)
        precondition(decide(.typing) == .deny)
        display.didDraw(display.pendingDraw!, visible: true, warningPainted: true)
        precondition(decide(.typing) == .allow)
        let modePoll = try display.beginPoll()
        precondition(input.append("text", action: .paste, screen: display.output.screen))
        let mode = try display.receive(page(258, [frame(258, "\u{1b}[?2004h")]), for: modePoll)
        precondition(!mode.recheckHeldInput && input.next(in: display, decide: decide) == nil)
        input.discardPending()
        try reject(page(261, [frame(259, "partial"), frame(261, "skipped")]))

        let outstanding = try display.beginPoll()
        display.bind(.init(run: run, client: UUID(), display: view.display))
        try rejectStale(page(258), for: outstanding)
        precondition(display.output.sequence == 0 && rendered().isEmpty)
        var privatePage = page(0)
        privatePage["withheld_notice_id"] = "bad"
        try reject(privatePage)
        privatePage["withheld_notice_id"] = .string(UUID().uuidString)
        var contradictory = privatePage
        contradictory["frames"] = [frame(1, "unexpected")]
        try reject(contradictory)
        try poll(privatePage)
        let viewer = display.pendingDraw!
        display.didDraw(viewer, visible: true)
        display.didDraw(viewer, visible: false, warningPainted: true)
        precondition(decide(.take) == .deny && rendered().isEmpty)
        display.didDraw(viewer, visible: true, warningPainted: true)
        precondition(decide(.take) == .allow)
        display.bind(.init(run: run, client: UUID(), display: view.display))
        display.resize((127, 37))
        try reject(privatePage)
        privatePage["withheld_notice_id"] = .string(UUID().uuidString)
        try poll(privatePage)
        let owner = display.pendingDraw!
        display.didDraw(viewer, visible: true, warningPainted: true)
        let repeated = try poll(privatePage)
        precondition(!repeated.redraw && display.pendingDraw == owner && decide(.typing) == .deny)
        display.didDraw(owner, visible: true, warningPainted: true)
        precondition(input.append("x", action: .typing, screen: display.output.screen))
        let command = input.next(in: display, decide: decide)!
        precondition(command["withheld_notice_ack"] == privatePage["withheld_notice_id"])
        precondition(input.append("y", action: .typing, screen: display.output.screen))
        let held: J = ["ok": false, "result": ["written": 0], "error": "paused"]
        precondition(InputHeld.holdsInput(held, for: command))
        precondition(!InputHeld.holdsInput(held, for: ["kind": "attachment_transcript"]))
        precondition(!InputHeld.holdsInput(held, for: ["kind": "attachment_send_input", "data_base64": ""]))
        let malformed: [(String, J)] = [
            ("error", " "), ("result", .null), ("result", ["written": 1]), ("result", ["written": 0, "extra": false])
        ]
        for (field, value) in malformed {
            var refusal = held
            refusal[field] = value
            precondition(!InputHeld.holdsInput(refusal, for: command), "Accepted malformed \(field)")
        }
        display.inputHeld(&input)
        precondition(input.sending == 0 && input.queued == 0 && decide(.typing) == .deny)
        let refreshed = try poll(privatePage)
        precondition(!refreshed.redraw && decide(.typing) == .allow && input.next(in: display, decide: decide) == nil)
        display.resize((133, 41))
        precondition(decide(.typing) == .deny && decide(.handBack) == .allow)
        try reject(privatePage)
        privatePage["withheld_notice_id"] = .string(UUID().uuidString)
        try poll(privatePage)
        display.didDraw(display.pendingDraw!, visible: true, warningPainted: true)
        precondition(decide(.paste) == .allow)
        var retired = display
        let finalPoll = try retired.beginPoll()
        _ = try retired.receive(page(0), for: finalPoll)
        precondition(retired.withheldNotice == nil && !retired.current)
        precondition(input.append("xy", action: .paste, screen: display.output.screen))
        let resized = input.next(in: display, decide: decide)!
        precondition(resized["withheld_notice_ack"] == privatePage["withheld_notice_id"])
        precondition(input.append("z", action: .typing, screen: display.output.screen))
        do {
            try input.confirm(["written": 1])
            preconditionFailure("Partial write confirmed")
        } catch DesktopError.uncertain {}
        input.discardPending()
        precondition(input.queued == 0 && input.sending == 2 && input.next(in: display, decide: decide) == nil)
        print("Watch fixture passed")
    }

    private static func readDecisions() throws {
        let identity = DesktopIdentity(instanceKey: "local", incarnation: "one")
        let restarted = DesktopIdentity(instanceKey: "local", incarnation: "two")
        func row(_ state: String) throws -> ReadRequestRow {
            let value: J = ["request": "r", "label": "ABCD-1234", "state": .string(state),
                            "requested": ["tasks": false, "search": false, "export": false]]
            return try JSONDecoder().decode(ReadRequestRow.self, from: JSONEncoder().encode(value))
        }
        let cases: [(ApplicationReadRequest, [String], [String])] = [
            (.allow(request: "r", review: "v", revision: "h"), ["pending"], ["allowed", "expired", "changed"]),
            (.deny(request: "r"), ["pending"], ["denied", "expired"]),
            (.stop(request: "r"), ["pending", "allowed"], ["stopped", "expired"])
        ]
        for (request, unconfirmed, conclusive) in cases {
            var sent = UnresolvedReadDecisions()
            sent.record(.list, code: "", identity: identity)
            precondition(sent.entries.isEmpty)
            sent.record(request, code: "ABCD-1234", identity: identity)
            let original = sent
            func settled(_ rows: [ReadRequestRow], by service: DesktopIdentity) -> (UnresolvedReadDecisions, [String]) {
                var checked = original
                let closed = checked.settle(with: rows, from: service)
                return (checked, closed)
            }
            for state in unconfirmed {
                let (checked, closed) = settled([try row(state)], by: identity)
                precondition(checked == original && closed.isEmpty, "\(state) settled a choice")
            }
            for state in conclusive {
                let rows = [try row(state)]
                let (other, _) = settled(rows, by: restarted), (checked, closed) = settled(rows, by: identity)
                precondition(other == original && checked.entries.isEmpty && closed.isEmpty, "\(state) was misread")
            }
            let (other, unknown) = settled([], by: restarted), (checked, closed) = settled([], by: identity)
            precondition(other == original && unknown.isEmpty && checked.entries.isEmpty && closed == ["ABCD-1234"])
        }
        print("Read decision checks passed")
    }

    private static func queue() {
        let identity = DesktopIdentity(instanceKey: "local", incarnation: "one")
        let early: J = "2026-12-01T01:00:00Z", middle: J = "2026-12-01T02:00:00Z"
        let late: J = "2026-12-01T03:00:00Z", newest: J = "2026-12-01T04:00:00Z"
        let heartbeat: J = "2026-12-01T09:00:00Z"
        let session: J = ["id": "session", "task_id": "live", "attempt_id": "run", "role_generation_id": "g",
                          "status": "running", "updated_at": heartbeat]
        let original: J = ["kind": "permission_request", "request_id": "z-original", "request_revision": 3,
                           "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run"]
        func ticket(_ id: J, _ priority: J, _ date: J, project: J = "a", accepted: Bool = false,
                    next: J = .null, since: J = .null) -> WorkspaceTicket {
            let progress: J = ["last_meaningful_at": date, "last_meaningful_event": "attempt.attention.changed",
                               "next_target": next, "waiting_since": since,
                               "last_agent_activity_at": heartbeat, "responsible": "agent", "reason_code": "review"]
            let attempt: J = ["id": "run", "human_acceptance_at": accepted ? date : .null]
            let task: J = ["id": id, "title": "Long task title", "project_id": project, "priority": priority,
                           "version": 1, "lifecycle": accepted ? "done" : "running", "active_attempt": attempt,
                           "workflow": ["family": "trip"], "progress": accepted ? .null : progress]
            return WorkspaceTicket(task: task, project: ["id": project], sessions: id == "live" ? [session] : [], action: .null)
        }
        func task(_ ticket: WorkspaceTicket, _ group: QueueGroup = .running) -> QueueEntry {
            QueueEntry(identity: identity, group: group, focus: .task(ticket.id), project: ticket.project,
                       ticket: ticket, item: .null, summary: ticket.status)
        }
        func request(_ id: String, _ date: J, _ ticket: WorkspaceTicket) -> QueueEntry {
            let target: J = ["kind": "permission_request", "request_id": .string(id), "request_revision": 3,
                             "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run"]
            let permission: J = ["id": .string(id), "revision": 3, "created_at": date, "actionable": true,
                                 "session_id": "session", "task_id": "live", "project_id": "a", "attempt_id": "run",
                                 "role_generation_id": "g", "state": "pending", "native_resolution": .null,
                                 "delivery_state": "not_reserved", "deadline_at": id == "z-original" ? newest : heartbeat]
            let item: J = ["id": .string("permission_request:" + id), "target": target, "category": "permission",
                           "action": ["kind": "review_request", "label": "Review request"]]
            return .request(item, identity: identity, project: ticket.project, ticket: ticket, session: session, permission: permission)
        }
        let decision: J = ["subject": ["task_id": "live", "project_id": "a", "attempt_id": "run"],
                           "reason_code": "review", "disposition": "waiting",
                           "primary_blocker": ["code": "review", "owner": "provider", "message": "Awaiting review"]]
        func rows(_ date: J) -> [QueueEntry] {
            let live = ticket("live", -1, date, next: original)
            var rows: [QueueEntry] = [task(ticket("waiting", 0, .null), .waiting), task(ticket("bad", 1, "invalid")),
                task(ticket("b", 0, middle)), task(ticket("0", 0, middle, project: "b")),
                task(ticket("a", 0, middle)), task(ticket("high", 1, middle)), task(ticket("recent", -1, late)),
                task(ticket("accepted", -1, early, accepted: true), .done), .live(live, identity: identity),
                request("z-original", middle, live), request("a-later", late, live)]
            for index in rows.indices {
                if let task = rows[index].ticket?.task { rows[index].progress = QueueProgress(task: task, decisions: [decision]) }
            }
            return rows
        }
        let attention = TaskAttention(state: .null, tickets: [])
        let initial = rows(early)
        let ordered = attention.orderedQueue(initial)
        let updated = attention.orderedQueue(rows(newest))
        let requests = ["request:permission_request:a-later", "request:permission_request:z-original"]
        let expected = ["task:recent", "task:high", "task:a", "task:b", "task:0", "live:live", "task:bad"] +
            requests + ["task:waiting", "task:accepted"]
        precondition(ordered.map(\.id) == expected && attention.orderedQueue(initial.reversed()).map(\.id) == expected)
        precondition(ordered[5].progress?.change == "Attention changed" && ordered[5].progress?.owner == .unknown)
        precondition(ordered[5].progress?.reason == "Awaiting review" && ordered[6].changeDate == nil)
        var assigned = ticket("live", -1, early).task
        assigned["progress"]["responsible_role"] = "code_reviewer"
        precondition(QueueProgress(task: assigned, decisions: [decision]).owner == .code)
        let review: J = ["id": "R1", "kind": "code", "attempt_id": "run", "session_id": "session",
                         "role_generation_id": "g", "delivery_state": "finished", "verdict": "approved"]
        func matchesReview(binding: J = "R1", blocker: J = "R1", kind: J = "code") -> Bool {
            var bound = decision
            bound["ownership"] = ["owner": "provider", "binding": ["review_request_id": binding]]
            bound["primary_blocker"]["evidence"] = ["review_request_id": blocker, "kind": kind]
            return QueueProgress(task: assigned, decisions: [bound]).matchesReviewer(review, task: assigned)
        }
        precondition(matchesReview() && !matchesReview(binding: "R2") && !matchesReview(blocker: "R2") && !matchesReview(kind: "final"))
        assigned["active_attempt"]["progression"]["latest_review"] = ["id": "R2", "kind": "code"]
        precondition(!matchesReview())
        precondition(ordered.last?.progress?.change == "Result accepted" && ordered.last?.changeDate == early.timestampDate)
        var filters = QueueFilters(search: "Long task", workflow: "TRIP", priority: -1, status: .needsYou)
        for result in [ordered, updated] {
            let matches = result.filter(filters.matches)
            precondition(matches.map(\.id) == requests && matches.compactMap(\.requestNumber) == [2, 1])
            precondition(matches.compactMap(\.requestDate) == [late, middle].compactMap(\.timestampDate))
            precondition(matches.allSatisfy { $0.step(at: .distantPast).owner == .you && $0.step(at: .distantFuture).owner == .unknown })
        }
        precondition(updated.first?.id == "live:live" && updated.filter(filters.matches).allSatisfy { $0.changeDate == newest.timestampDate })
        filters.search = "z-original"
        precondition(updated.filter(filters.matches).map(\.focus) == [.request("permission_request:z-original", original)])
        func requestState(_ rows: [QueueEntry], _ actions: [J]) -> J {
            ["incarnation": "one", "attention": .array(rows.filter(\.isRequest).map(\.item)), "task_actions": .array(actions)]
        }
        func nextRequests(_ rows: [QueueEntry], _ actions: [J]) -> [String: QueueEntry] {
            QueueEntry.nextRequests(rows, in: requestState(rows, actions), identity: identity)
        }
        let permission: J = ["task_id": "live", "item_id": "permission_request:z-original",
                             "item_ids": ["permission_request:z-original", "permission_request:a-later"],
                             "action": ["kind": "review_request", "label": "Review request"]]
        let next = nextRequests(ordered, [permission])
        let owner = ordered[5].ownerRow(next)
        guard let deadline = newest.timestampDate else { preconditionFailure("Missing deadline") }
        let before = owner.step(at: deadline.addingTimeInterval(-1)), expired = owner.step(at: deadline)
        precondition(owner.id == requests[1] && before.owner == .you && before.next == "Review permission")
        precondition(expired.owner == .unknown && expired.reason == "Permission expired" && expired.next != before.next)
        precondition(ordered[7].ownerRow(next).step(at: deadline).owner == .you && ordered[5].id == "live:live")
        let recovery: J = ["kind": "recovery_record", "project_id": "a", "task_id": "live", "attempt_id": "run", "recovery_id": "R2"]
        let held = ticket("live", 0, .null, next: recovery, since: middle)
        func issue(_ id: String, _ target: J) -> QueueEntry {
            let item: J = ["id": .string(id), "target": target, "action": ["kind": "resolve_issue"]]
            let record: J = ["id": target["recovery_id"], "attempt_id": "run", "state": "attention_required"]
            var row = QueueEntry.request(item, identity: identity, project: held.project, ticket: held,
                                         session: .null, permission: .null, recovery: record)
            row.progress = QueueProgress(task: held.task, decisions: [decision])
            return row
        }
        var earlier = recovery
        earlier["recovery_id"] = "R1"
        let holds = [issue("R2", recovery), issue("R1", earlier)]
        precondition(holds.allSatisfy { $0.requestVerified && $0.progress?.waitingSince == middle.timestampDate && $0.changeDate == nil })
        for rows in [holds, Array(holds.reversed())] {
            precondition(attention.orderedQueue(rows).map(\.id) == ["request:R1", "request:R2"])
        }
        let retry = issue("coordinator_deferred:live", ["kind": "task", "project_id": "a", "task_id": "live", "task_version": 1])
        precondition(retry.step(at: deadline).owner == .service)

        let project: J = ["id": "a", "version": 2]
        func pending(_ task: J, _ item: J, _ state: J) -> QueueEntry {
            let ticket = WorkspaceTicket(task: task, project: project, sessions: [], action: item)
            var row = QueueEntry.request(item, identity: identity, project: project, ticket: ticket,
                                         session: .null, permission: .null, evidence: QueueRequestEvidence(state))
            row.progress = QueueProgress(task: task, decisions: state["decisions"].items)
            return row
        }
        let target: J = ["kind": "attempt", "project_id": "a", "task_id": "live", "attempt_id": "run",
                         "phase": "implementation", "plan_hash": "plan", "candidate_hash": .null]
        let approval: J = ["id": "continuation:authorize_additional_explorer:run", "category": "decision", "target": target,
                           "action": ["kind": "review_request", "label": "Review request"]]
        var exploring = ticket("live", 0, early, next: target).task
        exploring["active_attempt"] = ["id": "run", "status": "running", "phase": "implementation",
                                       "plan_hash": "plan", "candidate_hash": .null]
        exploring["progress"]["responsible"] = "agentpane"
        exploring["progress"]["reason_code"] = "workflow.activated_explorer_evidence"
        exploring["progress"]["next_operation"] = "Review request"
        let wait: J = ["subject": decision["subject"], "reason_code": exploring["progress"]["reason_code"], "disposition": "waiting",
                       "primary_blocker": ["owner": "service", "code": exploring["progress"]["reason_code"]]]
        func explorer(attempt: J = "run", version: J = 1, enabled: J = true,
                      operation: J = "authorize_additional_explorer", authorization: J = .null) -> QueueEntry {
            let rescue: J = ["attempt_id": "run", "stage": "rescue", "activated": true, "additional_authorization": authorization]
            let binding: J = ["task_id": "live", "attempt_id": attempt, "expected_task_version": version, "stage": "rescue"]
            let action: J = ["kind": "authorize_additional_explorer", "operation": operation,
                             "enabled": enabled, "owner": "human", "binding": binding]
            return pending(exploring, approval, ["decisions": [wait], "continuation_actions": [action], "trip_explorer": [rescue]])
        }
        let prompt = explorer()
        guard let current = prompt.ticket else { preconditionFailure("Missing Explorer task") }
        var grid = QueueEntry.live(current, identity: identity)
        grid.progress = prompt.progress
        var primary: J = ["task_id": "live", "item_id": approval["id"], "item_ids": [approval["id"]], "action": approval["action"]]
        precondition(prompt.progress?.owner == .service && prompt.step(at: deadline).owner == .you)
        precondition(grid.ownerRow(nextRequests([prompt], [primary])).step(at: deadline).owner == .you && grid.id == "live:live")
        for stale in [explorer(attempt: "other"), explorer(version: 0), explorer(authorization: ["authorized_at": early]),
                      explorer(enabled: false), explorer(operation: "migrate_attempt")] {
            precondition(stale.step(at: deadline).owner == .unknown)
        }

        let notice: J = ["id": "continuation:refresh_and_reconcile:switch", "category": "recovery", "target": target,
                         "action": ["kind": "resolve_issue", "label": "Resolve issue"]]
        func reconcile(_ binding: J, enabled: J = true, owner: J = "human", operation: J = "refresh_and_reconcile") -> J {
            ["kind": "refresh_and_reconcile", "operation": operation, "enabled": enabled, "owner": owner, "binding": binding]
        }
        let switchBinding: J = ["attempt_id": "run", "switch_intent_id": "switch"]
        let switchAction = reconcile(switchBinding)
        let sibling = pending(exploring, notice, ["decisions": [wait], "continuation_actions": [switchAction]])
        primary["item_ids"] = [approval["id"], notice["id"]]
        for rows in [[prompt, sibling], [sibling, prompt]] {
            let resolved = nextRequests(rows, [primary])
            let selected = grid.ownerRow(resolved)
            precondition(selected.focus == .request(approval.id, target) && selected.step(at: deadline).owner == .you)
            precondition(sibling.ownerRow(resolved).focus == .request(notice.id, target) && grid.id == "live:live")
            precondition(sibling.progress?.owner == .service && sibling.ownerRow(resolved).step(at: deadline).owner == .you)
            precondition(sibling.step(at: deadline).next == "Resolve issue" && selected.step(at: deadline).next == "Review request")
            let shown = QueueEntry.nextRow(for: current, in: [grid] + rows, state: requestState(rows, [primary]),
                                           identity: identity, at: deadline)
            precondition(shown?.focus == selected.focus)
        }
        let unmatched = [grid, explorer(version: 0), sibling]
        let needed = QueueEntry.nextRow(for: current, in: unmatched, state: requestState(unmatched, []), identity: identity, at: deadline)
        precondition(needed?.focus == sibling.focus && needed?.step(at: deadline).owner == .you)
        var conflict = primary, wrongID = primary, repeated = primary, malformed = primary, missingID = primary
        conflict["action"] = notice["action"]
        wrongID["item_id"] = notice["id"]
        repeated["item_ids"] = [approval["id"], approval["id"]]
        malformed["action"] = ["kind": "review_request"]
        missingID["item_id"] = .null
        let differentStep: J = ["task_id": "live", "item_id": notice["id"], "item_ids": [notice["id"], approval["id"]],
                                "action": notice["action"]]
        for facts in [[], [primary, primary], [conflict], [wrongID], [repeated], [malformed], [missingID], [differentStep]] {
            let unresolved = nextRequests([sibling, prompt], facts)
            precondition(unresolved.isEmpty && grid.ownerRow(unresolved).step(at: deadline).owner == .unknown)
        }
        precondition(nextRequests([explorer(version: 0), sibling], [primary]).isEmpty)

        var recovering = exploring, control = notice
        recovering["progress"]["next_operation"] = "Resolve issue"
        control["id"] = "continuation:refresh_and_reconcile:control"
        let controlAction = reconcile(["attempt_id": "run", "control_id": "control"])
        func rejection(_ item: J, _ actions: [J]) -> QueueEntry {
            pending(recovering, item, ["decisions": [wait], "continuation_actions": .array(actions)])
        }
        let promoted: J = ["task_id": "live", "item_id": notice["id"], "item_ids": [notice["id"]], "action": notice["action"]]
        let rejected = rejection(notice, [switchAction])
        precondition(rejected.step(at: deadline).owner == .you)
        precondition(nextRequests([rejected], [promoted])["live"]?.step(at: deadline).owner == .you)
        let both: J = ["task_id": "live", "item_id": control["id"], "item_ids": [control["id"], notice["id"]],
                       "action": control["action"]]
        for actions in [[controlAction, switchAction], [switchAction, controlAction]] {
            let controlRow = rejection(control, actions), switchRow = rejection(notice, actions)
            guard let ticket = controlRow.ticket else { preconditionFailure("Missing recovery task") }
            let live = QueueEntry.live(ticket, identity: identity)
            let selected = live.ownerRow(nextRequests([switchRow, controlRow], [both]))
            precondition(controlRow.progress?.owner == .service && controlRow.step(at: deadline).owner == .you)
            precondition(switchRow.step(at: deadline).owner == .you && selected.step(at: deadline).owner == .you)
            precondition(selected.focus == .request(control.id, target) && live.id == "live:live")
        }
        let collision = reconcile(["attempt_id": "run", "control_id": "switch"])
        let disabled = reconcile(switchBinding, enabled: false)
        let invalidActions: [[J]] = [
            [], [controlAction], [switchAction, switchAction], [switchAction, collision], [disabled], [switchAction, disabled],
            [reconcile(switchBinding, owner: "service")], [reconcile(switchBinding, operation: "migrate_attempt")],
            [reconcile(["attempt_id": "run", "switch_intent_id": "other"])],
            [reconcile(["attempt_id": "old", "switch_intent_id": "switch"])],
            [reconcile(["attempt_id": "run", "switch_intent_id": "switch", "control_id": "control"])],
            [reconcile(["attempt_id": "run", "session_id": "switch"])], [reconcile(["attempt_id": "run", "recovery_id": "switch"])]
        ]
        for actions in invalidActions {
            let invalid = rejection(notice, actions)
            precondition(invalid.step(at: deadline).owner == .unknown && nextRequests([invalid], [promoted]).isEmpty)
        }

        let ready: J = ["id": "live", "project_id": "a", "version": 1, "lifecycle": "ready", "attention": "none",
                        "workspace_mode": "main_checkout", "active_attempt": .null, "progress": .null]
        let blocked: J = ["id": "task:live:decision", "category": "blocked", "target": retry.item["target"],
                          "action": ["kind": "resolve_issue"]]
        let binding: J = ["project_id": "a", "task_id": "live", "expected_task_version": 1]
        let blocker: J = ["owner": "human", "code": "scheduler.chat_folder", "state": "pending", "evidence": ["project_id": "a"]]
        let hold: J = ["subject": ["task_id": "live", "project_id": "a"], "observed_revision": ["task_version": 1],
                       "reason_code": "scheduler.chat_folder", "disposition": "waiting", "primary_blocker": blocker,
                       "ownership": ["owner": "human", "state": "ready", "binding": binding]]
        let chat = pending(ready, blocked, ["decisions": [hold]])
        precondition(chat.progress?.date == nil && chat.step(at: deadline).owner == .you)
        precondition(pending(ready, blocked, ["decisions": [hold, hold]]).step(at: deadline).owner == .unknown)
        var staleTask = hold, staleProject = hold, automatic = hold
        staleTask["observed_revision"]["task_version"] = 0
        staleProject["observed_revision"]["project_version"] = 1
        automatic["primary_blocker"]["owner"] = "service"
        for other in [staleTask, staleProject, automatic] {
            precondition(pending(ready, blocked, ["decisions": [other]]).step(at: deadline).owner == .unknown)
        }
        print("Queue fixture passed")
    }
#endif
}
