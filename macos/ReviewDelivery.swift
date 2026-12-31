import SwiftUI

@MainActor
final class DeliveryDraft: ObservableObject {
    @Published private(set) var preview: J = .null
    @Published private(set) var reading = false
    @Published private(set) var issue = ""
    @Published var title: String? { didSet { invalidate("Refresh to review the edited title.") } }
    @Published var body: String? { didSet { invalidate("Refresh to review the edited description.") } }
    @Published var method: String? { didSet { invalidate("Refresh to review the selected merge method.") } }
    @Published var feedback = "" { didSet { allowInput = false } }
    @Published var allowInput = false
    private var origin: DesktopBinding?
    private var requestID = UUID()

    var hasTextEdits: Bool { title != nil || body != nil }

    private func acceptsDestination(_ response: J) -> Bool {
        guard hasTextEdits || method != nil || !feedback.isEmpty else { return true }
        return response.matches(preview, "repository", "branch", "base", "head") &&
            (preview["pr_number"].isNull || response["pr_number"] == preview["pr_number"]) &&
            response["target_branch"].sameBranch(preview["target_branch"])
    }

    var textDiffers: Bool {
        if let title, !title.utf8.elementsEqual(preview["title"].text.utf8) { return true }
        if let body, !body.utf8.elementsEqual(preview["body"].text.utf8) { return true }
        return false
    }

    var inputIssue: String? {
        if let title, !J.string(title).validPRTitle {
            return "Enter a title of up to 256 UTF-8 bytes without secrets, attribution or line breaks."
        }
        if let body, !J.string(body).validPRBody {
            return "Use up to 32768 UTF-8 bytes for the description. Remove secrets, attribution and unsupported control characters."
        }
        return nil
    }

    var feedbackIssue: String? {
        let value = J.string(feedback)
        if value.validPRFeedback { return nil }
        if feedback.utf8.count > J.prFeedbackLimit {
            return "Feedback is \(feedback.utf8.count) UTF-8 bytes. Shorten it to \(J.prFeedbackLimit) bytes or fewer."
        }
        if !value.present { return "Enter feedback before requesting changes." }
        return "Remove secrets, attribution and unsupported control characters from the feedback."
    }

    func invalidate(_ reason: String) {
        allowInput = false
        requestID = UUID()
        reading = false
        origin = nil
        issue = reason
    }

    func current(_ model: DesktopModel) -> Bool {
        origin == model.binding && !preview.isNull && issue.isEmpty && model.deliveryClient != nil
    }

    func recorded(_ latest: J, stopping: Bool) {
        preview = latest
        if latest["state"] == "rework" { feedback = "" }
        if latest["state"] == "merged" {
            invalidate("PR merge confirmed. Check History for the recorded result.")
        } else if latest["state"] == "pushed" {
            invalidate("Branch pushed. " + DeliveryAction.afterPush)
        } else if latest["state"] == "rework" {
            let reason = latest["reason"].present ? latest["reason"].text : "Check the task for repair status."
            invalidate(reason + " The PR stays unchanged until you approve an update.")
        } else {
            invalidate(stopping ? "Stop requested. Refresh to check what finished. Published changes remain." :
                       "Request recorded. Refresh the pull request to review the latest GitHub status.")
        }
    }

