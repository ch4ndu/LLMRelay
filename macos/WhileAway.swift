import SwiftUI

// Keep only comparison keys and time on this Mac. All titles, actions and
// evidence shown in the summary come from the current project snapshot.
struct AwayMarker: Codable, Equatable {
    let date: Date
    let tasks: [String: String]
    let pinned: Bool

    init(_ tickets: [WorkspaceTicket], date: Date, pinned: Bool = false) {
        self.date = date
        self.pinned = pinned
        tasks = Dictionary(tickets.map { (Self.key($0), Self.signature($0)) },
                           uniquingKeysWith: { _, new in new })
    }

    static func key(_ ticket: WorkspaceTicket) -> String { desktopDigest(ticket.id) }

    private static func signature(_ ticket: WorkspaceTicket) -> String {
        let task = ticket.task, attempt = task["active_attempt"], run = task["workflow"]["run"]
        let progress = task["progress"]
        // Exclude transient CLI output and poll times. A change in a permission
        // or decision matters even when the task stays in the same column.
        let bindings = ticket.attentionItems.compactMap { item -> String? in
            let target = item["target"]
            var pins = [item["id"], target]
            if target["kind"] == "session", let session = ticket.sessions.first(where: {
                $0["id"] == target["session_id"] && $0.matches(target, "role_generation_id", "attempt_id")
            }) {
                pins.append(session["transcript_epoch"])
                if item.id.hasPrefix("native_prompt:") { pins.append(session["native_prompt"]["hook_event_id"]) }
                if item["action"]["kind"] == "answer_question" { pins.append(session["latest_invocation_report"]["id"]) }
            }
            if target["attempt_id"].present, target["attempt_id"] == run["attempt_id"],
               target["kind"] == "attempt" || item["action"]["kind"] == "answer_question" {
                pins.append(run["result"]["id"])
            }
            return DesktopActivation.digest(.array(pins))
        }
        let parts: [String] = [
            String(task["version"].number ?? -1), task["lifecycle"].text, task["attention"].text,
            bindings.isEmpty || task["lifecycle"] == "ending" ? ticket.status : "",
            attempt.id, attempt["phase"].text, attempt["candidate_hash"].text,
            run.id, run["stage"].text, run["result"].id, progress["reason_code"].text,
            progress["last_meaningful_at"].text, progress["last_meaningful_event"].text,
            task["permission_waiting"].flag ? "waiting" : "", task["task_access"]["state"].text
        ]
        let access = task["task_access"]
        let permission = access.limitedAccess || access.pendingLocalDecision
            ? [access["status"]["state"].text, access["status"]["reason"].text, access["pending_decision"]["grant_id"].text] : []
        return desktopDigest((parts + permission + Set(bindings).sorted()).joined(separator: "\u{0}"))
    }

    func changes(_ tickets: [WorkspaceTicket]) -> [WorkspaceTicket] {
        tickets.filter { tasks[Self.key($0)] != Self.signature($0) }
    }

    func removed(_ tickets: [WorkspaceTicket]) -> Int {
        Set(tasks.keys).subtracting(tickets.map(Self.key)).count
    }
}

private extension TaskAttention {
    func awayOrder(_ tickets: [WorkspaceTicket], newestFirst: Bool) -> [WorkspaceTicket] {
        let actions = tickets.filter { $0.attentionCount > 0 || $0.column == .review }
        let ranks = Dictionary(actions.map { ($0.id, rank($0.attentionItems.first ?? .null, ticket: $0)) },
                               uniquingKeysWith: { first, _ in first })
        return tickets.sorted {
            if $0.awayRank != $1.awayRank { return $0.awayRank < $1.awayRank }
            if let lhs = ranks[$0.id], let rhs = ranks[$1.id], lhs != rhs { return lhs < rhs }
            if $0.column != .done {
                let lhs = $0.task["priority"].number ?? 0, rhs = $1.task["priority"].number ?? 0
                if lhs != rhs { return lhs > rhs }
            }
            guard newestFirst else { return false }
            let lhs = $0.lastActivity ?? .distantPast, rhs = $1.lastActivity ?? .distantPast
            if lhs != rhs { return lhs > rhs }
            return $0.id < $1.id
        }
    }
}

