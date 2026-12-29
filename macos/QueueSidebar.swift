import SwiftUI

@MainActor
struct QueueSidebar: View {
    @ObservedObject var model: DesktopModel
    let rows: [QueueEntry]
    let total: Int
    let selected: QueueEntry?
    @Binding var hidden: Bool
    let origin: DesktopBinding
    @Environment(\.studio) private var studio
    @FocusState private var searching: Bool
    @State private var collapsed = Set<QueueGroup>()

    private var filters: QueueFilters { model.ticketFilters.queue }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            tools
            TimelineView(.everyMinute) { clock in list(at: clock.date) }
            Divider()
            WhileAwayButton(model: model)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, studio.inset).padding(.vertical, studio.rowGap)
        }
        .background(studio.colors.canvas)
        .onAppear {
            guard origin == model.binding, origin.queue == .list, origin.task.isEmpty, model.message.isEmpty,
                  let first = rows.first, first.group == .needsYou else { return }
            select(first)
        }
    }

    private var tools: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack(spacing: studio.gap) {
                TextField("Find projects, tasks or IDs", text: $model.ticketFilters.queue.search)
                    .textFieldStyle(.roundedBorder).desktopFind($searching)
                Menu {
                    Picker("Status", selection: $model.ticketFilters.queue.status) {
                        Text("All statuses").tag(nil as QueueGroup?)
                        ForEach(QueueGroup.allCases, id: \.self) { group in
                            Text(group.rawValue).tag(Optional(group))
                        }
                    }
                    Picker("Priority", selection: $model.ticketFilters.queue.priority) {
                        Text("All priorities").tag(nil as Int64?)
                        Text("High").tag(Optional(Int64(1)))
                        Text("Normal").tag(Optional(Int64(0)))
                        Text("Low").tag(Optional(Int64(-1)))
                    }
                    Picker("Workflow", selection: $model.ticketFilters.queue.workflow) {
                        Text("All workflows").tag("")
                        Text("Single agent").tag("Single agent")
                        Text("TRIP").tag("TRIP")
                    }
                    Divider()
                    Button("Clear filters") { model.ticketFilters.queue = QueueFilters() }
                } label: {
                    Image(systemName: filters == QueueFilters() ? "line.3.horizontal.decrease.circle" : "line.3.horizontal.decrease.circle.fill")
                        .font(studio.body.weight(.semibold))
                }.menuStyle(.borderlessButton).fixedSize().desktopIcon("Filter queue")
            }
            HStack(spacing: studio.gap) {
                Text("\(rows.count) of \(total)").monospacedDigit().foregroundColor(studio.muted)
                    .accessibilityLabel("Showing \(rows.count) of \(total) queue items")
                Spacer(minLength: 0)
                if filters != QueueFilters() {
                    Button("Clear") { model.ticketFilters.queue = QueueFilters() }
                        .desktopAction(.navigation).accessibilityLabel("Clear queue filters")
                }
            }.font(studio.secondary)
        }.padding(.horizontal, studio.inset).padding(.top, studio.gap)
    }

    private func list(at now: Date) -> some View {
        let groups = Dictionary(grouping: rows, by: \.group)
        let revealed = selected.flatMap { collapsed.contains($0.group) ? nil : $0 }
        return ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: studio.rowGap) {
                    ForEach(QueueGroup.allCases, id: \.self) { group in
                        let items = groups[group] ?? []
                        header(group, count: items.count)
                        if !collapsed.contains(group) {
                            ForEach(items) { row in
                                QueueRow(row: row, selected: row.focus == selected?.focus, now: now) { select(row) }
                                    .id(row.id)
                            }
                        }
                    }
                    if rows.isEmpty {
                        Text("No items in this view.").foregroundColor(studio.muted).padding(.top, studio.gap)
                    }
                }.padding(.horizontal, studio.rowGap).padding(.bottom, studio.inset)
            }
            .onAppear {
                if let revealed, revealed.focus == model.queueFocus { reader.scrollTo(revealed.id) }
            }
            .onChange(of: selected?.focus) { focus in
                guard let selected, origin == model.binding, focus == model.queueFocus else { return }
                collapsed.remove(selected.group)
                hidden = false
            }
            // A direct route into a closed group must mount its rows before scrolling.
            .onChange(of: revealed?.focus) { focus in
                if let revealed, focus == model.queueFocus { reader.scrollTo(revealed.id) }
            }
        }
    }

    private func header(_ group: QueueGroup, count: Int) -> some View {
        let closed = collapsed.contains(group)
        return Button {
            if closed { collapsed.remove(group) } else { collapsed.insert(group) }
        } label: {
            HStack(spacing: studio.rowGap) {
                Image(systemName: closed ? "chevron.right" : "chevron.down").font(studio.secondary)
                Text(group.rawValue).font(studio.body.weight(.semibold))
                Spacer(minLength: 0)
                Text("\(count)").font(studio.secondary.monospacedDigit())
            }
            .foregroundColor(studio.muted).padding(.horizontal, studio.gap)
            .frame(minHeight: studio.row).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(.isHeader)
        .accessibilityLabel(Text("\(group.rawValue), \(count)"))
        .accessibilityValue(closed ? "Collapsed" : "Expanded")
    }

    private func select(_ row: QueueEntry) {
        guard origin == model.binding, filters.matches(row), row.belongs(to: model.workspaceProjectID),
              let current = model.queueEntries.first(where: { $0.focus == row.focus }),
              current.identity == row.identity, current.projectID == row.projectID, current.taskID == row.taskID,
              current.group == row.group, current.item == row.item, filters.matches(current) else {
            model.showError(DesktopError.stale.localizedDescription)
            return
        }
        model.selectQueueEntry(current, revision: origin.revision)
    }
}