    func review(_ model: DesktopModel, comparison: SavedComparison, currentText: Bool = false) {
        let target = comparison.target
        guard comparison.showingDelivery, target.canInspectDelivery(model), !reading, inputIssue == nil,
              model.confirmation == nil, !model.busy else { return }
        invalidate("")
        let id = requestID, binding = model.binding
        let propose = !currentText && preview["pr_number"].isNull &&
            (preview["state"] == "pushed" || preview["actions"].items.contains { $0.oneOf("create", "open") })
        let query: J = ["target": target.deliveryRequest, "title": propose ? title.map(J.string) ?? .null : .null,
                        "body": propose ? body.map(J.string) ?? .null : .null,
                        "method": method.map(J.string) ?? .null, "live": true]
        reading = true
        Task {
            defer { if id == requestID { reading = false } }
            guard id == requestID, binding == model.binding, comparison.showingDelivery,
                  target.canInspectDelivery(model), !model.busy, model.confirmation == nil else { return }
            do {
                let response = try await model.read("/api/delivery/preview", body: query)
                guard id == requestID, binding == model.binding, comparison.showingDelivery,
                      target.canInspectDelivery(model), !model.busy, model.confirmation == nil else { return }
                let plan = model.state.workspacePlan(for: model.task)
                guard response.excludesPrivateInputs(of: plan) else { throw DesktopError.invalid }
                guard acceptsDestination(response) else {
                    let reason = response["reason"].present ? response["reason"].text + "\n" : ""
                    invalidate(reason + "Couldn’t match the destination and revision to your edits. Copy any text you want to keep before clearing the draft and refreshing.")
                    return
                }
                preview = response
                if textDiffers && !response["pr_number"].isNull {
                    invalidate("The linked PR has different text. Your edits are retained below. Discard them and refresh before approving.")
                } else if textDiffers && response["actions"].items.contains(where: { $0.oneOf("create", "open") }) {
                    invalidate("Your edits are retained. Choose Refresh pull request to review them before approving.")
                } else {
                    origin = binding
                }
            } catch {
                guard id == requestID, binding == model.binding else { return }
                if method != nil {
                    invalidate("Couldn’t confirm the selected method and PR details. Refresh or clear the method to check GitHub’s current options.")
                    return
                }
                if hasTextEdits {
                    invalidate("Couldn’t verify this draft. Check current PR text to review any changes without losing your edits.")
                    return
                }
                invalidate("Couldn’t verify the pull request. Check the connection, repository and GitHub CLI sign-in, then refresh. Nothing was sent to GitHub for publication.")
            }
        }
    }
}

@MainActor
struct DeliveryReview {
    let comparison: SavedComparison
    let draft: DeliveryDraft
    let preview: J
    let action: DeliveryAction
    let id = UUID()

    var title: String? { action.title(for: preview.deliveryCreationMode) }

    var effect: String {
        let operation = action == .create && preview.deliveryCreationMode == .pushOnly
            ? "Push only the listed commits to the task branch. " + DeliveryAction.afterPush + " Merge needs separate approval."
            : action.effect
        guard action.publishesInput || action == .merge else { return operation }
        return operation + " The Mac cannot lock both GitHub branches together. Either branch can change during publication. The Mac checks the result before confirming integration."
    }

    var command: J {
        var value: J = ["kind": "pull_request", "operation_id": .string(id.uuidString.lowercased()),
         "target": preview["target"], "action": .string(action.rawValue), "preview": preview["preview"],
         "title": preview["title"], "body": preview["body"], "method": preview["method"],
         "prior": preview["operation_id"], "feedback": action == .rework ? .string(draft.feedback) : .null]
        if action.publishesInput && !preview["selected_input"].isNull && draft.allowInput {
            value["allow_input"] = true
        }
        return value
    }

    func matches(_ body: J, model: DesktopModel) -> Bool {
        guard draft.inputIssue == nil, !draft.textDiffers, draft.method == nil || draft.method == preview["method"].text,
              comparison.showingDelivery, comparison.target.canInspectDelivery(model), model.terminalOwner.isEmpty,
              !model.hasOpenWork, ChangesWindow.editing == nil, draft.current(model), !draft.reading,
              draft.preview == preview, command == body, command["feedback"].text.utf8.elementsEqual(body["feedback"].text.utf8),
              preview["target"].sameDeliveryTarget(comparison.target.deliveryRequest), preview.permitsDelivery(body)
        else { return false }
        let plan = model.state.workspacePlan(for: model.task)
        let summary = model.state.delivery(for: preview["target"])
        if summary["operation_id"].present && summary["operation_id"] != preview["operation_id"] { return false }
        if action == .cancel { return preview.matchesDeliveryRecord(summary) }
        if action == .refresh { return true }
        guard !summary["state"].oneOf("pushing", "creating", "updating", "merging", "queued", "merged", "rework",
                                      "interrupted", "conflict")
        else { return false }
        if action == .merge || action == .rework {
            guard summary["commit"] == preview["head"], summary["state"] != "closed",
                  summary["operation_id"] == preview["operation_id"] ||
                    preview.matchesReworkPredecessor(for: summary, in: model.state["deliveries"].items)
            else { return false }
        }
        guard !model.workspaceIndex.restoreHeld, comparison.verified, preview.matchesSelectedInput(plan),
              preview["branch"] == plan["task_branch"],
              preview["target_branch"].sameBranch(plan["branch"]),
              preview["head"].validWorkspaceCommit, preview["head"] == plan["task_head"] else { return false }
        return summary["commit"].isNull || summary["commit"] == preview["head"]
    }