private extension WorkspaceTicket {
    var openWhileAway: Bool {
        attentionCount > 0 || column == .review || (lane == .queued && task["lifecycle"] == "done") ||
            task["lifecycle"].oneOf("ready", "in_progress", "validation", "awaiting_review", "ending", "held")
    }

    var awayRank: Int {
        if column == .review { return 1 }
        if attentionCount > 0 { return 0 }
        if column == .done { return 2 }
        return 3
    }
}

struct AwayHistory {
    let defaults: UserDefaults
    init(defaults: UserDefaults = .standard) { self.defaults = defaults }

    func scope(_ identity: DesktopIdentity, _ project: J) -> String {
        // A service restart may change its boot ID. The data folder and the
        // registered repository identify the same board across boots.
        let binding = [identity.instanceKey, project.id, project["repository_identity"].text]
        return "away.v1." + desktopDigest(binding.joined(separator: "\u{0}"))
    }

    func load(_ key: String) -> AwayMarker? {
        guard let data = defaults.data(forKey: key) else { return nil }
        return try? PropertyListDecoder().decode(AwayMarker.self, from: data)
    }

    @discardableResult
    func save(_ tickets: [WorkspaceTicket], key: String, date: Date = Date(), explicit: Bool = false) -> Bool {
        if !explicit, let previous = load(key) {
            // Repeated window/app resign events must never consume unread changes.
            guard !previous.pinned, previous.tasks == AwayMarker(tickets, date: date).tasks else { return false }
        }
        let next = AwayMarker(tickets, date: date, pinned: explicit)
        guard let data = try? PropertyListEncoder().encode(next) else { return false }
        defaults.set(data, forKey: key)
        return load(key) == next
    }
}

@MainActor
extension DesktopModel {
    func noteLeavingWorkspace() {
        guard let identity, !state.isNull, !readOnly, !workspaceIndex.restoreHeld else { return }
        for project in state["projects"].items where !project.id.isEmpty && !project["archived"].flag {
            let key = awayHistory.scope(identity, project)
            awayHistory.save(workspaceIndex.byProject[project.id] ?? [], key: key)
        }
    }
}

@MainActor
struct WhileAwayButton: View {
    @ObservedObject var model: DesktopModel
    @State private var showing = false
    @State private var marker: AwayMarker?
    @State private var chosenProject = ""
    @State private var openedKey = ""
    @State private var counts = [String: Int]()

    private var project: J {
        model.state.row("projects", model.workspaceProjectID.isEmpty ? chosenProject : model.workspaceProjectID)
    }
    private var key: String {
        guard let identity = model.identity, !project.id.isEmpty else { return "" }
        return model.awayHistory.scope(identity, project)
    }
    private var available: Bool { model.identity != nil && !model.readOnly && !model.workspaceIndex.restoreHeld }

    private func refreshCounts() {
        guard let identity = model.identity else { counts = [:]; return }
        var updates = [String: Int]()
        for choice in model.state["projects"].items where model.workspaceProjectID.isEmpty || choice.id == model.workspaceProjectID {
            let key = model.awayHistory.scope(identity, choice)
            guard let baseline = model.awayHistory.load(key) else { continue }
            let tickets = model.workspaceIndex.byProject[choice.id] ?? []
            updates[choice.id] = baseline.changes(tickets).count + baseline.removed(tickets)
        }
        counts = updates
    }

    private func open(_ choice: J, from origin: DesktopBinding) {
        guard available, origin == model.binding, let identity = model.identity, !choice.id.isEmpty,
              model.workspaceProjectID.isEmpty || model.workspaceProjectID == choice.id,
              model.state.row("projects", choice.id) == choice else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        chosenProject = choice.id
        openedKey = model.awayHistory.scope(identity, choice)
        marker = model.awayHistory.load(openedKey)
        showing = true
    }

