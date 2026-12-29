import SwiftUI

enum RunRole {
    static let tripOrder = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]

    static func color(_ role: String) -> Color {
        switch role {
        case "manager", "final_verifier": return .purple
        case "explorer": return .blue
        case "plan_reviewer": return .orange
        case "implementer", "single_agent": return .teal
        case "code_reviewer": return .pink
        default: return .secondary
        }
    }

    static func symbol(_ role: String) -> String {
        switch role {
        case "manager": return "square.stack.3d.up"
        case "explorer": return "magnifyingglass"
        case "plan_reviewer": return "checklist"
        case "implementer", "single_agent": return "chevron.left.forwardslash.chevron.right"
        case "code_reviewer": return "eye"
        case "final_verifier": return "checkmark.seal"
        default: return "terminal"
        }
    }
}

private func attemptSessions(_ state: J, _ task: J) -> [J] {
    let attempt = task["active_attempt"].id
    guard !task.id.isEmpty, !attempt.isEmpty else { return [] }
    return state["active_sessions"].items.filter {
        $0["task_id"].text == task.id && $0["attempt_id"].text == attempt && $0["setup_operation_id"].isNull
    }
}

// The state snapshot describes each session's latest invocation. Its last update
// can be later than process exit, so these spans are observations, not runtime.
private struct SessionSpan: Identifiable {
    let session: J
    let start: Date?
    let end: Date?
    var id: String { session.id }
    var role: String { session["role"].text }
    var name: String { role.isEmpty ? "Agent" : desktopWords(role).capitalized }
    var status: String { desktopWords(session["status"].text).capitalized }

    init(_ session: J, snapshot: Date?) {
        self.session = session
        start = session["process_identity"]["observed_started_at"].timestampDate
        let updated = session["updated_at"].timestampDate
        let observation = session["status"] == "running" ? snapshot ?? updated : updated
        if let start, let observation, observation < start { end = nil }
        else { end = observation }
    }

    var span: String {
        guard let start, let end else { return "—" }
        let seconds = Int(end.timeIntervalSince(start))
        if seconds >= 3600 { return "\(seconds / 3600)h \(seconds / 60 % 60)m" }
        if seconds >= 60 { return "\(seconds / 60)m \(seconds % 60)s" }
        return seconds == 0 ? "<1s" : "\(seconds)s"
    }

    var detail: String {
        let from = start?.formatted(date: .abbreviated, time: .standard) ?? "Start time unavailable"
        let to = end?.formatted(date: .abbreviated, time: .standard) ?? "End time unavailable"
        return "\(name) · \(status) · \(id)\n\(from) – \(to)"
    }

    func action(repeated: Bool) -> String {
        let elapsed = span == "—" ? "Elapsed time unavailable" : "\(span) elapsed"
        let identity = repeated ? ", \(id.suffix(8)), \(start?.formatted() ?? "unknown start")" : ""
        return "\(name), \(status), \(elapsed)\(identity). Open session."
    }
}

@MainActor
struct RunTimeline: View {
    @Environment(\.studio) private var studio
    let state: J
    let task: J
    let selectedSessionID: String
    let onSelect: (String) -> Void

