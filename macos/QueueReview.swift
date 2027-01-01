import SwiftUI

@MainActor
struct QueueReview<Heading: View, Details: View>: View {
    @Environment(\.studio) private var studio
    let context: DecisionContext
    let row: QueueEntry
    let heading: Heading
    let details: Details
    @StateObject private var comparison: SavedComparison
    @State private var reviewing = false
    @State private var showFiles = false
    @State private var countLimit = 4
    @State private var handoffRevision: J = .null
    @State private var handoff = ""
    @State private var reportIssue = ""
    @State private var reload = 0

    init(context: DecisionContext, row: QueueEntry, target: ChangeTarget,
         @ViewBuilder heading: () -> Heading, @ViewBuilder details: () -> Details) {
        self.context = context
        self.row = row
        self.heading = heading()
        self.details = details()
        _comparison = StateObject(wrappedValue: SavedComparison.review(target))
    }

    private var model: DesktopModel { context.model }
    private var current: Bool { context.queueReviewTarget(row)?.key == comparison.target.key }
    private var files: [J] { comparison.changedFiles }
    private var summary: ReviewSummary { comparison.reviewSummary }

    var body: some View {
        GeometryReader { size in
            let wide = size.size.width - 2 * studio.inset >= studio.bodySize * 54
            ZStack(alignment: .topLeading) {
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        heading
                        result
                        evidence
                        preview
                        if wide {
                            HStack(alignment: .top, spacing: studio.inset) {
                                fileList
                                activity
                            }
                        } else {
                            fileList
                            activity
                        }
                        workspace
                        details
                        Divider()
                        QueueFeedback(model: model, context: context, row: row, comparison: comparison)
                    }
                    .padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
                }
                .opacity(reviewing ? 0 : 1).disabled(reviewing).accessibilityHidden(reviewing)
                .allowsHitTesting(!reviewing)
                if reviewing {
                    ComparisonWorkspace(model: model, comparison: comparison, backLabel: "Back to result",
                                        showFiles: showFiles) { reviewing = false }
                }
            }
        }
        .onAppear { comparison.load(model) }
        .task(id: reviewing || !comparison.verified ? 0 : countLimit) {
            guard !reviewing, current, comparison.verified, countLimit > summary.counts.count else { return }
            await comparison.summarize(model, limit: countLimit - summary.counts.count)
        }
        .task(id: [context.state["revision"].text, context.attempt["content_revision"].text, String(reload)]) {
            let revision = context.attempt["content_revision"]
            guard !context.single, revision.present, current, handoffRevision != revision else { return }
            reportIssue = ""
            do {
                let page = try await context.readReports()
                guard !Task.isCancelled, current else { return }
                let published = context.attempt["candidate_publication"]["completed_at"].timestampDate
                let report = page["records"].items.last { record in
                    guard let published, let date = record["created_at"].timestampDate, date >= published else { return false }
                    return record["kind"] == "report" && record["role"] == "manager" && record["outcome"] == "handoff_ready" &&
                        record["superseded_by_native_turn"].isNull && record["summary"].present
                }
                handoff = report?["summary"].text ?? ""
                handoffRevision = revision
            } catch {
                guard !Task.isCancelled, model.queueFocus == row.focus, comparison.target.isCurrent(model),
                      model.task["active_attempt"]["content_revision"] == revision else { return }
                reportIssue = error.localizedDescription
            }
        }
    }

    @ViewBuilder private var result: some View {
        let checks = context.phase == "awaiting_checks"
        let saved = context.snapshot
        let revision = String(context.attempt["candidate_hash"].text.prefix(12))
        let time = saved["created_at"].present ? saved["created_at"].localTime : "Save time unavailable"
        StudioBadge(checks ? "Checks need review" : "Awaiting your review", .pending)
        Text(verbatim: "Revision \(revision) · \(time)").font(studio.secondary.monospacedDigit())
            .foregroundColor(studio.muted).textSelection(.enabled)
        if context.single {
            resultText("Agent’s result", context.run["result"]["summary"].text)
        } else if handoffRevision == context.attempt["content_revision"], !handoff.isEmpty {
            resultText("Latest Manager handoff", handoff)
        } else if let final = context.currentReview("final"), final["delivery_state"] == "finished", final["feedback"].present {
            resultText("Final verifier’s report", final["feedback"].text)
        } else if reportIssue.isEmpty && context.attempt["content_revision"].present && handoffRevision != context.attempt["content_revision"] {
            ProgressView("Loading the Manager’s handoff…").controlSize(.small)
        } else {
            Text("No current summary is available. Open Decisions to inspect the reports.")
        }
        if !reportIssue.isEmpty {
            Text("Couldn’t load the Manager’s handoff.").foregroundColor(studio.colors.warning)
            Button("Reload Manager report") { reload += 1 }.desktopAction(.secondary)
            StudioDisclosure("Technical details") { Text(verbatim: reportIssue).textSelection(.enabled) }
        }
    }

    private func resultText(_ source: String, _ text: String) -> some View {
        let short = String(text.prefix(320))
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: source).font(studio.secondary.weight(.semibold))
            Text(verbatim: short + (short.utf8.count < text.utf8.count ? "…" : "")).textSelection(.enabled)
        }
    }

    private var evidence: some View {
        let checks = ReviewChecks(context)
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            if checks.rows.isEmpty {
                Text(verbatim: checks.summary)
            } else {
                StudioDisclosure("Checks · " + checks.summary) {
                    ForEach(checks.rows.indices, id: \.self) { index in
                        let check = checks.rows[index]
                        Text(verbatim: check.name + " · " + check.outcome.rawValue.capitalized)
                            .foregroundColor(check.outcome == .failed ? studio.colors.bad : studio.colors.text)
                    }
                }
            }
            if !context.single {
                let final = context.currentReview("final")
                let verdict = final?["delivery_state"] == "finished" ? final?["verdict"].text ?? "" : ""
                Text(verbatim: "Final verification · " + (verdict.isEmpty ? "Unconfirmed" : desktopWords(verdict)))
                if !checks.rows.isEmpty && !context.matching("trip_task_verification").contains(where: { $0["required"].flag }) {
                    Text("No required check is recorded. Review verification in Decisions.").foregroundColor(studio.colors.warning)
                }
            } else if context.run["review"]["result_binding_id"] == context.run["result"]["id"],
                      context.run["review"]["candidate_hash"] == context.attempt["candidate_hash"] {
                let verdict = context.run["review"]["verdict"]
                Text(verbatim: "Independent review · " + (verdict.present ? desktopWords(verdict.text) : "Incomplete"))
            }
            if comparison.verified {
                Text(verbatim: comparison.summary + " · " + summary.total(changed: files.count))
                    .font(studio.body.weight(.semibold).monospacedDigit())
                PreviewStatus(comparison: comparison)
                if comparison.summarizing {
                    ProgressView("Counting changed lines…").controlSize(.small)
                } else if !comparison.uncounted.isEmpty {
                    let next = min(16, comparison.uncounted.count)
                    Button(next == 1 ? "Count lines in the next file" : "Count lines in the next \(next) files") {
                        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
                        countLimit = max(countLimit, summary.counts.count) + next
                    }.desktopAction(.navigation)
                }
            } else if comparison.loading || (comparison.listing.isNull && comparison.error.isEmpty) {
                ProgressView("Verifying the saved files…").controlSize(.small)
            } else {
                Text(verbatim: comparison.error.isEmpty ? "Some files couldn’t be verified. Check them again before deciding." :
                    comparison.error).foregroundColor(studio.colors.warning)
                Button("Check again") {
                    guard current else { model.showError(DesktopError.stale.localizedDescription); return }
                    comparison.load(model, retry: true)
                }.desktopAction(.secondary)
            }
            if !comparison.summaryIssue.isEmpty {
                Text("Line counts are incomplete. Check the saved files and try again.").foregroundColor(studio.colors.warning)
                StudioDisclosure("Technical details") { Text(verbatim: comparison.summaryIssue).textSelection(.enabled) }
            }
            Button("Review changes") { open() }.desktopAction(.primary)
                .disabled(comparison.commentSheetOpen)
        }.studioCard()
    }

    @ViewBuilder private var preview: some View {
        if comparison.verified, let excerpt = summary.excerpt,
           let item = files.first(where: { $0.indexForDiff == excerpt.index }) {
            QueueDiffPreview(item: item, excerpt: excerpt, counts: summary.counts[excerpt.index]) { anchor in
                open(item, anchor: anchor)
            }
        } else if comparison.verified && !files.isEmpty && !comparison.summarizing {
            Text(comparison.uncounted.isEmpty ? "No changed text to preview. Inspect the file details in Review changes." :
                 "No text edits in the files counted so far. Count more files to look for a preview.")
                .font(studio.secondary).foregroundColor(studio.muted)
        }
    }

    private var fileList: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text("Changed files").font(.headline).accessibilityAddTraits(.isHeader)
            if comparison.verified {
                if files.isEmpty { Text("No task changes in this comparison.") }
                ForEach(files.prefix(4), id: \.indexForDiff) { item in
                    let status = item["status"].text.capitalized
                    let stats = summary.counts[item.indexForDiff]?.label ?? (item.previewIssue ?? "Lines not counted")
                    Button { open(item) } label: {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(verbatim: item["path"].text).font(studio.body.monospaced())
                                .foregroundColor(studio.colors.accent)
                            Text(verbatim: status + " · " + stats).font(studio.secondary.monospacedDigit())
                        }
                        .frame(maxWidth: .infinity, minHeight: studio.row, alignment: .leading).contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityHint("Open the saved diff for this file")
                }
            } else {
                Text("Changed files unavailable until the comparison is verified.").foregroundColor(studio.muted)
            }
            Button("See all changes") { open(filesFirst: true) }.desktopAction(.navigation)
                .disabled(comparison.commentSheetOpen)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private var activity: some View {
        let participants = context.sessions.filter {
            $0["setup_operation_id"].isNull && $0["role"].present && $0["provider"].present &&
                ($0["process_identity"]["observed_started_at"].present || $0["status"].oneOf("running", "exited") ||
                 $0["latest_invocation_report"]["created_at"].present)
        }.map { session in
            desktopWords(session["role"].text).capitalized + " · " + WorkspaceTicket.providerName(session["provider"].text)
        }
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            RecentSessionActivity(state: context.state, task: context.task)
            Text("Participating agents").font(studio.secondary.bold())
            Text(verbatim: participants.isEmpty ? "Session details unavailable. Check History." :
                 Set(participants).sorted().joined(separator: "\n")).font(studio.secondary)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private var workspace: some View {
        let plan = context.state.workspacePlan(for: context.task)
        let snapshot = context.snapshot
        return VStack(alignment: .leading, spacing: studio.rowGap) {
            Divider()
            if context.main {
                Text(verbatim: context.workspace)
                Text("Branch at capture unavailable. The comparison starts at the original folder snapshot.")
            } else {
                let branch = plan["task_branch"].validTaskBranch ? plan["task_branch"].text : "Unavailable"
                let base = plan["branch"].validStartingBranch ? plan["branch"].text : "Unavailable"
                Text(verbatim: "Task branch · " + branch + "\nStarting branch · " + base)
                Text(verbatim: "Proposed destination · " + (plan["task_branch"].validTaskBranch ? base : "Unavailable"))
                Text(verbatim: "Separate workspace · " + (snapshot["workspace_id"].present ? snapshot["workspace_id"].text : "ID unavailable"))
                if comparison.target.hasSelectedInput {
                    Text("This comparison starts at the selected input commit. Review the selected edits separately before publishing.")
                    Text(verbatim: plan.editSummary)
                }
            }
            StudioDisclosure("Revision details") {
                Text(verbatim: "Snapshot · \(snapshot.id)\nResult · \(context.attempt["candidate_hash"].text)")
                if let scope = comparison.target.reviewScope?.reviewedResult {
                    Text(verbatim: "Publication · \(scope.result)\nPublished snapshot · \(scope.publicationSnapshot)")
                }
                if comparison.verified { Text(verbatim: "Compared with · " + comparison.listing["baseline"].text) }
                if snapshot["candidate_head"].present { Text(verbatim: "Saved HEAD · " + snapshot["candidate_head"].text) }
            }
        }.font(studio.secondary).textSelection(.enabled)
    }

    private func open(_ item: J? = nil, anchor: ComparisonSelection.Anchor? = nil, filesFirst: Bool = false) {
        guard current else { model.showError(DesktopError.stale.localizedDescription); return }
        guard !comparison.commentSheetOpen else {
            model.showError("Finish the open comment in Changes first.")
            return
        }
        if let item {
            guard comparison.verified else {
                model.showError("Check the saved files again before opening this preview.")
                return
            }
            guard comparison.select(item, model: model, anchor: anchor) else { return }
        }
        comparison.setHistory(false, model: model)
        showFiles = filesFirst
        reviewing = true
    }
}