    var body: some View {
        let origin = model.binding
        let choice = project
        let count = model.workspaceProjectID.isEmpty ? counts.values.reduce(0, +) : (counts[choice.id] ?? 0)
        let tracked = model.workspaceProjectID.isEmpty ? !counts.isEmpty : counts[choice.id] != nil
        let queueTitle = tracked ? "While away (\(count))" : "While away"
        Group {
            if model.workspaceProjectID.isEmpty {
                Menu(queueTitle) {
                    ForEach(model.state["projects"].items, id: \.id) { project in
                        let suffix = counts[project.id].map { " (\($0))" } ?? " · No starting point"
                        Button(project["display_name"].text + suffix) {
                            open(project, from: origin)
                        }
                    }
                }
                .accessibilityHint("Counts include projects with a starting point on this Mac.")
                .disabled(!available || model.state["projects"].items.isEmpty)
            } else {
                let boardTitle = count == 0 ? "While away" : "What changed (\(count))"
                let title = model.queueFocus == nil ? boardTitle : queueTitle
                Button { open(choice, from: origin) } label: {
                    Label(title, systemImage: "clock.arrow.circlepath")
                }.desktopAction(.navigation).disabled(!available || key.isEmpty)
            }
        }
        .help("See what changed and which tasks are still open")
        .onAppear(perform: refreshCounts)
        .onChange(of: model.taskListScope + [origin.freshness.uuidString, origin.revision]) { _ in refreshCounts() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            refreshCounts()
            marker = model.awayHistory.load(key)
        }
        .onChange(of: key) { value in
            if openedKey != value { showing = false }
            marker = model.awayHistory.load(value)
        }
        .sheet(isPresented: $showing, onDismiss: refreshCounts) {
            AwaySummary(model: model, key: openedKey, project: project, marker: $marker, showing: $showing).desktopDialog()
        }
    }
}