    var detail: String {
        var lines = [comparison.target.title, effect, preview.destinationDescription,
                     "Task · " + preview["target"]["task_id"].text,
                     "Snapshot · " + preview["target"]["snapshot_id"].text,
                     (preview.deliveryCreationMode == .pushOnly ? "Draft PR title · " : "PR title · ") + preview["title"].text,
                     preview["body"].text]
        lines += preview.inputHistoryLines
        if command["allow_input"].flag {
            if preview.deliveryCreationMode == .pushOnly {
                lines.append("You authorize pushing the listed input commit and versions to the task branch, including content later removed.")
            } else if action == .update {
                lines.append("You authorize keeping the listed input in this PR. Only the new commits below will be pushed.")
            } else {
                lines.append("You authorize including this input commit and each listed version, including content later changed or removed.")
            }
        }
        if action == .cancel { lines.append("Stopping operation · " + preview["operation_id"].text) }
        if action == .merge || action == .rework {
            lines.append(comparison.target.single ? "Single agent · Human acceptance" : "TRIP · Reviewed revision")
            lines.append("Attempt · " + preview["target"]["attempt_id"].text)
            lines.append("Candidate · " + preview["target"]["candidate_hash"].text)
        }
        if action.publishesInput || action == .merge || action == .rework {
            lines.append("Changes against the target")
            lines += preview["files"].items.map { $0.fileSummary }
        }
        if action == .rework { lines.append("Feedback for this revision\n" + draft.feedback) }
        if action == .create || action == .update {
            lines.append("Every listed revision will be shared, including deleted content. Pre-push hooks may run project code. GitHub may start CI.")
        }
        lines += preview.reviewEvidence
        lines += preview["commits"].items.map { $0["commit"].text + " · " + $0["subject"].text }
        return lines.joined(separator: "\n")
    }
}

extension J {
    func matchesReworkPredecessor(for child: J, in deliveries: [J]) -> Bool {
        let target = self["target"]
        guard child["state"] == "local", child.fields["operation_id"] == J.null,
              child["target"].sameDeliveryTarget(target) else { return false }
        return deliveries.filter { row in
            let source = row["target"]
            return row["state"] == "rework" && row["commit"] == child["commit"] &&
                row["operation_id"].matchesIdentifier(self["operation_id"]) && source.deliveryTargetValid &&
                source["project_id"].matchesIdentifier(target["project_id"]) &&
                source["task_id"].matchesIdentifier(target["task_id"]) &&
                !source["attempt_id"].matchesIdentifier(target["attempt_id"])
        }.count == 1
    }
}

private extension J {
    var destinationDescription: String {
        var lines = [String]()
        if self["repository"].present {
            lines.append("github.com/" + self["repository"].text + " · " + (self["visibility"].present ? self["visibility"].text : "Visibility unknown"))
        }
        for (key, label) in [("actor", "GitHub account"), ("branch", "Task branch"), ("base", "Starting commit"),
                             ("head", "Local revision"), ("remote_head", "Published revision"), ("target_branch", "Target branch"),
                             ("target_head", "Current target"), ("pr_url", "Pull request"), ("pr_head", "PR revision"),
                             ("method", "Merge method")] {
            if self[key].present { lines.append(label + " · " + self[key].text) }
        }
        return lines.joined(separator: "\n")
    }

    var reviewEvidence: [String] {
        ["checks", "reviews", "hooks", "progress"].flatMap { key in
            self[key].items.map { key.capitalized + " · " + $0.text }
        }
    }

    var fileSummary: String {
        let old = self["old_mode"].present ? self["old_mode"].text : "—"
        let new = self["new_mode"].present ? self["new_mode"].text : "—"
        return "\(self["status"].text) · \(self["path"].text) · \(old) → \(new) · \(self["bytes"].number ?? 0) bytes" +
            (self["binary"].flag ? " · Binary" : "")
    }
}

