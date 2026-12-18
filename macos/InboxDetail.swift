import SwiftUI

@MainActor
struct InboxDetail: View {
    @ObservedObject var model: DesktopModel
    let ticket: WorkspaceTicket

    var body: some View {
        let context = DecisionContext(model, page: .inbox)
        if context.task == ticket.task && context.project.id == ticket.task["project_id"].text && !context.project.id.isEmpty {
            InboxTicket(context: context, ticket: ticket)
                .id(context.key)
        } else {
            Text("This ticket changed. Refresh and choose it again.").foregroundColor(.secondary)
        }
    }
}

private enum InboxTab: String, CaseIterable {
    case overview = "Overview", agents = "Agents", activity = "Activity"
}

@MainActor
private struct InboxTicket: View {
    let context: DecisionContext
    let ticket: WorkspaceTicket
    @State private var tab = InboxTab.overview

    private var task: J { ticket.task }
    private var attention: [J] {
        context.attention.filter { !context.sessionRequests.contains($0) }
    }
    private var revision: String { context.state["revision"].text }

    var body: some View {
        GeometryReader { geometry in
            let inset: CGFloat = geometry.size.width < 630 ? 16 : 26
            VStack(spacing: 0) {
                toolbar.padding(.horizontal, inset).frame(height: 54)
                Divider()
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        summary
                        tabs
                        switch tab {
                        case .overview:
                            overview(wide: geometry.size.width >= 580)
                        case .agents:
                            timeline
                            agents
                        case .activity:
                            RecentSessionActivity(state: context.state, task: task)
                            Button("Full ticket history") { open(.history) }
                        }
                    }
                    .padding(inset).frame(maxWidth: .infinity, alignment: .leading)
                }.id(context.acceptedResult)
                Divider()
                InboxReviewBar(context: context)
                    .padding(.horizontal, inset).padding(.vertical, 13)
                    .background(Color.secondary.opacity(0.04))
            }.onChange(of: context.acceptedResult) { accepted in
                if accepted { tab = .overview }
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
    }

    private var toolbar: some View {
        HStack(spacing: 9) {
            ProjectBadge(project: ticket.project)
            Text(verbatim: ticket.project["display_name"].text).fontWeight(.medium)
                .lineLimit(1).truncationMode(.middle)
            Spacer(minLength: 4)
            Button { open(.board) } label: {
                Label("Show on board", systemImage: "rectangle.split.3x1")
            }.buttonStyle(.plain).fixedSize()
            Menu {
                Button("Open Tickets") { open(.tickets) }
                Button("Review in Decisions") { open(.decisions) }
                Button("Sessions") { open(.sessions) }
                Button("History") { open(.history) }
            } label: { Text("More") }
                .menuStyle(.borderlessButton).fixedSize().accessibilityLabel("More ticket actions")
        }
    }