    var body: some View {
        let snapshot = state["generated_at"].timestampDate
        let decisions = state["decisions"].items.filter { $0["subject"]["task_id"] == task["id"] }
        let progress = QueueProgress(task: task, decisions: decisions)
        let rows = attemptSessions(state, task).map { SessionSpan($0, snapshot: snapshot) }.sorted {
            let lhs = RunRole.tripOrder.firstIndex(of: $0.role) ?? RunRole.tripOrder.count
            let rhs = RunRole.tripOrder.firstIndex(of: $1.role) ?? RunRole.tripOrder.count
            if lhs != rhs { return lhs < rhs }
            return ($0.start ?? .distantPast, $0.id) < ($1.start ?? .distantPast, $1.id)
        }
        let times = rows.flatMap { [$0.start, $0.end].compactMap { $0 } }
        let byRole = Dictionary(grouping: rows, by: \.role)
        let first = times.min()
        let last = times.max()
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label("Session timeline", systemImage: "chart.bar.xaxis").font(.headline)
                Spacer()
                if !rows.isEmpty {
                    Text(rows.count == 1 ? "1 session" : "\(rows.count) sessions")
                        .font(.callout).foregroundColor(.secondary)
                }
            }
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text("Current wait began · \(progress.waitingSince?.formatted() ?? "Unknown")")
                Text("Last confirmed progress · \(progress.date?.formatted() ?? "Unknown")")
                if progress.date != nil { Text(verbatim: progress.change) }
            }.font(studio.secondary)
            if rows.isEmpty {
                Text("No sessions recorded yet. Refresh after an agent starts.").foregroundColor(studio.muted)
            } else {
                VStack(spacing: 0) {
                    HStack(spacing: 8) {
                        Text("Agent").frame(width: 118, alignment: .leading)
                        if let first, let last {
                            Text(verbatim: tick(first, last))
                            Spacer(minLength: 0)
                            if first != last { Text(verbatim: tick(last, first)) }
                        } else { Spacer() }
                        Text("Elapsed").frame(width: 60, alignment: .trailing)
                    }
                    .font(.caption.weight(.semibold)).foregroundColor(studio.muted)
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(studio.colors.canvas)
                    Divider()
                    ForEach(rows) { row in
                        let repeated = (byRole[row.role]?.count ?? 0) > 1
                        Button { onSelect(row.id) } label: {
                            HStack(spacing: 8) {
                                HStack(spacing: 5) {
                                    Image(systemName: RunRole.symbol(row.role)).foregroundColor(RunRole.color(row.role))
                                        .frame(width: 16)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(verbatim: row.name).fontWeight(.medium)
                                        Text(verbatim: row.status).font(.caption2).foregroundColor(studio.muted)
                                        if repeated {
                                            Text(verbatim: String(row.id.suffix(8)))
                                                .font(.caption2).foregroundColor(.secondary)
                                        }
                                    }
                                }.frame(width: 118, alignment: .leading)
                                track(row, first: first, last: last)
                                Text(verbatim: row.span).font(.caption.monospacedDigit()).foregroundColor(.secondary)
                                    .frame(width: 60, alignment: .trailing)
                            }
                            .font(.callout).padding(.horizontal, 10).padding(.vertical, 6)
                            .frame(minHeight: studio.row)
                            .background(row.id == selectedSessionID ? studio.colors.soft : Color.clear)
                            .overlay(alignment: .leading) {
                                if row.id == selectedSessionID { Rectangle().fill(studio.colors.accent).frame(width: 3) }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).desktopIcon(row.action(repeated: repeated), help: "Open session\n" + row.detail)
                        .accessibilityAddTraits(row.id == selectedSessionID ? .isSelected : [])
                    }
                }
                .background(studio.colors.paper)
                .clipShape(RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(studio.border))
                HStack {
                    Text("Local time · Elapsed time can include sleep and waiting. Choose a row to open a session.")
                        .font(.caption).foregroundColor(.secondary)
                    DesktopHelp("Elapsed time", "Measured from the observed start to the last update, or to the latest refresh while running. A dash means a time is missing.")
                }
                StudioDisclosure("Session details") {
                    ForEach(rows) { row in
                        Text(verbatim: row.detail).font(.caption.monospaced()).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.font(.callout)
            }
        }
    }

    private func tick(_ date: Date, _ other: Date) -> String {
        let sameDay = Calendar.current.isDate(date, inSameDayAs: other)
        let short = abs(other.timeIntervalSince(date)) < 60
        return date.formatted(date: sameDay ? .omitted : .abbreviated, time: short ? .standard : .shortened)
    }

    private func track(_ row: SessionSpan, first: Date?, last: Date?) -> some View {
        GeometryReader { geometry in
            let width = geometry.size.width
            let color = RunRole.color(row.role)
            ZStack(alignment: .leading) {
                Capsule().fill(Color.secondary.opacity(0.08)).frame(height: 3)
                if let first, let last, let point = row.start ?? row.end {
                    let range = max(last.timeIntervalSince(first), 0.001)
                    let x = width * point.timeIntervalSince(first) / range
                    let length = width * (row.end ?? point).timeIntervalSince(point) / range
                    if length > 5 {
                        RoundedRectangle(cornerRadius: 4).fill(color.opacity(0.78)).frame(width: length, height: 14)
                            .offset(x: x)
                    } else {
                        Circle().fill(color).frame(width: 6, height: 6).offset(x: max(0, min(width - 6, x - 3)))
                    }
                }
            }.frame(maxHeight: .infinity)
        }.frame(height: 19)
    }
}