private struct QueueRow: View {
    let row: QueueEntry
    let selected: Bool
    let now: Date
    let select: () -> Void
    @Environment(\.studio) private var studio
    @FocusState private var focused: Bool
    @State private var hovered = false

    private var advisory: String? { row.ticket?.targetNotice.targetAdvisory }
    private var decision: Bool { row.group == .needsYou }
    private var expanded: Bool { focused || studio.textScale > 1 }
    private var dense: Bool { studio.density == .dense && !expanded }
    private var owner: String { row.project["display_name"].text }
    private var expired: Bool { row.deadline.map { $0 <= now } ?? false }

    private var time: Date? {
        if case .providerCheck = row.focus { return row.item["updated_at"].timestampDate }
        return row.requestDate ?? row.ticket?.lastActivity
    }

    private var status: String {
        if expired { return "Permission expired · Check for a new request" }
        switch row.focus {
        case .request:
            switch row.item["action"]["kind"].text {
            case "review_plan":
                switch row.item["target"]["phase"].text {
                case "awaiting_implementation_authorization": return "Allow file changes"
                case "awaiting_plan_approval": return row.summary
                default: return "Review plan"
                }
            case "review_result": return row.item["target"]["phase"] == "awaiting_checks" ? "Review checks" : "Review result"
            case "answer_question": return "Answer question"
            default: return row.summary
            }
        case .live: return "Live · " + row.summary
        case .task: return row.ticket?.status ?? row.summary
        default: return row.summary
        }
    }

    private var reason: String {
        switch row.focus {
        case .request: return expired ? "" : row.item["reason"].text
        case .providerCheck: return row.item["reason"].text
        case .live: return row.ticket?.task["progress"]["waiting_reason"].text ?? ""
        default: return row.waitReason ?? ""
        }
    }

    private var action: String? {
        if !decision {
            if dense, case .providerCheck = row.focus { return status }
            if case .live = row.focus, row.ticket?.lane == .attention, !reason.isEmpty { return reason }
            return row.waitReason
        }
        let prefix = row.requestNumber.map { "\($0) · " } ?? ""
        if row.waitReason != nil || row.item["category"].oneOf("blocked", "compatibility", "recovery"),
           !reason.isEmpty && reason != status {
            return prefix + status + " · " + reason
        }
        return prefix + status
    }