    private var summary: some View {
        let color = ticket.statusColor
        return VStack(alignment: .leading, spacing: 11) {
            HStack(alignment: .top) {
                Text(verbatim: task["title"].text).font(.title.bold()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading).accessibilityAddTraits(.isHeader)
                Label { Text(verbatim: ticket.status) } icon: { Image(systemName: ticket.statusSymbol) }
                    .font(.caption.bold()).foregroundColor(color).lineLimit(2)
                    .padding(.horizontal, 9).padding(.vertical, 5)
                    .background(color.opacity(0.10), in: Capsule())
            }
            HStack(spacing: 13) {
                Label(ticket.workflow, systemImage: "square.stack.3d.up")
                Label(ticket.provider, systemImage: "terminal")
                if !ticket.timestamp.isEmpty { Label(ticket.timestamp, systemImage: "clock") }
            }.font(.callout).foregroundColor(.secondary)
            DisclosureGroup("Ticket details and acceptance criteria") {
                VStack(alignment: .leading, spacing: 6) {
                    Text(verbatim: ticket.id).font(.caption.monospaced())
                    if !task["description"].text.isEmpty { Text(verbatim: task["description"].text) }
                    ForEach(Array(task["acceptance_criteria"].items.enumerated()), id: \.offset) { _, item in
                        Text(verbatim: "• " + item.text)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }.font(.callout)
        }
    }

    private var tabs: some View {
        VStack(spacing: 0) {
            HStack(spacing: 20) {
                ForEach(InboxTab.allCases, id: \.self) { item in
                    Button { tab = item } label: {
                        Text(item.rawValue).fontWeight(.semibold).padding(.vertical, 10)
                            .foregroundColor(tab == item ? .accentColor : .secondary)
                            .overlay(alignment: .bottom) {
                                if tab == item { Rectangle().fill(Color.accentColor).frame(height: 2) }
                            }
                    }.buttonStyle(.plain).accessibilityAddTraits(item == tab ? .isSelected : [])
                }
                Spacer()
                Button("Decisions") { open(.decisions) }.controlSize(.small)
                Button("Tickets") { open(.tickets) }.controlSize(.small)
                    .help("Edit this ticket, check the workflow or queue the ticket.")
            }
            Divider()
        }
    }

    @ViewBuilder private func overview(wide: Bool) -> some View {
        AcceptedChanges(context: context)
        WaitingRequests(context: context)
        if context.needsTeamSetup {
            Text("Your draft is saved. Open Tickets to edit it or change the workflow.")
            if !task["progress"]["waiting_reason"].text.isEmpty {
                DisclosureGroup("Setup details") {
                    Text(verbatim: task["progress"]["waiting_reason"].text).textSelection(.enabled)
                }
            }
        } else if context.queuedWriterTest {
            Text(verbatim: writerTestStatus(task, project: context.project, decisions: context.decisions))
        } else if attention.isEmpty && context.sessionRequests.isEmpty && context.waitingSessions.isEmpty {
            if !context.terminal && !task["progress"]["waiting_reason"].text.isEmpty {
                if context.reviewingResult || ["checks", "awaiting_checks"].contains(context.phase) {
                    DisclosureGroup("Review details") {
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
                                DisclosureGroup("Details") { Text(verbatim: item["reason"].text) }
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
        if !context.attempt.id.isEmpty {
            if context.boundResult {
                Text("Agent’s result").font(.headline)
                Text(verbatim: context.run["result"]["summary"].text).lineLimit(3).textSelection(.enabled)
                DisclosureGroup("Full report and evidence") {
                    AgentResultSummary(result: context.run["result"])
                }
            }
            if wide {
                HStack(alignment: .top, spacing: 20) {
                    savedFiles
                    verification
                }
            } else {
                verification
                savedFiles
            }
            timeline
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
            HStack(spacing: 10) {
                Image(systemName: RunRole.symbol(role)).foregroundColor(RunRole.color(role))
                VStack(alignment: .leading, spacing: 4) {
                    Text(desktopWords(role).capitalized).font(.headline)
                    Text(verbatim: [WorkspaceTicket.providerName(session["provider"].text), session["launch"]["model"].text,
                                    desktopWords(session["status"].text)].filter { !$0.isEmpty }.joined(separator: " · "))
                        .foregroundColor(.secondary)
                }
                Spacer()
                Button("Open session") { context.openSession(session.id) }.desktopAction(.navigation)
            }
        }
    }

    private func open(_ page: DesktopPage) {
        context.model.openOverview(page, revision: revision, project: context.project.id, task: ticket.id)
    }

    private var savedFiles: some View {
        let saved = context.snapshot
        let manifest = saved["manifest"]
        let entries = manifest["entries"].items
        let delta = !manifest["baseline_snapshot_id"].text.isEmpty && manifest["task_changed_paths"].isPathList
        let paths = delta ? manifest["task_changed_paths"].items.map(\.text) : entries.map { $0["path"].text }
        let total = delta ? paths.count : Int(manifest["total_entries"].number ?? Int64(paths.count))
        return VStack(alignment: .leading, spacing: 9) {
            HStack {
                Text(delta ? "Saved edits" : "All saved files").font(.headline)
                Spacer()
                if context.exactSnapshot { Text("\(total)").font(.caption).foregroundColor(.secondary) }
            }
            if context.exactSnapshot {
                VStack(spacing: 0) {
                    if paths.isEmpty {
                        Text(delta ? "No paths listed. Open the comparison to see the changes." : "No files listed.").padding(10)
                    }
                    ForEach(Array(paths.prefix(4).enumerated()), id: \.offset) { index, path in
                        if index > 0 { Divider() }
                        let file = entries.first { $0["path"].text == path }
                        HStack {
                            Image(systemName: file?["deleted"].flag == true ? "minus.circle" : "doc")
                            Text(verbatim: path).font(.callout.monospaced()).lineLimit(1)
                                .truncationMode(.middle).help(path).textSelection(.enabled)
                            Spacer(minLength: 0)
                            if let bytes = file?["bytes"].number, file?["deleted"].flag == false {
                                Text(verbatim: ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file))
                                    .font(.caption).foregroundColor(.secondary)
                            }
                        }.padding(10)
                    }
                    if total > 4 {
                        Divider()
                        Button("Review file list in Decisions") { open(.decisions) }.desktopAction(.navigation).padding(8)
                    }
                }.evidenceCard()
                if !context.showsResultDecision && !context.acceptedResult { ViewChanges(context: context) }
                if !delta {
                    Text(context.acceptedResult ? "This list includes unchanged files. Choose View accepted changes to see edits." :
                        "This list includes unchanged files. Choose View changes to see edits.")
                        .font(.caption).foregroundColor(.secondary)
                }
            } else {
                Text(saved.isNull ? "No result files yet. Refresh after the agent finishes." : "Saved files are incomplete or out of date. Refresh to check again.")
                    .foregroundColor(.secondary)
            }
            Label(context.main ? "Original folder" : "Separate copy", systemImage: "arrow.triangle.branch")
                .font(.caption).foregroundColor(context.main ? .orange : .secondary)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private var verification: some View {
        let rows = verificationRows
        return VStack(alignment: .leading, spacing: 9) {
            HStack {
                Text("Verification").font(.headline)
                DesktopHelp("Verification", "Only checks and reviews linked to this result count. Open a row to inspect the evidence in Decisions.")
            }
            if rows.isEmpty {
                Text("No verification recorded yet.").foregroundColor(.secondary)
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                        if index > 0 { Divider() }
                        Button { open(.decisions) } label: {
                            HStack(spacing: 6) {
                                Image(systemName: row.passed ? "checkmark.circle" : "circle")
                                    .foregroundColor(row.passed ? .green : .secondary)
                                Text(verbatim: row.name).lineLimit(2).help(row.name)
                                Spacer(minLength: 0)
                                Text(verbatim: row.outcome).foregroundColor(row.passed ? .green : .secondary)
                                Image(systemName: "chevron.right").font(.caption2).foregroundColor(.secondary)
                            }.padding(10).contentShape(Rectangle())
                        }.buttonStyle(.plain).help("Review evidence in Decisions")
                    }
                }.evidenceCard()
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
                case "finished": outcome = "No current pass"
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
            else { outcome = "No current pass" }
            return Verification(name: check["check_key"].text.isEmpty ? "Selected check" : check["check_key"].text,
                                outcome: outcome, passed: passed)
        }
        if !candidate.text.isEmpty {
            for kind in ["code", "final"] {
                let review = context.currentReview(kind)
                let verdict = review?["delivery_state"] == "finished" ? (review?["verdict"].text ?? "") : ""
                let outcome = review == nil ? "Unconfirmed" : (verdict.isEmpty ? "Pending" : desktopWords(verdict).capitalized)
                rows.append(Verification(name: kind == "code" ? "Code review" : "Final verification",
                                         outcome: outcome,
                                         passed: verdict == "approved"))
            }
        }
        return rows
    }
}

private extension J {
    var isPathList: Bool {
        guard case .array(let paths) = self else { return false }
        return paths.allSatisfy { !$0.text.isEmpty }
    }
}

private extension View {
    func evidenceCard() -> some View {
        font(.callout)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.secondary.opacity(0.2)))
    }
}
