import SwiftUI

private struct QueueSelection: Equatable {
    let focus: QueueFocus
    let group: QueueGroup
    let scope: String
}

@MainActor
private struct QueueSearchFocus: NSViewRepresentable {
    let model: DesktopModel
    let request: QueueFindRequest?
    let focus: () -> Void

    final class Field: NSView {
        var pending: (() -> Void)?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window != nil { scheduleFocus() }
        }

        override func layout() {
            super.layout()
            scheduleFocus()
        }

        func scheduleFocus() {
            guard pending != nil else { return }
            DispatchQueue.main.async { [weak self] in self?.pending?() }
        }
    }

    func makeNSView(context: Context) -> Field { Field() }

    func updateNSView(_ view: Field, context: Context) {
        view.pending = nil
        guard let request, context.environment.isEnabled else { return }
        view.pending = { [weak view] in
            guard let view, let window = view.window, !view.isHiddenOrHasHiddenAncestor, !view.visibleRect.isEmpty else { return }
            view.pending = nil
            guard model.queueFind?.id == request.id else { return }
            defer { model.queueFind = nil }
            guard request.current(model, in: window) else { return }
            focus()
        }
        view.scheduleFocus()
    }
}

@MainActor
struct QueueSidebar: View {
    @ObservedObject var model: DesktopModel
    let rows: [QueueEntry]
    let nextRequests: [String: QueueEntry]
    let total: Int
    let selected: QueueEntry?
    let overview: Bool
    @Binding var hidden: Bool
    let origin: DesktopBinding
    @Environment(\.studio) private var studio
    @FocusState private var searching: Bool
    @State private var collapsed = Set<QueueGroup>()

    private var filters: QueueFilters { model.ticketFilters.queue }
    private var scope: String {
        if model.workspaceProjectID.isEmpty { return "All projects" }
        return model.state.row("projects", model.workspaceProjectID)["display_name"].text + " and service notices"
    }