@MainActor
struct RecentSessionActivity: View {
    @Environment(\.studio) private var studio
    let state: J
    let task: J

    private struct Event {
        let time: Date
        let title: String
        let role: String
    }

    private var events: [Event] {
        let attempt = task["active_attempt"].id
        guard !attempt.isEmpty else { return [] }
        var result = [Event]()
        func add(_ timestamp: J, _ title: String, role: String = "") {
            guard let time = timestamp.timestampDate else { return }
            result.append(Event(time: time, title: title, role: role))
        }
        for session in attemptSessions(state, task) {
            let role = session["role"].text
            let name = desktopWords(role).capitalized
            let turn = session["native_turn"]
            let report = session["latest_invocation_report"]
            add(session["process_identity"]["observed_started_at"], "\(name) started", role: role)
            add(turn["accepted_at"], "\(name) received the request", role: role)
            add(turn["failure"]["observed_at"], "\(name) reported a provider error", role: role)
            add(report["created_at"], "\(name) reported \(desktopWords(report["outcome"].text))", role: role)
        }
        for item in state["guidance"].items where item["attempt_id"].text == attempt {
            add(item["created_at"], "Manager guidance recorded · " + desktopWords(item["state"].text), role: "manager")
        }
        for item in state["checks"].items where item["attempt_id"].text == attempt {
            add(item["finished_at"], item["suite_name"].text + " · " + desktopWords(item["status"].text))
        }
        for item in task["snapshots"].items where item["attempt_id"].text == attempt {
            add(item["created_at"], desktopWords(item["kind"].text).capitalized + " files saved")
        }
        return result.sorted { $0.time > $1.time }
    }

    var body: some View {
        let recent = events.prefix(8)
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Recent activity").font(.headline)
                Spacer()
                Text("Local time").font(.caption).foregroundColor(.secondary)
            }
            let attempt = task["active_attempt"].id
            let count = state["guidance_counts"][attempt]["active"].number ?? 0
            let shown = state["guidance"].items.filter { $0["attempt_id"].text == attempt && $0.activeGuidance }.count
            if count > Int64(shown) {
                Text("\(count) pending messages. Open Messages to the Manager to review all of them.")
            } else if recent.isEmpty { Text("No recent activity. View earlier work in History.").foregroundColor(studio.muted) }
            ForEach(recent.indices, id: \.self) { index in
                let item = recent[index]
                HStack(alignment: .center, spacing: studio.gap) {
                    Text(verbatim: item.time.formatted(
                        date: Calendar.current.isDateInToday(item.time) ? .omitted : .abbreviated, time: .shortened
                    )).font(.caption.monospacedDigit()).foregroundColor(.secondary)
                        .frame(minWidth: 64, alignment: .leading)
                        .help(item.time.formatted(date: .complete, time: .standard))
                    Image(systemName: item.role.isEmpty ? "clock" : RunRole.symbol(item.role))
                        .foregroundColor(studio.colors.accent)
                        .frame(width: studio.row, height: studio.row)
                        .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: 9))
                    Text(verbatim: item.title).font(.callout)
                }
            }
        }
    }
}
