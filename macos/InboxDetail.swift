import SwiftUI

@MainActor
struct InboxDetail: View {
    @ObservedObject var model: DesktopModel
    let ticket: WorkspaceTicket

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        if context.task == ticket.task && context.project.id == ticket.task["project_id"].text && !context.project.id.isEmpty {
            TaskPage(context: context, ticket: ticket, tab: model.ticketFilters.taskTab)
                .id(context.key)
                .reviewTicketFolder(model, project: ticket.project)
        } else {
            StudioBadge("This task changed. Refresh and choose it again.", .pending).studioCard()
        }
    }
}

enum TaskTab: String, CaseIterable {
    case overview = "Overview", changes = "Changes", reports = "Reports", activity = "Activity", context = "Context"
}

@MainActor
private struct TaskPage: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    let ticket: WorkspaceTicket
    let tab: TaskTab
    @State private var reports: J = .null
    @State private var readError = ""
    @State private var reload = 0
    @State private var openedReport: TaskReport?
    @State private var evidenceResult: EvidenceResult?

    private var model: DesktopModel { context.model }
    private var task: J { ticket.task }
    private var attempt: J { context.attempt }
    private var attention: [J] {
        context.attention.filter {
            !context.sessionRequests.contains($0) &&
                !(task.automaticTaskStep != nil && $0["action"]["kind"] == "review_plan") &&
                !(context.showsResultDecision && $0["action"]["kind"] == "review_result")
        }
    }
    private var revision: String { context.state["revision"].text }

    private var reportRecords: [J] {
        guard reports["task_id"] == task["id"], reports["attempt_id"] == attempt["id"],
              reports["content_revision"] == attempt["content_revision"] else { return [] }
        return reports["records"].items
    }

    var body: some View {
        GeometryReader { geometry in
            let inset = geometry.size.width < 760 ? studio.gap : studio.inset
            VStack(spacing: 0) {
                summary(pageHeight: geometry.size.height).padding(.horizontal, inset).padding(.top, studio.reading == nil ? studio.inset : studio.gap)
                tabs.padding(.horizontal, inset).padding(.top, studio.reading == nil ? studio.gap : studio.rowGap)
                if tab == .context {
                    ScrollView { contextPage(inset: inset) }
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            if studio.reading != nil { folioDetails }
                            switch tab {
                            case .overview: overview(wide: geometry.size.width >= 825)
                            case .changes:
                                LocalReviewCommits(model: model, task: task)
                                savedFiles(compact: false).taskPanel()
                                AcceptedChanges(context: context)
                            case .reports:
                                TaskDocuments(context: context, openedReport: $openedReport)
                            case .activity:
                                activity
                            case .context: EmptyView()
                            }
                        }
                        .padding(inset).frame(maxWidth: .infinity, alignment: .leading)
                    }.id(tab)
                }
                if !context.state.endBlocksWork(task) &&
                    (tab != .overview || !context.beforeStart || context.terminal || context.queuedWriterTest) {
                    Divider()
                    InboxReviewBar(context: context)
                        .padding(.horizontal, inset).padding(.vertical, studio.reading == nil ? studio.gap : studio.rowGap)
                        .background(studio.colors.paper)
                }
            }
        }
        .background(studio.colors.canvas)
        .sheet(item: $openedReport) { report in
            ReportReader(model: model, report: report)
        }
        .sheet(item: $evidenceResult) { result in
            RequirementEvidenceView(model: model, result: result)
        }
        .task(id: [model.page.rawValue, revision, attempt["content_revision"].text, String(reload)]) {
            guard model.page == .inbox, !attempt.id.isEmpty,
                  reports["attempt_id"] != attempt["id"] || reports["content_revision"] != attempt["content_revision"] else { return }
            readError = ""
            do { reports = try await context.readReports() }
            catch {
                if !Task.isCancelled {
                    readError = error is CancellationError ? DesktopError.stale.localizedDescription : error.localizedDescription
                }
            }
        }
    }

    private func summary(pageHeight: CGFloat) -> some View {
        // A wrapped title and the pinned decision bar would otherwise leave no room for the tab in a short window.
        let short = studio.reading != nil && pageHeight < 560 * studio.textScale
        return HStack(alignment: .center, spacing: studio.gap) {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: task["title"].text).font(studio.title).textSelection(.enabled)
                    .lineLimit(short ? 1 : 3).help(task["title"].text)
                    .frame(maxWidth: .infinity, alignment: .leading).accessibilityAddTraits(.isHeader)
                if studio.reading == nil { metadata }
                TargetReviewEntry(model: model, task: task)
            }
            if studio.reading == nil { statusBadge.frame(maxWidth: 210, alignment: .trailing) }
            if ticket.liveCount > 0 {
                Button { open(.sessions) } label: {
                    Label("Watch", systemImage: "rectangle.split.2x1")
                }.desktopAction(context.showsResultDecision ? .secondary : .primary).fixedSize()
                    .help("Watch the \(ticket.liveCount) live sessions on this task.")
            }
        }
    }

    private var metadata: some View {
        HStack(spacing: studio.gap) {
            if task["archived"].flag { Label("Archived", systemImage: "archivebox") }
            Label(ticket.teamLabel, systemImage: context.single ? "terminal" : "person.2")
            Label(ticket.location, systemImage: ticket.originalFolder ? "folder" : "arrow.triangle.branch")
                .help(context.workspace)
        }.lineLimit(2).font(studio.secondary).foregroundColor(studio.muted)
    }

    // Scrolls with each tab, because a fixed panel leaves no room for the tab at the minimum window size.
    private var folioDetails: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            metadata
            HStack(spacing: studio.gap) {
                statusBadge
                nextStep
            }.folioPanel()
        }
    }

    private func contextPage(inset: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if studio.reading != nil { folioDetails.padding([.horizontal, .top], inset) }
            ProjectLedgerView(model: model, taskID: ticket.id).padding(inset)
        }
    }

    private var statusBadge: some View {
        let progression = attempt["progression"]
        return StudioBadge(progression.exceptionAccepted ? (progression.acceptanceLabel ?? ticket.status) : ticket.status, ticket.lane == .attention || progression.exceptionAccepted ? .pending :
                           task["lifecycle"] == "done" ? .success : .neutral)
    }

    private var nextStep: some View {
        let entries = model.queueEntries.filter { $0.taskID == ticket.id }
        let deadlines = entries.compactMap(\.deadline).sorted()
        return TimelineView(.explicit([Date.distantPast] + deadlines)) { _ in
            if let label = nextStepLabel(entries, at: Date()) {
                Text(verbatim: label).fontWeight(.medium).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    // This page is already the open task, so that prompt gives way to the recorded reason or to nothing.
    private func nextStepLabel(_ entries: [QueueEntry], at now: Date) -> String? {
        guard let row = QueueEntry.nextRow(for: ticket, in: entries, state: model.state, identity: model.identity, at: now)
        else { return nil }
        let step = row.step(at: now)
        let opensTask = step.next == QueueEntry.openTask
        if opensTask && step.owner == .unknown { return nil }
        let action = opensTask ? step.reason : step.next
        return ["Next", step.owner.displayName, action].compactMap { $0 }.joined(separator: " · ")
    }

    private var tabs: some View {
        VStack(spacing: 0) {
            HStack(spacing: studio.gap) {
                ForEach(TaskTab.allCases, id: \.self) { item in
                    Button {
                        guard tab != item, tab != .context || model.canDiscardEdits() else { return }
                        model.ticketFilters.taskTab = item
                    } label: {
                        Text(item.rawValue).fontWeight(.semibold).frame(minHeight: studio.row)
                            .foregroundColor(tab == item ? studio.colors.accent : studio.muted)
                            .overlay(alignment: .bottom) {
                                if tab == item { Rectangle().fill(studio.colors.accent).frame(height: 3) }
                            }
                    }.buttonStyle(.plain).accessibilityAddTraits(item == tab ? .isSelected : [])
                }
                Spacer()
                Button("Decisions") { open(.decisions) }.desktopAction(.secondary)
                Button { open(.tickets) } label: {
                    Image(systemName: "slider.horizontal.3")
                        .frame(width: studio.row, height: studio.row).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .desktopIcon("Task settings", help: "Review details, change the workflow or queue this task.")
            }
            Divider()
        }
    }

    @ViewBuilder private func overview(wide: Bool) -> some View {
        EndTaskControls(model: model, task: task, project: ticket.project)
        WorkspacePlanSummary(model: model, task: task)
        if task["dependencies"].items.contains(where: {
            model.state.endBlocksWork(model.state.row("tasks", $0["task_id"].text))
        }) {
            Label("A task this depends on is stopping or has ended.", systemImage: "link")
            Button("Review dependencies") {
                guard context.current else { model.showError(DesktopError.stale.localizedDescription); return }
                open(.tickets)
                if model.page == .tickets && model.task == task {
                    model.taskSettingsDestination = (task.id, task["version"], .dependencies)
                }
            }.desktopAction(.navigation)
        }
        if wide && !context.beforeStart {
            HStack(alignment: .top, spacing: studio.gap) {
                mainColumn
                sideColumn.frame(minWidth: 270, idealWidth: 320, maxWidth: 380)
            }
        } else {
            mainColumn
            sideColumn
        }
        AcceptedChanges(context: context)
    }

    private var mainColumn: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            VStack(alignment: .leading, spacing: studio.gap) {
                if !context.single && context.live && !attempt["progression"].isNull {
                    if attempt["progression"]["blocker"].present {
                        Text(verbatim: attempt["progression"]["blocker"].text)
                    }
                    StudioDisclosure("TRIP review limits and decisions") {
                        ProgressionSummary(view: attempt["progression"], replacement: ReviewReplacement(task: task, in: context.state))
                        Button("Open Decisions") { open(.decisions) }.desktopAction(.navigation)
                    }
                }
                if context.boundResult {
                    Label("Agent’s result", systemImage: "doc.text").font(studio.heading(.title3.bold()))
                    Text(verbatim: context.run["result"]["summary"].text).textSelection(.enabled)
                    context.resultLinks
                    StudioDisclosure("View report and checks") { AgentResultSummary(result: context.run["result"]) }
                } else if let input = currentInput {
                    Text("Current request").font(studio.heading(.headline))
                    Text(verbatim: input["summary"].text).textSelection(.enabled)
                    context.recordLinks(input)
                } else if let manager = reportRecords.last(where: {
                    $0["role"] == "manager" && $0["superseded_by_native_turn"].isNull && !$0["summary"].text.isEmpty
                }) {
                    Text("Latest Manager report").font(studio.heading(.headline))
                    Text(verbatim: manager["summary"].text).textSelection(.enabled)
                    context.recordLinks(manager)
                } else if !context.beforeStart || context.terminal {
                    Text(context.terminal ? "Outcome" : "What’s happening").font(studio.heading(.title3.bold()))
                    if context.sessionRequests.isEmpty && context.waitingSessions.isEmpty && attention.isEmpty &&
                        task["progress"]["waiting_reason"].text.isEmpty {
                        Text(verbatim: ticket.status)
                    }
                }
                if context.state.endBlocksWork(task) {
                    Button("View task history") { open(.history) }.desktopAction(.navigation)
                } else {
                    taskAccess
                    if context.beforeStart && !context.terminal {
                        Label("Task queue", systemImage: "list.number").font(studio.heading(.headline))
                        queueState
                    } else if context.main && !context.terminal && !context.reviewingResult {
                        Text(retiredCheckoutNotice)
                    }
                    nextActions
                }
                if task["lifecycle"] == "done" {
                    Button("What this task taught the team") {
                        model.openLessons(projectID: ticket.project.id, taskID: ticket.id)
                    }.desktopAction(.navigation)
                }
            }
            .padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
            .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
            request
            if !attempt.id.isEmpty { savedFiles(compact: true).taskPanel() }
        }
    }

    // A suggested title is the request's first line, shortened with an ellipsis when that line is long.
    private var descriptionStartsWithTitle: Bool {
        let title = task["title"].text
        let opening = title.hasSuffix("…") ? String(title.dropLast()) : title
        return task["description"].text.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix(opening)
    }

    private var request: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Your request", systemImage: "text.alignleft").font(studio.heading(.headline))
            if studio.reading != nil, !task["description"].text.isEmpty, !descriptionStartsWithTitle {
                Text(verbatim: task["title"].text).fontWeight(.semibold).fixedSize(horizontal: false, vertical: true)
            }
            Text(verbatim: task["description"].text.isEmpty ? task["title"].text : task["description"].text)
            let criteria = task.additionalTaskCriteria
            if context.single && task["acceptance_criteria"] == [] {
                Text(verbatim: "Finish line · " + task.finishLine).textSelection(.enabled)
            }
            if !criteria.isEmpty {
                Divider()
                Text("What counts as done").font(.headline)
                ForEach(Array(criteria.enumerated()), id: \.offset) { _, item in
                    Label(item.text, systemImage: "circle")
                }
            }
            ForEach(reportRecords.filter { $0["kind"] == "rework_request" }, id: \.id) { request in
                Divider()
                Text(verbatim: "Requested changes · " + request["summary"].text)
            }
        }.textSelection(.enabled).taskPanel()
    }

    @ViewBuilder private var taskAccess: some View {
        let access = task["task_access"]
        if access.limitedAccess || access.pendingLocalDecision { limitedAccess(access) }
        else { fullAccess(access) }
    }

    @ViewBuilder private func limitedAccess(_ access: J) -> some View {
        let state = access["status"]["state"]
        let choices = TaskChoices(access["choices"])
        Divider()
        Label(access.accessTitle, systemImage: "lock.shield").font(.headline)
        if let status = access.accessStatus, state != "accepted_locally" || task.acceptedByService {
            Text(verbatim: status).fixedSize(horizontal: false, vertical: true)
        }
        if access["reason"].present && !access["status"]["message"].present {
            Text(verbatim: access["reason"].text).fixedSize(horizontal: false, vertical: true)
        }
        if let choices {
            Text(verbatim: choices.summary(single: context.single)).font(studio.secondary).foregroundColor(studio.muted)
        }
        if task.acceptedByService || (state == "declined" && access["status"]["decided_at"].timestampDate != nil) {
            Text(verbatim: "Decided " + access["status"]["decided_at"].localTime).font(studio.secondary).foregroundColor(studio.muted)
        }
        if state.oneOf("advancing", "deciding") {
            Text("Next decision · Argus Prime").font(studio.secondary)
        } else if state.oneOf("paused", "blocked", "declined") {
            Text("Next decision · You").font(studio.secondary)
            Button("Open Decisions") { open(.decisions) }.desktopAction(.navigation)
        }
        accessControls(access, paused: state == "paused")
    }

    @ViewBuilder private func accessControls(_ access: J, paused: Bool) -> some View {
        if access.revocableGrant.present, !context.terminal {
            HStack {
                if !paused && context.live && context.allows("pause_now") {
                    Button("Pause…") {
                        context.control("pause_now", "Pause now", access.pendingLocalDecision
                            ? "Pause this task and stop its local acceptance. You review the result."
                            : "Ask all agents on this task to stop. Wait for confirmation before you resume.")
                    }
                }
                Button(access.pendingLocalDecision ? "Withdraw local acceptance…"
                       : access.limitedAccess ? "Revoke permission…" : "Revoke full access…", role: .destructive) {
                    context.revokeTaskAccess()
                }
            }
            .disabled(model.pending != nil || model.busy || model.readOnly)
        }
    }

    @ViewBuilder private func fullAccess(_ access: J) -> some View {
        let state = access["state"]
        let paused = state == "active" && task["attention"] == "paused"
        if state.oneOf("active", "blocked", "revoked", "expired") {
            Divider()
            Label("Full access for this task · " + (paused ? "Paused" : desktopWords(state.text)), systemImage: "lock.shield")
                .font(.headline)
            if access["reason"].present {
                Text(verbatim: access["reason"].text).fixedSize(horizontal: false, vertical: true)
            } else if context.main {
                Text("This access record can’t authorize new work in the original folder.")
            } else if paused {
                Text("This task is paused. Full access is still on. Resume in Decisions.")
                Button("Open Decisions") { open(.decisions) }.desktopAction(.navigation)
            } else if state == "active" {
                Text("Argus Prime can approve work and checks for this task. You still review the result.")
            } else if state == "revoked" {
                Text("Automatic approvals have stopped. Check the task’s status in Decisions before continuing.")
                Button("Open Decisions") { open(.decisions) }.desktopAction(.navigation)
            } else if state == "expired" {
                Text("This authorization has ended. Further work needs your approval.")
            }
            accessControls(access, paused: paused)
        }
    }

    private var queueState: some View {
        let queue = ProjectQueue(model.workspaceIndex.byProject[ticket.project.id] ?? [])
        return VStack(alignment: .leading, spacing: studio.gap) {
            if !ticket.originalFolder, let place = queue.position(ticket.id) {
                Text("Queue position \(place) of \(queue.waiting.count)").fontWeight(.semibold)
                if let earlier = queue.earlierTask(for: ticket, decisions: context.decisions) {
                    let snapshot = revision
                    Button("Open earlier task") {
                        model.openOverview(.inbox, revision: snapshot, project: ticket.project.id, task: earlier.id)
                    }.desktopAction(.navigation).help(earlier.task["title"].text)
                }
            }
            TaskQueueControls(model: model)
        }
    }

    private var sideColumn: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            if !context.single && !attempt.id.isEmpty {
                let reportLinks = TaskReport.current(context)
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text("Reports").font(studio.heading(.headline))
                    if reportLinks.isEmpty { Text("No verified reports for this version yet.").foregroundColor(studio.muted) }
                    ForEach(reportLinks) { report in
                        Button { openedReport = report } label: {
                            HStack {
                                Image(systemName: "doc.richtext")
                                Text(verbatim: report.title).fontWeight(.medium)
                                Spacer()
                                Image(systemName: "chevron.right").font(.caption)
                            }.frame(minHeight: studio.row).contentShape(Rectangle())
                        }.buttonStyle(.plain).foregroundColor(studio.colors.accent).help("Read report or save as HTML")
                        if report.id != reportLinks.last?.id { Divider() }
                    }
                    if !reportLinks.contains(where: { $0.kind == "final" }) && !context.terminal {
                        if context.phase == "final_review" {
                            Text("Waiting for the final review.").font(studio.secondary).foregroundColor(.secondary)
                        } else if context.reviewingResult || context.phase == "manager_handoff" {
                            Text("No final review report for this result. Check Decisions before accepting.")
                                .font(studio.secondary).foregroundColor(studio.colors.warning)
                        } else {
                            Text("Final review follows the project tests.").font(studio.secondary).foregroundColor(.secondary)
                        }
                    }
                }.taskPanel()
            }
            if !context.beforeStart { verification.taskPanel() }
            if !readError.isEmpty { reportError }
        }
    }

    private var reportError: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Couldn’t load reports", systemImage: "exclamationmark.triangle").foregroundColor(studio.colors.warning)
            Button("Reload reports") { reload += 1 }.desktopAction(.secondary)
            StudioDisclosure("Technical details") { Text(verbatim: readError).textSelection(.enabled) }
        }.studioCard()
    }

    @ViewBuilder private var activity: some View {
        HStack {
            Text("Activity").font(studio.heading(.headline))
            Spacer()
            Button("Full task history") { open(.history) }.desktopAction(.navigation)
        }
        let progression = attempt["progression"]
        if !progression["decisions"].items.isEmpty || !progression["review_history"].items.isEmpty {
            StudioDisclosure("Past decisions and reviews") {
                ProgressionSummary(view: progression).history
            }
        }
        if !readError.isEmpty { reportError }
        if reports["truncated"].flag {
            Text("Showing recent reports. Open Full task history for earlier work.").foregroundColor(.secondary)
        }
        if let input = currentInput, !reportRecords.contains(where: { $0.id == input.id }) {
            Text(verbatim: input["summary"].text).textSelection(.enabled)
            context.recordLinks(input)
        }
        ForEach(reportRecords, id: \.id) { record in
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Text(record["kind"] == "rework_request" ? "Your change request" : desktopWords(record["role"].text).capitalized)
                        .font(.headline)
                    Spacer()
                    Text(verbatim: record["created_at"].localTime).font(.caption).foregroundColor(.secondary)
                }
                if !record["superseded_by_native_turn"].isNull { Text("Replaced by a newer version").foregroundColor(studio.muted) }
                Text(verbatim: record["summary"].text)
                context.recordLinks(record)
                if !record["plan"].text.isEmpty && record["summary"] != record["plan"] {
                    StudioDisclosure("Plan from this report") { Text(verbatim: record["plan"].text) }
                }
            }.textSelection(.enabled).taskPanel()
        }
        timeline.taskPanel()
        if !ticket.sessions.isEmpty {
            VStack(alignment: .leading, spacing: studio.gap) {
                Text("Who worked on this task").font(.headline)
                agents
            }.taskPanel()
        }
        RecentSessionActivity(state: context.state, task: task).taskPanel()
    }

    @ViewBuilder private func savedFiles(compact: Bool) -> some View {
        if let target = ChangeTarget(context) {
            TaskChanges(context: context, target: target, compact: compact).id(target.key)
        } else {
            Text("Changes").font(.headline)
            let plan = context.state.workspacePlan(for: task)
            if context.snapshot.isNull && plan["task_branch"].validTaskBranch && plan["reserved_base"].validWorkspaceCommit {
                Text("No current result to compare. Check Local review commits for saved rounds and recovery.")
                    .foregroundColor(.secondary)
            } else {
                Text(context.snapshot.isNull ? "No saved changes yet." : "This result can’t be verified. Refresh to check the saved files.")
                    .foregroundColor(.secondary)
            }
        }
    }

    private var currentInput: J? {
        let input = reports["current_input"]
        guard reports["task_id"] == task["id"], reports["content_revision"] == attempt["content_revision"],
              input["attempt_id"] == attempt["id"], input["state"] == "available",
              input["report"]["id"] == input["result_id"] else { return nil }
        return input["report"]
    }

    @ViewBuilder private var nextActions: some View {
        WaitingRequests(context: context)
        if context.decidingLocally {
            Text("Argus Prime is checking this result for local acceptance. You can review it yourself or withdraw local acceptance.")
                .fixedSize(horizontal: false, vertical: true)
        }
        if !context.beforeStart && attention.isEmpty && context.sessionRequests.isEmpty && context.waitingSessions.isEmpty {
            if !context.main && !context.terminal && task.automaticTaskStep == nil && !task["progress"]["waiting_reason"].text.isEmpty {
                if context.reviewingResult || ["checks", "awaiting_checks"].contains(context.phase) {
                    StudioDisclosure("Review details") {
                        Text(verbatim: task["progress"]["waiting_reason"].text).textSelection(.enabled)
                    }
                } else {
                    Text(verbatim: task["progress"]["waiting_reason"].text).textSelection(.enabled)
                }
            }
        }
        ForEach(attention, id: \.id) { item in
            if !context.needsTeamSetup || item["target"]["kind"] != "task" {
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        let review = context.reviewingResult && item["action"]["kind"] == "review_result"
                        let checks = ["checks", "awaiting_checks"].contains(context.phase) && item["action"]["kind"] == "review_result"
                        let title = review ? "Ready for your review" : (checks ? "Selected checks" : item["title"].text)
                        Text(verbatim: title).fontWeight(.medium)
                        if review || checks {
                            if review && !context.showsResultDecision { Text("Accepting won’t merge changes.").foregroundColor(.secondary) }
                            if !item["reason"].text.isEmpty {
                                StudioDisclosure("Details") { Text(verbatim: item["reason"].text) }
                            }
                        } else if !item["reason"].text.isEmpty {
                            Text(verbatim: item["reason"].text).foregroundColor(.secondary)
                        }
                    }.textSelection(.enabled)
                    Spacer()
                    Button(attentionLabel(item)) { context.openAttention(item) }.desktopAction(.navigation)
                }.font(.callout)
            }
        }
    }

    private func attentionLabel(_ item: J) -> String {
        switch item["action"]["kind"].text {
        case "review_result": return ["checks", "awaiting_checks"].contains(context.phase) ? "Review checks" : "Review result"
        case "review_plan": return context.phase == "awaiting_implementation_authorization" ? "Review file access" : "Review plan"
        default: return item["action"]["label"].text
        }
    }

    private var timeline: some View {
        RunTimeline(state: context.state, task: task, selectedSessionID: "", onSelect: context.openSession)
    }

    private var agents: some View {
        ForEach(ticket.sessions, id: \.id) { session in
            let role = session["role"].text
            HStack(spacing: studio.gap) {
                Image(systemName: RunRole.symbol(role)).foregroundColor(RunRole.color(role))
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(desktopWords(role).capitalized).font(.headline)
                    Text(verbatim: [WorkspaceTicket.providerName(session["provider"].text), session["launch"]["model"].text,
                                    desktopWords(session["status"].text)].filter { !$0.isEmpty }.joined(separator: " · "))
                        .foregroundColor(.secondary)
                    if let observation = session.firstUseObservation {
                        Text(verbatim: observation).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer()
                Button("Open session") { context.openSession(session.id) }.desktopAction(.navigation)
            }
        }
    }

    private func open(_ page: DesktopPage) {
        context.model.openOverview(page, revision: revision, project: context.project.id, task: ticket.id)
    }

    private var verification: some View {
        let rows = verificationRows
        return VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Verification").font(studio.heading(.headline))
                DesktopHelp("Verification", "Only checks and reviews linked to this result count. Open a row to inspect the evidence in Decisions.")
            }
            if let result = EvidenceResult.current(context) {
                Button("Checks by requirement…") { evidenceResult = result }.desktopAction(.navigation)
            } else if !context.attempt["candidate_hash"].text.isEmpty {
                Text("Requirement evidence is unavailable. Refresh to check the saved result.").foregroundColor(studio.colors.warning)
            }
            if rows.isEmpty {
                if context.single, context.currentRun, case .array(let checks) = context.run["selected_check_ids"], checks.isEmpty {
                    Text("No project checks selected.").foregroundColor(.secondary)
                } else {
                    Text("No verification recorded yet.").foregroundColor(.secondary)
                }
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                        if index > 0 { Divider() }
                        Button { open(.decisions) } label: {
                            HStack(spacing: 6) {
                                Image(systemName: row.passed ? "checkmark.circle" : "circle")
                                    .foregroundColor(row.passed ? studio.colors.good : studio.muted)
                                Text(verbatim: row.name).lineLimit(2).help(row.name)
                                Spacer(minLength: 0)
                                Text(verbatim: row.outcome).foregroundColor(row.passed ? studio.colors.good : studio.muted)
                                Image(systemName: "chevron.right").font(.caption2).foregroundColor(studio.muted)
                            }.padding(studio.rowGap).frame(minHeight: studio.row).contentShape(Rectangle())
                        }.buttonStyle(.plain).help("Review evidence in Decisions")
                    }
                }.font(studio.secondary)
                    .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: studio.radius))
                    .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(studio.border))
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private struct Verification {
        let name: String
        let outcome: String
        let passed: Bool
    }

    private var verificationRows: [Verification] {
        let attempt = context.attempt
        let candidate = attempt["candidate_hash"]
        if context.single {
            guard context.currentRun else { return [] }
            let run = context.run
            var rows = run["selected_check_ids"].items.map { id in
                let check = run["checks"].items.first { $0["check_id"] == id } ?? .null
                let passed = context.singlePass(check)
                let outcome: String
                switch check["latest_run_status"].text {
                case _ where check.isNull: outcome = "Unavailable"
                case _ where passed: outcome = "Passed"
                case "finished": outcome = "No pass for this version"
                case "": outcome = "Not run"
                case let status: outcome = desktopWords(status).capitalized
                }
                return Verification(name: check["check_key"].text.isEmpty ? "Selected check" : check["check_key"].text,
                                    outcome: outcome, passed: passed)
            }
            let review = run["review"]
            if context.boundResult && review["candidate_hash"] == candidate && review["result_binding_id"] == run["result"]["id"] {
                let verdict = review["verdict"].text
                rows.append(Verification(name: "Independent review", outcome: verdict.isEmpty ? "Pending" : desktopWords(verdict).capitalized,
                                         passed: verdict == "approved"))
            }
            return rows
        }
        let checks = context.state["trip_checks"].items.filter { $0["project_id"] == context.project["id"] }
        var rows = context.matching("trip_task_verification").map { selection in
            let check = checks.first { $0["id"] == selection["check_id"] } ?? .null
            let run = context.selectedRun(selection)
            let current = selection["selected_revision"].number != nil && selection["selected_revision"] == attempt["selected_checks_revision"] &&
                selection["candidate_hash"] == candidate
            let passed = context.currentPass(selection)
            let failed = current && run["candidate_hash"] == candidate && run["status"] == "finished" &&
                run["freshness_state"] == "failed" && (run["exit_code"].number ?? 0) != 0
            let outcome: String
            if passed { outcome = "Passed" }
            else if failed { outcome = "Failed" }
            else if run.isNull { outcome = "Not run" }
            else if current && run["candidate_hash"] == candidate && run["status"] == "running" { outcome = "Running" }
            else { outcome = "No pass for this version" }
            return Verification(name: check["check_key"].text.isEmpty ? "Selected check" : check["check_key"].text,
                                outcome: outcome, passed: passed)
        }
        if !candidate.text.isEmpty {
            for kind in ["code", "final"] {
                let review = context.currentReview(kind)
                let verdict = review?["delivery_state"] == "finished" ? (review?["verdict"].text ?? "") : ""
                let pending = kind == "final" && !context.terminal && !context.reviewingResult &&
                    context.phase != "manager_handoff" && context.phase != "final_review"
                let outcome = review == nil ? (pending ? "Waiting for tests" : "Unconfirmed")
                    : (verdict.isEmpty ? "Pending" : desktopWords(verdict).capitalized)
                rows.append(Verification(name: kind == "code" ? "Code review" : "Final verification",
                                         outcome: outcome,
                                         passed: verdict == "approved"))
            }
        }
        return rows
    }
}