private struct AwaySummary: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let key: String
    let project: J
    @Binding var marker: AwayMarker?
    @Binding var showing: Bool
    @State private var error = ""

    private var current: Bool {
        guard let identity = model.identity, !project.id.isEmpty, model.state.row("projects", project.id) == project,
              model.workspaceProjectID == project.id || (model.queueFocus != nil && model.workspaceProjectID.isEmpty),
              !model.readOnly, !model.workspaceIndex.restoreHeld, model.page == .board || model.queueFocus != nil else { return false }
        return model.awayHistory.scope(identity, model.state.row("projects", project.id)) == key
    }

    var body: some View {
        let tickets = model.workspaceIndex.byProject[project.id] ?? []
        let attention = TaskAttention(state: model.state, tickets: tickets, preview: QueuePreview(model: model, project: project))
        let changes = attention.awayOrder(marker?.changes(tickets) ?? [], newestFirst: true)
        let changedIDs = Set(changes.map(\.id))
        let unfinished = attention.awayOrder(tickets.filter { $0.openWhileAway && !changedIDs.contains($0.id) },
                                             newestFirst: false)
        let removed = marker?.removed(tickets) ?? 0
        let origin = model.binding
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("While you were away").font(studio.title)
            Label(project["display_name"].text, systemImage: "folder").font(studio.body.weight(.semibold)).lineLimit(2)
            if !current {
                Text("Reconnect, then reopen the board to see changes.").foregroundColor(studio.colors.warning)
            } else if let marker {
                Text("Task changes since \(marker.date.formatted(date: .abbreviated, time: .shortened))")
                    .foregroundColor(studio.muted)
                if changes.isEmpty && removed == 0 {
                    Text("No change in task status.").foregroundColor(studio.muted)
                } else {
                    HStack {
                        StudioBadge("Needs you · \(changes.filter { $0.awayRank == 0 }.count)", .pending)
                        StudioBadge("Review · \(changes.filter { $0.column == .review }.count)")
                        StudioBadge("Completed locally · \(changes.filter { $0.task["lifecycle"] == "done" && $0.lane == .done }.count)", .success)
                    }
                }
            } else {
                Text("Choose Track from now to compare later. Switching apps or closing the window also sets a starting point.")
            }
            if current && (!changes.isEmpty || removed > 0 || !unfinished.isEmpty) {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: studio.gap) {
                        ForEach(changes) { ticket in
                            row(ticket, added: marker?.tasks[AwayMarker.key(ticket)] == nil,
                                origin: origin, reason: attention.reason(for: ticket))
                                .studioCard()
                        }
                        if removed > 0 {
                            Text("\(removed) no longer on this board. They may have been archived or deleted.")
                        }
                        if !unfinished.isEmpty {
                            Text(marker == nil ? "Open tasks" : "Still open · Unchanged status")
                                .font(studio.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
                            ForEach(unfinished) { ticket in
                                row(ticket, added: false, origin: origin, reason: attention.reason(for: ticket)).studioCard()
                            }
                        }
                    }
                }.frame(maxHeight: 330)
            }
            Text("This compares task status on this Mac. It doesn’t start work, accept results or clear requests.")
                .font(studio.secondary).foregroundColor(studio.muted)
            if !error.isEmpty { Text(error).foregroundColor(studio.colors.bad) }
            HStack {
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction).desktopAction(.secondary)
                Spacer()
                Button(marker == nil || changes.isEmpty && removed == 0 ? "Track from now" : "Mark as read") {
                    guard current, origin == model.binding, marker == model.awayHistory.load(key),
                          model.awayHistory.save(tickets, key: key, explicit: true) else {
                        error = "Couldn’t save the starting point. Reopen the summary and try again."
                        return
                    }
                    self.marker = model.awayHistory.load(key)
                    showing = false
                }.desktopAction(.primary).disabled(!current)
            }
        }.padding(studio.inset).frame(width: 580, alignment: .leading)
    }

    private func row(_ ticket: WorkspaceTicket, added: Bool, origin: DesktopBinding, reason: String?) -> some View {
        let revision = origin.revision
        return HStack(alignment: .top, spacing: studio.gap) {
            Image(systemName: ticket.statusSymbol).foregroundColor(ticket.lane == .attention ? studio.colors.warning : studio.colors.accent)
                .frame(width: studio.row, height: studio.row)
                .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: ticket.task["title"].text).font(studio.body.weight(.semibold)).lineLimit(2)
                Text(verbatim: (added ? "New · " : "") + ticket.status)
                if !ticket.attentionItems.isEmpty {
                    Text("Needs you · \(ticket.attentionItems.count) outstanding")
                }
                Text(verbatim: ticket.runSummary + " · " + ticket.workflow + " · " + ticket.task.prioritySummary)
                    .font(studio.secondary).foregroundColor(studio.muted)
                if ticket.openWhileAway || ticket.lane == .attention {
                    let progress = ticket.task["progress"]
                    if let reason, !reason.isEmpty && !ticket.status.contains(reason) {
                        Text(verbatim: reason).font(studio.secondary).foregroundColor(studio.colors.text)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    if let date = progress["waiting_since"].timestampDate {
                        Text("Waiting since \(date.formatted(date: .abbreviated, time: .shortened))")
                            .font(studio.secondary).foregroundColor(studio.muted)
                    }
                }
            }
            Spacer()
            VStack(alignment: .trailing, spacing: studio.rowGap) {
                if ticket.openWhileAway {
                    if let date = ticket.task["progress"]["last_meaningful_at"].timestampDate {
                        Text("Last step · \(date.formatted(date: .abbreviated, time: .shortened))")
                            .font(studio.secondary).foregroundColor(studio.muted)
                    }
                } else if !ticket.timestamp.isEmpty {
                    Text(ticket.timestamp).font(studio.secondary).foregroundColor(studio.muted)
                }
                if ticket.attentionItems.count > 1 {
                    Button("Needs you") {
                        guard current, origin == model.binding else { return }
                        model.openQueue(project: project.id)
                        guard model.workspaceProjectID == project.id, model.queueFocus == .list else { return }
                        model.selectInitialRequest = false
                        model.ticketFilters.queue = QueueFilters(search: ticket.id, status: .needsYou)
                        showing = false
                    }.desktopAction(.navigation).disabled(model.busy)
                }
                Button(ticket.column == .review ? "Review result" : "Open task") {
                    guard current, origin == model.binding else { return }
                    showing = false
                    if model.queueFocus != nil {
                        model.openOverview(.inbox, revision: revision, project: project.id, task: ticket.id)
                    } else {
                        model.openBoardTicket(ticket, revision: revision)
                    }
                }.desktopAction(.navigation).disabled(model.busy)
                    .accessibilityLabel(Text(verbatim: (ticket.column == .review ? "Review result for " : "Open task ") + ticket.task["title"].text))
            }
        }
    }
}