    var body: some View {
        let deadlines = Set(rows.compactMap { $0.ownerRow(nextRequests).deadline }).sorted()
        VStack(alignment: .leading, spacing: 0) {
            tools
            TimelineView(.everyMinute) { _ in
                TimelineView(.explicit([Date.distantPast] + deadlines)) { _ in list(at: Date()) }
            }
            Divider()
            WhileAwayButton(model: model)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, studio.inset).padding(.vertical, studio.rowGap)
        }
        .background(studio.colors.canvas)
        .onChange(of: model.queueFind?.id) { id in
            if id != nil { hidden = false }
        }
        .onAppear {
            if model.queueFind != nil { hidden = false }
            guard model.selectInitialRequest else { return }
            model.selectInitialRequest = false
            // Folio opens on the full list. Consuming the request here stops a later style change from selecting it.
            guard studio.reading == nil, origin == model.binding, origin.queue == .list, origin.task.isEmpty, model.message.isEmpty,
                  model.terminalOwner.isEmpty, let first = rows.first(where: { $0.group == .needsYou }) else { return }
            select(first)
        }
    }

    private var tools: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            if studio.reading != nil {
                HStack(alignment: .firstTextBaseline, spacing: studio.gap) {
                    Text("Queue").font(studio.title).accessibilityAddTraits(.isHeader)
                    if overview { Text(verbatim: scope).foregroundColor(studio.muted).lineLimit(2) }
                }
            }
            Text(verbatim: "Find in " + scope).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
            HStack(spacing: studio.gap) {
                TextField("Find projects, tasks or IDs", text: $model.ticketFilters.queue.search)
                    .textFieldStyle(.roundedBorder).focused($searching)
                    .accessibilityLabel(Text(verbatim: "Find in " + scope))
                    .background(QueueSearchFocus(model: model, request: hidden ? nil : model.queueFind) {
                        searching = true
                    })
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
            }.frame(maxWidth: overview ? 440 * studio.textScale : .infinity, alignment: .leading)
            HStack(spacing: studio.gap) {
                Text("\(rows.count) of \(total)").monospacedDigit().foregroundColor(studio.muted)
                    .accessibilityLabel("Showing \(rows.count) of \(total) queue items")
                Spacer(minLength: 0)
                if filters != QueueFilters() {
                    Button("Clear filters") { model.ticketFilters.queue = QueueFilters() }
                        .desktopAction(.navigation).accessibilityLabel("Clear queue filters")
                }
            }.font(studio.secondary)
        }.padding(.horizontal, studio.inset).padding(.top, studio.gap)
    }

    private func list(at now: Date) -> some View {
        let groups = Dictionary(grouping: rows, by: \.group)
        let selection = selected.map { QueueSelection(focus: $0.focus, group: $0.group, scope: model.workspaceProjectID) }
        let revealed = selected.flatMap { hidden || collapsed.contains($0.group) ? nil : selection }
        return ScrollViewReader { reader in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: overview ? 0 : studio.rowGap) {
                    ForEach(QueueGroup.allCases, id: \.self) { group in
                        let items = groups[group] ?? []
                        header(group, count: items.count)
                        if !collapsed.contains(group) {
                            ForEach(items) { row in
                                QueueRow(row: row, owner: row.ownerRow(nextRequests), selected: row.focus == selected?.focus,
                                         wide: overview, now: now) { select(row) }
                                    .id(row.id)
                            }
                        }
                    }
                    if rows.isEmpty {
                        Text("No items in this view.").foregroundColor(studio.muted).padding(.top, studio.gap)
                    }
                }.padding(.horizontal, overview ? studio.inset : studio.rowGap).padding(.bottom, studio.inset)
            }
            .onAppear {
                if let selected, selected.focus == model.queueFocus {
                    collapsed.remove(selected.group)
                    if revealed != nil { reader.scrollTo(selected.id) }
                }
            }
            .onChange(of: selection) { destination in
                guard let selected, origin == model.binding, destination?.focus == model.queueFocus else { return }
                collapsed.remove(selected.group)
                hidden = false
            }
            // A direct route into a closed group must mount its rows before scrolling.
            .onChange(of: revealed) { destination in
                if let selected, destination?.focus == model.queueFocus { reader.scrollTo(selected.id) }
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
                Text(group.rawValue).font(studio.heading(studio.body.weight(.semibold)))
                Spacer(minLength: 0)
                Text("\(count)").font(studio.secondary.monospacedDigit())
            }
            .foregroundColor(studio.reading == nil ? studio.muted : studio.colors.text).padding(.horizontal, studio.gap)
            .frame(minHeight: studio.row).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityAddTraits(.isHeader)
        .accessibilityLabel(Text("\(group.rawValue), \(count)"))
        .accessibilityValue(closed ? "Collapsed" : "Expanded")
    }

    private func select(_ row: QueueEntry) {
        guard model.terminalOwner.isEmpty, origin == model.binding, filters.matches(row), row.belongs(to: model.workspaceProjectID),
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
    let owner: QueueEntry
    let selected: Bool
    let wide: Bool
    let now: Date
    let select: () -> Void
    @Environment(\.studio) private var studio
    @FocusState private var focused: Bool
    @State private var hovered = false

    private var advisory: String? { row.ticket?.targetNotice.targetAdvisory }
    private var expired: Bool { row.deadline.map { $0 <= now } == true }
    private var decision: Bool { row.group == .needsYou && !expired }
    private var live: Bool {
        if case .live = row.focus { return true }
        return false
    }
    private var expanded: Bool { selected || focused || studio.textScale > 1 }

    private var status: String {
        if expired { return "Permission expired" }
        switch row.focus {
        case .live: return "Live · " + row.summary
        case .task:
            guard let ticket = row.ticket else { return row.summary }
            if ticket.lane == .draft || ticket.lane == .queued {
                return ticket.status + " · " + ticket.runSummary
            }
            return ticket.status
        case .request where row.item["target"]["phase"] == "awaiting_implementation_authorization":
            return "Allow file changes"
        default: return row.summary
        }
    }

    private var metadata: String {
        let project = row.project["display_name"].text
        return [project.isEmpty ? "All projects" : project, row.ticket?.task.prioritySummary,
                row.requestNumber.map { "Request \($0)" }].compactMap { $0 }.joined(separator: " · ")
    }

    private var times: String {
        var parts = [String]()
        if case .providerCheck = row.focus {
            return row.changeDate.map { "Check updated · " + $0.formatted() } ?? "Check time unavailable"
        }
        if row.isRequest {
            if let date = row.requestDate {
                let age = date.formatted(.relative(presentation: .numeric))
                parts.append("Requested " + age + (expanded ? " · " + date.formatted() : ""))
            } else {
                parts.append("Request time unavailable")
            }
        }
        if row.item["target"]["kind"] == "permission_request" {
            if let deadline = row.deadline {
                let label = deadline <= now ? "Expired " : row.requestVerified ? "Answer by " : "Deadline "
                parts.append(label + deadline.formatted())
            } else {
                parts.append("Deadline unavailable")
            }
        }
        if let date = row.waitDate {
            parts.append("Wait began " + date.formatted())
        } else if !row.isRequest && (row.waitReason != nil || row.progress?.reason != nil) {
            parts.append("Wait start unavailable")
        }
        return parts.joined(separator: " · ")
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
        let step = owner.step(at: now)
        let next = "Next · " + step.owner.displayName + " · " + step.next
        let extra = row.group == .waiting && !status.contains(row.summary) && row.summary != step.reason ? row.summary : nil
        let reason = step.reason.flatMap { status.contains($0) || extra?.contains($0) == true ? nil : $0 }
        let change = row.progress?.lastStep
        let timing = times
        let lines = [row.title, expired ? nil : row.group.rawValue, status, change, next, reason, extra, advisory, metadata, timing]
            .compactMap { $0 }.filter { !$0.isEmpty }
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        return Button(action: select) {
            HStack(alignment: .firstTextBaseline, spacing: wide ? studio.gap : studio.rowGap) {
                Image(systemName: symbol).font(studio.secondary).foregroundColor(markerColor)
                VStack(alignment: .leading, spacing: studio.rowGap / 2) {
                    Text(verbatim: row.title).font(studio.body.weight(.semibold))
                        .lineLimit(expanded ? nil : studio.density == .dense ? 2 : 3)
                    Text(verbatim: status).fontWeight(.medium)
                    if let change { Text(verbatim: change) }
                    if !wide { Text(verbatim: next).fontWeight(.medium) }
                    if let reason { Text(verbatim: reason) }
                    if let extra { Text(verbatim: extra) }
                    if let advisory {
                        Text(verbatim: advisory).foregroundColor(studio.colors.warning)
                    }
                    Text(verbatim: metadata).foregroundColor(studio.muted)
                    if !wide && !timing.isEmpty {
                        Text(verbatim: timing).monospacedDigit()
                            .foregroundColor(expired ? studio.colors.warning : studio.muted)
                    }
                }.font(studio.secondary).fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: wide ? .infinity : nil, alignment: .leading)
                if wide {
                    VStack(alignment: .trailing, spacing: studio.rowGap / 2) {
                        if live {
                            Label("Watch", systemImage: "terminal").font(studio.body.weight(.semibold))
                                .foregroundColor(studio.colors.accent)
                        }
                        Text(verbatim: next).fontWeight(.medium)
                        if !timing.isEmpty {
                            Text(verbatim: timing).font(studio.secondary.monospaced())
                                .foregroundColor(expired ? studio.colors.warning : studio.muted)
                        }
                    }.font(studio.secondary).multilineTextAlignment(.trailing).fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: 360 * studio.textScale, alignment: .trailing)
                }
            }
            .multilineTextAlignment(.leading)
            .padding(.horizontal, studio.gap).padding(.vertical, wide ? studio.gap : studio.rowGap)
            .frame(maxWidth: .infinity, minHeight: studio.metrics.taskRowHeight, alignment: .leading)
            .background(background)
            .overlay(alignment: .leading) { if selected { studio.colors.selection.frame(width: 2) } }
            .clipShape(shape)
            .overlay(alignment: .bottom) { if wide { studio.border.frame(height: 1) } }
            .overlay(shape.stroke(focused ? Color(nsColor: .keyboardFocusIndicatorColor) : .clear, lineWidth: 2))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focused).onHover { hovered = $0 }
        .accessibilityLabel(Text(verbatim: lines.joined(separator: ", ")))
        // Clear the trait on reused rows. Keyboard focus is not selection.
        .accessibilityRemoveTraits(selected ? [] : .isSelected)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityHint(live ? "Watch live sessions in Queue" : "Show details in Queue")
        .help(Text(verbatim: lines.joined(separator: "\n")))
    }
}
