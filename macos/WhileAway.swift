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
        let parts: [String] = [
            String(task["version"].number ?? -1), task["lifecycle"].text, task["attention"].text,
            ticket.status, attempt.id, attempt["phase"].text, attempt["candidate_hash"].text,
            run.id, run["stage"].text, run["result"].id, progress["reason_code"].text,
            progress["last_meaningful_at"].text, progress["last_meaningful_event"].text,
            task["permission_waiting"].flag ? "waiting" : "", task["task_access"]["state"].text
        ]
        return desktopDigest(parts.joined(separator: "\u{0}"))
    }

    func changes(_ tickets: [WorkspaceTicket]) -> [WorkspaceTicket] {
        tickets.filter { tasks[Self.key($0)] != Self.signature($0) }.sorted {
            if $0.awayRank != $1.awayRank { return $0.awayRank < $1.awayRank }
            let lhs = $0.lastActivity ?? .distantPast, rhs = $1.lastActivity ?? .distantPast
            if lhs != rhs { return lhs > rhs }
            return $0.id < $1.id
        }
    }

    func removed(_ tickets: [WorkspaceTicket]) -> Int {
        Set(tasks.keys).subtracting(tickets.map(Self.key)).count
    }
}

private extension WorkspaceTicket {
    var openWhileAway: Bool {
        task["lifecycle"].oneOf("ready", "in_progress", "validation", "awaiting_review")
    }

    var awayStatus: String {
        // An open provider process alone doesn't establish that work is progressing.
        guard lane == .running, task["progress"]["reason_code"] != "workflow.checks_held" else { return status }
        let stage = task["workflow"]["run"]["stage"].text
        let phase = stage.isEmpty ? task["active_attempt"]["phase"].text : stage
        return phase.isEmpty ? "In progress" : "Recorded step · " + desktopWords(phase)
    }

