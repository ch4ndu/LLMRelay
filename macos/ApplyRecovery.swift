import SwiftUI

extension DesktopRequest {
    func replacementRemoteRetry(in snapshot: J) -> J? {
        guard path == "/api/command", kind == "retry_workspace_reservation", let body else { return nil }
        // A failed retry replaces the original replacement_remote stage with the failed preparation step.
        let linked = snapshot["target_notices"].items.contains {
            $0.matches(body, "task_id", "attempt_id") && $0["other_task_id"].present
        }
        return snapshot["recovery"].items.first { record in
            let detail = record["detail"]
            return record["state"] == "attention_required" && record.matches(body, "attempt_id") &&
                detail["kind"] == "workspace_reservation" && detail.matches(body, "task_id", "attempt_id", "workspace_id") &&
                (detail["observed_filesystem"]["stage"] == "replacement_remote" || linked)
        }
    }
}

extension J {
    func delivery(for target: J) -> J {
        guard target.deliveryTargetValid else { return .null }
        return self["deliveries"].items.first {
            $0["target"]["task_id"] == target["task_id"] && $0["target"].sameDeliveryTarget(target)
        } ?? .null
    }

    func matchesDeliveryRecord(_ record: J) -> Bool {
        self["target"].sameDeliveryTarget(record["target"]) &&
            matches(record, "operation_id", "state") &&
            (self["head"].isNull || record["commit"].isNull || self["head"] == record["commit"])
    }

    var acceptedDeliveryTarget: J {
        let attempt = self["active_attempt"]
        guard isolatedTask, self["lifecycle"] == "done", attempt["status"] == "done",
              attempt["human_acceptance_at"].present || acceptedByService, attempt["accepted_snapshot_id"].present else { return .null }
        return ["project_id": self["project_id"], "task_id": self["id"], "attempt_id": attempt["id"],
                "snapshot_id": attempt["accepted_snapshot_id"], "candidate_hash": attempt["candidate_hash"]]
    }

    var deliveryLabel: String {
        switch self["state"].text {
        case "local": return "No pull request recorded for this result"
        case "ready": return "Ready for pull request review"
        case "blocked": return "Pull request unavailable"
        case "pushing": return "Push in progress"
        case "pushed": return "Branch published · PR not confirmed"
        case "creating": return "Opening pull request"
        case "open": return "Pull request open"
        case "updating": return "Updating pull request"
        case "closed": return "Pull request closed without merge"
        case "merging": return "Merge in progress"
        case "queued": return "Merge queued · Not confirmed"
        case "merged": return "GitHub merge confirmed"
        case "interrupted", "failed", "conflict": return desktopWords(self["state"].text) + " · Check the PR outcome before continuing"
        case "rework": return "Changes requested locally · PR unchanged"
        default: return "Delivery status unknown"
        }
    }

    var deliveryStatusLines: [String] {
        var lines = [deliveryLabel]
        if self["commit"].present { lines.append("Accepted task commit · " + self["commit"].text) }
        if self["merged_commit"].present { lines.append("Merged revision · " + self["merged_commit"].text) }
        if self["operation_id"].present { lines.append("Last request · " + self["operation_id"].text) }
        if self["state"].oneOf("failed", "interrupted", "creating"), self["remote_head"].present,
           self["remote_head"] == self["head"], self["pr_number"].isNull {
            lines.append("The remote branch matches this revision. A pull request is still unconfirmed.")
        }
        if self["reason"].present { lines.append(self["reason"].text) }
        return lines
    }
}

extension SavedMutation {
    func targetReviewLookup(in snapshot: J, client: NativeClient) async throws -> J {
        let task = snapshot.row("tasks", taskID)
        let scope = task.targetReviewScope
        guard identity == client.identity, snapshot["incarnation"].text == identity.incarnation,
              let request, request.isTargetReview, let command = request.body,
              scope.sameTargetReviewOwner(command["target"]),
              snapshot.targetReviewPins(projectID: projectID, taskID: taskID) != nil else { throw DesktopError.stale }
        let view = try await client.read("/api/delivery/target", body: scope.targetReviewQuery(lookup: .string(operationID)))
        guard view.matchesTargetReviewPlan(in: snapshot),
              view["receipt"].isNull || view["receipt"]["request"] == command else { throw DesktopError.uncertain }
        return view
    }