@MainActor
struct DeliveryStopControls: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var stop: ActiveDeliveryStop

    var body: some View {
        if stop.current(model) {
            VStack(alignment: .leading, spacing: 6) {
                switch stop.phase {
                case .available(let issue):
                    if !issue.isEmpty { Text(verbatim: issue) }
                    Button("Request stop…") { stop.check(model, confirming: false) }
                        .desktopAction(.secondary)
                        .help("Check whether this request can still be stopped before confirming.")
                case .checking:
                    ProgressView("Checking the active request…").controlSize(.small)
                case .confirm(let active):
                    Text(verbatim: active.deliveryLabel + " · " + stop.delivery.comparison.target.title +
                         " · " + stop.delivery.preview["repository"].text)
                    Text(verbatim: "Operation · " + stop.saved.operationID).textSelection(.enabled)
                    Text(verbatim: DeliveryAction.cancel.effect)
                    HStack {
                        Button("Keep running") { stop.keepRunning() }.desktopAction(.secondary)
                        Button("Confirm stop request") { stop.check(model, confirming: true) }.desktopAction(.destructive)
                    }
                case .sent(let note):
                    Text(verbatim: note)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

@MainActor
struct ReviewDelivery: View {
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    @ObservedObject var draft: DeliveryDraft
    @Environment(\.studio) private var studio
    @Environment(\.controlActiveState) private var windowState
    private var preview: J { draft.preview }
    private var inputAction: DeliveryAction? {
        guard !preview["selected_input"].isNull else { return nil }
        return preview["actions"].items.compactMap { DeliveryAction(rawValue: $0.text) }.first { $0.publishesInput }
    }
    private var locked: Bool { model.busy || model.confirmation != nil || draft.reading || !model.terminalOwner.isEmpty }

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: studio.gap) {
                Text("Review pull request").font(studio.title)
                if let stop = model.activeDeliveryStop, stop.delivery.comparison === comparison {
                    DeliveryStopControls(model: model, stop: stop)
                }
                Text(verbatim: model.project["display_name"].text + " · " + comparison.target.title).font(.headline)
                let notice = model.state.targetNotice(for: model.task)
                if comparison.target.canInspectDelivery(model), notice["state"].oneOf("changed", "held", "unavailable"),
                   let advisory = notice.targetAdvisory {
                    Text(verbatim: advisory + ". Open Review target changes on the task before delivery.")
                        .foregroundColor(studio.colors.warning)
                }
                Text(comparison.target.single ? "Single agent · Human acceptance and recorded checks" : model.task.acceptedByService
                     ? "TRIP · Accepted by Argus Prime on this Mac. You decide whether to publish."
                     : "TRIP · Acceptance alone does not authorize publication.")
                Text("Review uses your GitHub CLI sign-in. Pushing shares every listed commit, including earlier versions and deleted files. Public repositories are visible to everyone. CI may run. Merge needs separate approval.")
                Text("Large transfers can take several minutes. An interruption after you send a request can leave the outcome unconfirmed. Checking the outcome won’t resend the request.")
                TaskPlaces(state: model.state, task: model.task)
                let plan = model.state.workspacePlan(for: model.task)
                if !plan["edits"].items.isEmpty {
                    Text(verbatim: plan.editSummary).textSelection(.enabled)
                    Text("If the versions differ, review and commit them to the target through your normal workflow. Refresh this review after the remote target changes.")
                }
                let record = model.state.delivery(for: comparison.target.deliveryRequest)
                if !record.isNull && (!draft.current(model) || !preview.matchesDeliveryRecord(record)) {
                    Text("Last recorded for this result").font(.headline)
                    Text(verbatim: record.deliveryStatusLines.joined(separator: "\n")).textSelection(.enabled)
                }
                if !preview.isNull {
                    Text(draft.current(model) ? "Pull request preview" : "Earlier preview · Refresh before approving")
                        .font(.headline)
                    Text(verbatim: preview.deliveryStatusLines.joined(separator: "\n")).font(.headline)
                    Text(verbatim: preview.destinationDescription).textSelection(.enabled)
                    if draft.current(model), let url = URL(string: preview["pr_url"].text), preview["pr_url"].present {
                        Link("Open PR on GitHub", destination: url)
                    }
                    if preview["state"] == "queued" {
                        Text("GitHub has queued the merge. Check the PR outcome again after the queue runs.")
                    } else if preview["state"] == "closed" {
                        Text("This PR closed without a confirmed merge. Dependent tasks still need verified changes.")
                    } else if preview["state"].oneOf("failed", "interrupted", "conflict") {
                        Text("Check the current PR and branch before taking another action. Refreshing does not repeat the request.")
                    } else if preview["state"] == "blocked" {
                        Text("Resolve the hold above, then refresh the workspace and pull request.")
                    }
                    if preview["state"] == "merged" {
                        Text("Your checkout is unchanged. Before starting dependent tasks, make sure their starting branch contains these changes.")
                    }
                }
                if preview["title"].isString || draft.title != nil || draft.body != nil { editor }
                if draft.method != nil {
                    Button("Clear method and refresh") {
                        draft.method = nil
                        draft.review(model, comparison: comparison)
                    }.disabled(locked)
                }
                if !draft.feedback.isEmpty && !draft.current(model) {
                    Text("Retained feedback").font(.headline)
                    Text(verbatim: draft.feedback).textSelection(.enabled)
                    Button("Discard feedback and refresh") {
                        draft.feedback = ""
                        draft.review(model, comparison: comparison)
                    }.disabled(locked)
                }
                if let issue = draft.inputIssue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                if !draft.issue.isEmpty { Text(verbatim: draft.issue).foregroundColor(studio.colors.warning) }
                else if !draft.reading && !draft.current(model) { Text("Refresh before approving. Earlier details may be out of date.") }
                HStack {
                    Button("Refresh pull request") { draft.review(model, comparison: comparison) }
                        .disabled(locked || draft.inputIssue != nil)
                    Button(preview["remote_head"].present || preview["pr_number"].number != nil ? "Close review" : "Keep local") { comparison.showingDelivery = false }
                        .disabled(locked).help("Close this review without writing to GitHub. Existing remote changes remain.")
                    if draft.reading { ProgressView("Checking GitHub…").controlSize(.small) }
                }
                if !preview.isNull {
                    Text(verbatim: preview.reviewEvidence.joined(separator: "\n")).textSelection(.enabled)
                    if !preview["hooks"].items.isEmpty {
                        Text("Pre-push hooks may run project code after you approve a push. Review the listed hooks first.")
                    }
                    if case .array = preview["files"] {
                        Text("Changes against target · \(preview["files"].items.count)").font(.headline)
                        inventory(preview["files"].items)
                        let history = preview["actions"].items.contains("update") ? "New commits to push" :
                            (preview["actions"].items.contains("open") ? "Already pushed commits" : "Outgoing commits")
                        Text(verbatim: history + " · " + String(preview["commits"].items.count)).font(.headline)
                        ForEach(preview["commits"].items, id: \.commitID) { commit in
                            if commit["commit"] == preview["selected_input"]["commit"] {
                                Text("Selected starting input · Separate from agent changes").font(.headline)
                            }
                            Text(verbatim: commit["subject"].text).font(.headline)
                            Text(verbatim: commit["parent"].text + " → " + commit["commit"].text).textSelection(.enabled)
                            inventory(commit["files"].items)
                        }
                    }
                    if !preview["selected_input"].isNull {
                        if inputAction == .update {
                            Text("Retained input · Already published in this PR. Only the new commits above will be pushed.").font(.headline)
                        }
                        Text(verbatim: preview.inputHistoryLines.joined(separator: "\n")).textSelection(.enabled)
                        if let inputAction {
                            let verified = draft.current(model) && comparison.verified && preview.inputHistoryShown(for: inputAction) &&
                                preview.matchesSelectedInput(plan) && preview["target_branch"].sameBranch(plan["branch"]) &&
                                preview["branch"] == plan["task_branch"] && preview["head"] == plan["task_head"]
                            let consent = preview.deliveryCreationMode == .pushOnly
                                ? "I authorize pushing the listed input commit and versions to the task branch, including content later removed."
                                : inputAction == .update
                                ? "I authorize keeping the listed input commit and versions in this PR, including content later removed."
                                : "I authorize including the listed input commit and versions in this PR, including content later removed."
                            Toggle(consent, isOn: $draft.allowInput)
                                .disabled(!verified || locked || model.deliveryBlock != nil || model.workspaceIndex.restoreHeld)
                            if !verified { Text("Verify the saved comparison and refresh the complete outgoing history before sharing this input.") }
                        }
                    }
                    if draft.current(model) { actions }
                }
            }.padding(studio.inset).frame(maxWidth: 920, alignment: .leading)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .onAppear { comparison.load(model) }
        .onDisappear { draft.invalidate("Refresh to check the current pull request.") }
        .onChange(of: windowState) { state in
            if state != .key && !model.busy && model.confirmation == nil { draft.allowInput = false }
        }
        .onChange(of: model.binding) { _ in
            if !draft.current(model) && draft.issue.isEmpty { draft.invalidate("The workspace changed. Refresh before approving.") }
        }
    }

    @ViewBuilder private var editor: some View {
        if !preview["pr_number"].isNull {
            Text("Pull request text · Read only").font(.headline)
            Text(verbatim: preview["title"].text).textSelection(.enabled)
            Text(verbatim: preview["body"].text).textSelection(.enabled)
            Text("A push updates only the branch. Edit the title or description on GitHub.")
            if draft.textDiffers {
                Text("Retained local edits · These will not be sent").font(.headline)
                if let title = draft.title { Text(verbatim: title).textSelection(.enabled) }
                if let body = draft.body { Text(verbatim: body).textSelection(.enabled) }
            }
        } else {
            let editable = preview["actions"].items.contains { $0.oneOf("create", "open") }
            TextField("PR title", text: Binding(get: { draft.title ?? preview["title"].text }, set: { draft.title = $0 }))
                .textFieldStyle(.roundedBorder).disabled(locked || !editable)
            TextEditor(text: Binding(get: { draft.body ?? preview["body"].text }, set: { draft.body = $0 }))
                .frame(minHeight: 108).accessibilityLabel("PR description").disabled(locked || !editable)
            if draft.hasTextEdits {
                Button("Check current PR text") { draft.review(model, comparison: comparison, currentText: true) }
                    .disabled(locked || draft.inputIssue != nil)
            }
        }
        if !preview["pr_number"].isNull && preview["state"].oneOf("open", "ready") && !preview["methods"].items.isEmpty {
            Picker("Merge method", selection: Binding(get: { draft.method ?? preview["method"].text }, set: { draft.method = $0 })) {
                if draft.method == nil && preview["method"].isNull { Text("Choose a method").tag("") }
                ForEach(preview["methods"].items.map(\.text), id: \.self) { Text(verbatim: $0).tag($0) }
            }.disabled(locked)
        }
        if draft.hasTextEdits {
            Button("Discard edits and refresh") {
                draft.title = nil
                draft.body = nil
                draft.review(model, comparison: comparison)
            }.disabled(locked)
        }
    }

    @ViewBuilder private func inventory(_ files: [J]) -> some View {
        ForEach(files, id: \.filePath) { file in
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: file.fileSummary).font(.headline)
                if file["hash"].present { Text(verbatim: file["hash"].text).font(.caption.monospaced()) }
                Text(verbatim: file["detail"].text).font(.callout.monospaced())
            }.textSelection(.enabled).fixedSize(horizontal: false, vertical: true).studioCard()
        }
    }

    @ViewBuilder private var actions: some View {
        if model.busy {
            Text("An operation is in progress. Argus Prime will check the outcome when it returns.")
        } else if let block = model.deliveryBlock {
            Text(verbatim: block)
        } else if !preview["actions"].items.isEmpty {
            if comparison.loading {
                ProgressView("Verifying saved comparison…").controlSize(.small)
            } else if !comparison.verified {
                Button("Verify saved result") { comparison.load(model, retry: true) }.disabled(locked || comparison.loading)
            }
            if model.workspaceIndex.restoreHeld {
                Text("Check the restore hold in Diagnostics before authorizing a publication.")
            }
            ForEach(preview["actions"].items.map(\.text), id: \.self) { name in
                if let action = DeliveryAction(rawValue: name) {
                    let review = DeliveryReview(comparison: comparison, draft: draft, preview: preview, action: action)
                    let available = review.matches(review.command, model: model)
                    Text(verbatim: review.effect).font(.callout)
                    let feedbackIssue = action == .rework ? draft.feedbackIssue : nil
                    if action == .rework {
                        Text("Feedback for this revision").font(.headline)
                        Text(verbatim: "Up to \(J.prFeedbackLimit) UTF-8 bytes. Leave out secrets and attribution.").font(.callout)
                        TextEditor(text: $draft.feedback).frame(minHeight: 96)
                            .accessibilityLabel("Feedback for this revision").disabled(locked)
                        if let feedbackIssue {
                            Text(verbatim: feedbackIssue).font(.callout).foregroundColor(studio.colors.warning)
                        }
                    }
                    if action.publishesInput && !preview["selected_input"].isNull && !draft.allowInput {
                        Text("Review the selected input above and authorize sharing it for this step.")
                    } else if !available && !locked && !comparison.loading && feedbackIssue == nil {
                        Text("Check the saved comparison, task branch and latest request status. Refresh the workspace and pull request before approving.")
                            .foregroundColor(studio.colors.warning)
                    }
                    if let title = review.title {
                        Button(action == .create || action == .open ? title : title + "…") { model.reviewDelivery(review) }
                            .desktopAction(action == .cancel || action == .merge ? .destructive : .primary)
                            .disabled(locked || !available)
                    }
                }
            }
        }
    }
}

private extension J {
    var commitID: String { self["commit"].text }
    var filePath: String { self["path"].text }
}