    var awayRank: Int {
        if column == .review { return 1 }
        if lane == .attention { return 0 }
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

struct WhileAwayButton: View {
    @ObservedObject var model: DesktopModel
    @State private var showing = false
    @State private var marker: AwayMarker?
    @State private var chosenProject = ""
    @State private var openedKey = ""

    private var project: J {
        model.state.row("projects", model.workspaceProjectID.isEmpty ? chosenProject : model.workspaceProjectID)
    }
    private var key: String {
        guard let identity = model.identity, !project.id.isEmpty else { return "" }
        return model.awayHistory.scope(identity, project)
    }
    private var tickets: [WorkspaceTicket] { model.workspaceIndex.byProject[project.id] ?? [] }
    private var count: Int { (marker?.changes(tickets).count ?? 0) + (marker?.removed(tickets) ?? 0) }
    private var available: Bool { !key.isEmpty && !model.readOnly && !model.workspaceIndex.restoreHeld }

    var body: some View {
        Group {
            if model.workspaceProjectID.isEmpty {
                Menu("While away") {
                    ForEach(model.state["projects"].items, id: \.id) { choice in
                        Button(choice["display_name"].text) {
                            guard let identity = model.identity, model.state.row("projects", choice.id) == choice else { return }
                            chosenProject = choice.id
                            let selectedKey = model.awayHistory.scope(identity, choice)
                            openedKey = selectedKey
                            marker = model.awayHistory.load(selectedKey)
                            showing = true
                        }
                    }
                }.fixedSize().disabled(model.readOnly || model.workspaceIndex.restoreHeld || model.state["projects"].items.isEmpty)
            } else {
                Button {
                    openedKey = key
                    marker = model.awayHistory.load(key)
                    showing = true
                } label: {
                    Label(count == 0 ? "While away" : "What changed (\(count))", systemImage: "clock.arrow.circlepath")
                }.desktopAction(.navigation).disabled(!available)
            }
        }
        .help("See what changed and which tasks are still open")
        .onAppear { marker = model.awayHistory.load(key) }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            marker = model.awayHistory.load(key)
        }
        .onChange(of: key) { value in
            if openedKey != value { showing = false }
            marker = model.awayHistory.load(value)
        }
        .sheet(isPresented: $showing) {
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
        guard let identity = model.identity, !project.id.isEmpty,
              model.workspaceProjectID == project.id || (model.queueFocus != nil && model.workspaceProjectID.isEmpty),
              !model.readOnly, !model.workspaceIndex.restoreHeld, model.page == .board || model.queueFocus != nil else { return false }
        return model.awayHistory.scope(identity, model.state.row("projects", project.id)) == key
    }

    var body: some View {
        let tickets = model.workspaceIndex.byProject[project.id] ?? []
        let changes = marker?.changes(tickets) ?? []
        let changedIDs = Set(changes.map(\.id))
        let reasons = Dictionary(QueuePreview(model: model, project: project).rows.map {
            ($0.id, $0.reason)
        }, uniquingKeysWith: { first, _ in first })
        let unfinished = tickets.filter { $0.openWhileAway && !changedIDs.contains($0.id) }
            .sorted { $0.awayRank < $1.awayRank }
        let removed = marker?.removed(tickets) ?? 0
        let revision = model.state["revision"].text
        VStack(alignment: .leading, spacing: studio.gap) {
            Text("While you were away").font(studio.title)
            Label(project["display_name"].text, systemImage: "folder").font(.headline).lineLimit(2)
            if !current {
                Text("Reconnect, then reopen the board to see changes.").foregroundColor(studio.colors.warning)
            } else if let marker {
                Text("Task changes since \(marker.date.formatted(date: .abbreviated, time: .shortened))")
                    .foregroundColor(.secondary)
                if changes.isEmpty && removed == 0 {
                    Text("No change in task status.").foregroundColor(.secondary)
                } else {
                    HStack {
                        StudioBadge("Needs you · \(changes.filter { $0.awayRank == 0 }.count)", .pending)
                        StudioBadge("Review · \(changes.filter { $0.column == .review }.count)")
                        StudioBadge("Done · \(changes.filter { $0.task["lifecycle"] == "done" }.count)", .success)
                    }
                }
            } else {
                Text("Choose Track from now to compare later. Switching apps or closing the window also sets a starting point.")
            }
            if current && (!changes.isEmpty || removed > 0 || !unfinished.isEmpty) {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        ForEach(changes) { ticket in
                            row(ticket, added: marker?.tasks[AwayMarker.key(ticket)] == nil,
                                revision: revision, queueReason: reasons[ticket.id])
                                .studioCard()
                        }
                        if removed > 0 {
                            Text("\(removed) no longer on this board. They may have been archived or deleted.")
                        }
                        if !unfinished.isEmpty {
                            Text(marker == nil ? "Open tasks" : "Still open · Unchanged status")
                                .font(.headline).accessibilityAddTraits(.isHeader)
                            ForEach(unfinished) { ticket in
                                row(ticket, added: false, revision: revision, queueReason: reasons[ticket.id]).studioCard()
                            }
                        }
                    }
                }.frame(maxHeight: 330)
            }
            Text("This compares task status on this Mac. It doesn’t start work, accept results or clear requests.")
                .font(.callout).foregroundColor(.secondary)
            if !error.isEmpty { Text(error).foregroundColor(studio.colors.bad) }
            HStack {
                Button("Close") { showing = false }.keyboardShortcut(.cancelAction).desktopAction(.secondary)
                Spacer()
                Button(marker == nil || changes.isEmpty && removed == 0 ? "Track from now" : "Mark as read") {
                    guard current, revision == model.state["revision"].text,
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

    private func row(_ ticket: WorkspaceTicket, added: Bool, revision: String, queueReason: String?) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Image(systemName: ticket.statusSymbol).foregroundColor(studio.colors.accent)
                .frame(width: studio.row, height: studio.row)
                .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: ticket.task["title"].text).font(.headline).lineLimit(2)
                Text(verbatim: (added ? "New · " : "") + ticket.awayStatus)
                Text(verbatim: ticket.runSummary).font(.callout).foregroundColor(studio.muted)
                if ticket.openWhileAway || ticket.lane == .attention {
                    let progress = ticket.task["progress"]
                    let reason = queueReason ?? progress["waiting_reason"].text
                    if !reason.isEmpty && reason != ticket.awayStatus {
                        Text(verbatim: reason).font(.callout).foregroundColor(.secondary).lineLimit(3)
                    }
                    if let date = progress["waiting_since"].timestampDate {
                        Text("Waiting since \(date.formatted(date: .abbreviated, time: .shortened))")
                            .font(.caption).foregroundColor(.secondary)
                    }
                }
            }
            Spacer()
            VStack(alignment: .trailing, spacing: 6) {
                if ticket.openWhileAway {
                    if let date = ticket.task["progress"]["last_meaningful_at"].timestampDate {
                        Text("Last step · \(date.formatted(date: .abbreviated, time: .shortened))")
                            .font(.caption).foregroundColor(.secondary)
                    }
                } else if !ticket.timestamp.isEmpty {
                    Text(ticket.timestamp).font(.caption).foregroundColor(.secondary)
                }
                Button(ticket.column == .review ? "Review result" : "Open task") {
                    guard current else { return }
                    showing = false
                    if model.queueFocus != nil {
                        model.openOverview(.inbox, revision: revision, project: project.id, task: ticket.id)
                    } else {
                        model.openBoardTicket(ticket, revision: revision)
                    }
                }.desktopAction(.navigation).disabled(model.busy)
            }
        }
    }
}