    var inspectionDetail: String {
        if request?.historicalDelivery == true {
            return "Earlier copy request. Inspect the original files and task. The request cannot be resent."
        }
        return detail
    }

    var deliveryInspectionTarget: J? {
        if let deliveryScope { return deliveryScope["target"] }
        guard let request, request.historicalDelivery, var fields = request.body?["target"].fields else { return nil }
        fields["index"] = nil
        return .object(fields)
    }

    func deliveryStatus(in state: J, preview: J?) -> String {
        guard let target = deliveryInspectionTarget else { return "Review this request in its original workspace." }
        let record = state.delivery(for: target)
        let current = preview ?? record
        if let preview, !preview.matchesDeliveryRecord(record) {
            let reason = preview["reason"].present ? preview["reason"].text + "\n" : ""
            return reason + "Couldn’t match the local preview to the recorded operation. Check the original task in Changes. Nothing was resent."
        }
        if let deliveryScope, deliveryScope["action"] == "cancel" {
            guard let prior = deliveryScope.fields["prior"], prior.deliveryUUID,
                  current["target"].sameDeliveryTarget(target), current["operation_id"] == prior else {
                return "Stop request unconfirmed. Check the original operation in Changes. Nothing was resent."
            }
            return (["Original operation · " + prior.text, "Its status does not confirm the stop request. Nothing was resent."] +
                    current.deliveryStatusLines).joined(separator: "\n")
        }
        guard current["operation_id"].text == operationID, current["target"].sameDeliveryTarget(target) else {
            return "The service has not confirmed this request ID. Inspect the original task before removing the local record. Nothing was resent."
        }
        var lines = ["The operation ID matches this saved result. Nothing was resent."] + current.deliveryStatusLines
        if deliveryScope?["action"] == "create", current["state"] == "pushed" {
            lines.append(DeliveryAction.afterPush)
        }
        return lines.joined(separator: "\n")
    }
}

@MainActor
struct DeliveryStatus: View {
    @ObservedObject var model: DesktopModel
    let task: J
    var attemptID: String?
    var snapshotID: String?

    private func includes(_ source: J) -> Bool {
        if let attemptID, !source["attempt_id"].matchesIdentifier(.string(attemptID)) { return false }
        if let snapshotID, !source["snapshot_id"].matchesIdentifier(.string(snapshotID)) { return false }
        return true
    }

    var body: some View {
        let target = task.acceptedDeliveryTarget
        if target.deliveryTargetValid && includes(target) {
            let record = model.state.delivery(for: target)
            if model.readOnly || model.state.fields["deliveries"] == nil {
                Text("Delivery status unavailable. Refresh before making changes.").font(.callout)
            } else if record.isNull {
                Text("Accepted locally · No publication status recorded").font(.callout)
            } else {
                Text(verbatim: record.deliveryStatusLines.joined(separator: "\n"))
                    .font(.callout).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
        if !model.readOnly {
            let earlier = model.state["deliveries"].items.filter { row in
                let source = row["target"]
                return source["task_id"].matchesIdentifier(task["id"]) && source["project_id"].matchesIdentifier(task["project_id"]) &&
                    !source.sameDeliveryTarget(target) && includes(source)
            }
            if !earlier.isEmpty {
                StudioDisclosure("Earlier results · \(earlier.count)") {
                    ForEach(earlier.indices, id: \.self) { index in
                        let record = earlier[index]
                        let source = record["target"]
                        Text(verbatim: "Attempt · " + source["attempt_id"].text + "\nSnapshot · " + source["snapshot_id"].text)
                        Text(verbatim: record.deliveryStatusLines.joined(separator: "\n"))
                            .font(.callout).textSelection(.enabled)
                    }
                }
            }
        }
    }
}