    private var details: [String] {
        var parts = [String]()
        if owner != row.title { parts.append(owner) }
        if let number = row.requestNumber { parts.append("Request \(number)") }
        parts.append(status)
        if let advisory { parts.append(advisory) }
        if row.group != .done && !status.contains(row.summary) { parts.append(row.summary) }
        if !reason.isEmpty && reason != status && !row.summary.contains(reason) { parts.append(reason) }
        if let ticket = row.ticket { parts.append(ticket.task.prioritySummary) }
        if let time {
            let label = row.requestDate == nil ? "Last activity" : "Requested"
            parts.append(label + " " + time.formatted(date: .abbreviated, time: .standard))
        }
        return parts.filter { !$0.isEmpty }
    }

    private var background: Color {
        if decision { return studio.colors.decision.opacity(selected ? 1 : hovered ? 0.85 : 0.58) }
        return studio.colors.selection.opacity(selected ? 0.14 : hovered ? 0.08 : 0)
    }

    private var symbol: String {
        switch row.group {
        case .needsYou: return "exclamationmark.circle.fill"
        case .running: return "play.circle"
        case .waiting: return "clock"
        case .done: return "checkmark.circle"
        }
    }

    private var markerColor: Color {
        if studio.increased { return studio.colors.text }
        if decision { return studio.colors.decisionDot ?? studio.colors.warning }
        return row.group == .running ? studio.colors.running : studio.muted
    }

    var body: some View {
        let info = details
        let lines = [row.group.rawValue, row.title] + info
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        return Button(action: select) {
            HStack(alignment: .firstTextBaseline, spacing: studio.rowGap) {
                Image(systemName: symbol).font(studio.secondary).foregroundColor(markerColor)
                VStack(alignment: .leading, spacing: studio.rowGap / 2) {
                    heading
                    if expanded {
                        Text(verbatim: info.joined(separator: " · ")).fixedSize(horizontal: false, vertical: true)
                    } else {
                        if let advisory {
                            Text(verbatim: advisory).font(studio.secondary).foregroundColor(studio.colors.warning)
                                .lineLimit(2).fixedSize(horizontal: false, vertical: true)
                        }
                        if !dense { metadata }
                        if let action {
                            Text(verbatim: action).font(studio.secondary.weight(.medium))
                                .lineLimit(2).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }.font(studio.secondary)
            }
            .multilineTextAlignment(.leading)
            .padding(.horizontal, studio.gap).padding(.vertical, studio.rowGap)
            .frame(maxWidth: .infinity, minHeight: studio.metrics.taskRowHeight, alignment: .leading)
            .background(background)
            .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 2) } }
            .clipShape(shape)
            .overlay(shape.stroke(focused ? Color(nsColor: .keyboardFocusIndicatorColor) : .clear, lineWidth: 2))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focused).onHover { hovered = $0 }
        .accessibilityLabel(Text(verbatim: lines.joined(separator: ", ")))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityHint("Show details in Queue")
        .help(Text(verbatim: lines.joined(separator: "\n")))
    }

    private var heading: some View {
        HStack(alignment: .firstTextBaseline, spacing: studio.rowGap) {
            Text(verbatim: row.title).font(studio.body.weight(.semibold)).lineLimit(expanded ? nil : 1)
            if dense { project }
            Spacer(minLength: 0)
            if dense { priority }
            if let time {
                Text(verbatim: time.formatted(.relative(presentation: .numeric, unitsStyle: .narrow)))
                    .monospacedDigit().foregroundColor(studio.muted).fixedSize()
            }
        }
    }

    private var metadata: some View {
        HStack(alignment: .firstTextBaseline, spacing: studio.rowGap) {
            project
            if !decision && row.waitReason != status {
                Text(verbatim: status).lineLimit(1)
            }
            Spacer(minLength: 0)
            priority
        }
    }

    @ViewBuilder private var project: some View {
        if !owner.isEmpty && owner != row.title {
            Text(verbatim: owner).lineLimit(1).foregroundColor(studio.muted)
        }
    }

    @ViewBuilder private var priority: some View {
        if let ticket = row.ticket {
            let label = ticket.task["priority"].number.map(priorityLabel) ?? "Priority unavailable"
            HStack(spacing: 2) {
                Image(systemName: "flag")
                Text(verbatim: label).fixedSize(horizontal: false, vertical: true)
            }.font(studio.secondary.weight(.medium)).foregroundColor(studio.muted)
        }
    }
}
