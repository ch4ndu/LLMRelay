import SwiftUI

// A repair can publish the same bytes and even reuse a candidate snapshot.
struct ReviewedResult: Codable, Equatable {
    let attempt, snapshot, candidate, result, publicationSnapshot, publishedAt: String

    init?(task: J) {
        let active = task["active_attempt"]
        let run = task["workflow"]["run"]
        let single = task["workflow"]["family"] == "single_agent"
        let binding = single ? run["result"] : active["candidate_publication"]
        attempt = active.id
        snapshot = single ? binding["snapshot_id"].text : active["accepted_snapshot_id"].text
        candidate = active["candidate_hash"].text
        result = binding.id
        publicationSnapshot = binding["snapshot_id"].text
        publishedAt = single ? "" : binding["completed_at"].text
        guard !attempt.isEmpty, !snapshot.isEmpty, !result.isEmpty, !publicationSnapshot.isEmpty,
              !candidate.isEmpty, !task["lifecycle"].oneOf("done", "cancelled"), !task["archived"].flag else { return nil }
        if single {
            guard run["attempt_id"] == active["id"], binding["candidate_hash"] == active["candidate_hash"],
                  active["phase"].oneOf("awaiting_human", "awaiting_checks"), run["probe_admission_id"].isNull else { return nil }
        } else {
            guard task["lifecycle"] == "awaiting_review", active["phase"] == "awaiting_human_review",
                  !publishedAt.isEmpty else { return nil }
        }
        let file = task.row("snapshots", snapshot)
        guard file["attempt_id"] == active["id"], file["manifest_hash"].text == candidate,
              file["complete"].flag || file["complete"] == 1 else { return nil }
    }

    func matches(_ command: J, taskID: String) -> Bool {
        guard command["task_id"].text == taskID, command["attempt_id"].text == attempt else { return false }
        if publishedAt.isEmpty {
            return command["kind"] == "request_rework" && command["result_binding_id"].text == result &&
                command["candidate_hash"].text == candidate
        }
        return command["kind"] == "human_review" && command["decision"] == "request_changes"
    }
}

extension DesktopForm.Scope {
    static func review(identity: DesktopIdentity, project: J, task: J) -> Self? {
        guard let review = ReviewedResult(task: task), project.has("id", "repository_identity", "repository_path"),
              !task.id.isEmpty, task["project_id"] == project["id"] else { return nil }
        return Self(identity: identity, kind: .review, projectID: project.id,
                    repository: project["repository_identity"].text, path: project["repository_path"].text,
                    baseRevision: project["base_revision"].text, projectVersion: 0,
                    taskID: task.id, taskVersion: nil, setupID: "", setupRevision: "", reviewedResult: review)
    }

    func sameReview(as current: Self) -> Bool {
        guard kind == .review, reviewedResult != nil, identity.instanceKey == current.identity.instanceKey else { return false }
        var comparison = current
        comparison.identity = identity
        return comparison == self
    }
}

struct ReviewDraft {
    var feedback = ""
    var notes: [ReviewNote] = []
    var text: String { ReviewNote.payload(feedback, notes: notes) }
    var title: String {
        let count = notes.count + (feedback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? 0 : 1)
        return "Draft feedback (\(count))"
    }
    var fields: J {
        ["feedback": .string(feedback), "notes": .array(notes.map { note in
            ["id": .string(note.id.uuidString), "path": .string(note.path), "side": .string(note.side),
             "start": .int(Int64(note.start)), "end": .int(Int64(note.end)), "text": .string(note.text)]
        })]
    }

    init() {}

    init?(_ fields: J) {
        guard fields.fields.count == 2, case .string(let value) = fields["feedback"],
              case .array(let rows) = fields["notes"] else { return nil }
        feedback = value
        var seen = Set<UUID>()
        for row in rows {
            guard row.fields.count == 6, let id = UUID(uuidString: row.id), seen.insert(id).inserted,
                  row.has("text", "path"), row["side"].oneOf("before", "after"),
                  let start = row["start"].number, let end = row["end"].number,
                  start > 0, end >= start, end <= 20_000 else { return nil }
            notes.append(ReviewNote(id: id, path: row["path"].text, side: row["side"].text,
                                    start: Int(start), end: Int(end), text: row["text"].text))
        }
    }

    func followUpRequest(_ task: J) -> String {
        let result = task["workflow"]["run"]["result"]
        return """
        Follow up on \(task["title"].text)

        \(text)

        Source task \(task.id)
        Result \(result.id) · Snapshot \(result["snapshot_id"].text)
        Reviewed candidate \(result["candidate_hash"].text)
        Check that the relevant changes are present before editing. If they’re missing, ask how to bring them into this workspace.
        """
    }
}

@MainActor
extension DesktopModel {
    func reviewForm(_ target: ChangeTarget) -> DesktopForm? {
        guard let scope = target.reviewScope else { return nil }
        return reviewForms.first { $0.scope.sameReview(as: scope) }
    }

    func review(for target: ChangeTarget) -> ReviewDraft {
        reviewForm(target).flatMap { ReviewDraft($0.fields) } ?? ReviewDraft()
    }

    func reviewIssue(_ target: ChangeTarget) -> String? {
        guard target.reviewScope != nil else { return "Refresh to verify the saved result before commenting." }
        guard formsAvailable else { return "Refresh to check local feedback before continuing." }
        guard let form = reviewForm(target) else { return nil }
        switch formStatus(form) {
        case .uncertain:
            return "Your feedback may have been sent. Check request status and task history before starting another run."
        case .stale: return "This result changed. Open Decisions to copy your earlier comments."
        default: return nil
        }
    }
}

@MainActor
struct ReviewSaveStatus: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    let target: ChangeTarget

    var body: some View {
        if let form = model.reviewForm(target) {
            switch model.formStatus(form) {
            case .failed:
                HStack {
                    Label("Couldn’t save feedback on this Mac. Copy it before leaving.", systemImage: "exclamationmark.triangle")
                        .foregroundColor(studio.colors.bad)
                    Button("Retry") { model.flushForms() }.desktopAction(.secondary)
                }
            case .saving: ProgressView("Saving feedback…").controlSize(.small)
            case .saved: Label("Feedback saved on this Mac", systemImage: "checkmark.circle").foregroundColor(studio.colors.good)
            default: EmptyView()
            }
        }
    }
}