@MainActor
private struct QueueDiffPreview: View {
    @Environment(\.studio) private var studio
    @MacSetting("diff.fontSize") private var fontSize: Int?
    @MacSetting("diff.syntax") private var syntax = true
    @MacSetting("diff.accessibleColors") private var accessibleColors = false
    let item: J
    let excerpt: ReviewExcerpt
    let counts: ReviewLineCounts?
    let open: (ComparisonSelection.Anchor?) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text(verbatim: item["path"].text).font(studio.body.monospaced().bold()).textSelection(.enabled)
            HStack {
                if let counts { Text(verbatim: counts.label).font(studio.secondary.monospacedDigit()) }
                Spacer()
                Button("Open diff") {
                    let change = excerpt.lines.first { $0.before == nil || $0.after == nil }
                    if let line = change?.after {
                        open(.init(side: .after, line: line))
                    } else if let line = change?.before {
                        open(.init(side: .before, line: line))
                    } else {
                        open(nil)
                    }
                }.desktopAction(.navigation).accessibilityHint(Text("Open \(item["path"].text) at this change"))
            }
            ScrollView(.horizontal) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(excerpt.lines.indices, id: \.self) { index in line(excerpt.lines[index]) }
                }
            }
            .font(.system(size: fontSize.map { CGFloat($0) } ?? studio.codeSize, design: .monospaced))
            .background(studio.colors.canvas, in: RoundedRectangle(cornerRadius: studio.radius))
        }
    }

    private func line(_ line: ReviewExcerpt.Line) -> some View {
        let sign = line.before == nil ? "+" : line.after == nil ? "−" : " "
        let color = line.before == nil ? (accessibleColors ? Color.blue : studio.colors.good) :
            line.after == nil ? (accessibleColors ? studio.colors.warning : studio.colors.bad) : studio.muted
        let before = line.before.map { "Before line \($0)" } ?? "Added"
        let after = line.after.map { "After line \($0)" } ?? "Deleted"
        return HStack(spacing: studio.gap) {
            Text(verbatim: line.before.map { String($0) } ?? "").frame(minWidth: 36, alignment: .trailing)
            Text(verbatim: line.after.map { String($0) } ?? "").frame(minWidth: 36, alignment: .trailing)
            Text(verbatim: sign).foregroundColor(color).bold()
            (DiffViewer.highlight(line.text, syntax: syntax, studio: studio) + Text(verbatim: line.ending).foregroundColor(studio.muted))
                .textSelection(.enabled)
        }
        .padding(.vertical, 2).padding(.horizontal, studio.gap)
        .background(color.opacity(sign == " " ? 0 : 0.12))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: "\(before), \(after), \(line.text)\(line.ending)"))
    }
}
