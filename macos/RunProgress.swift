import Foundation

struct RunProgress: Codable, Equatable, Sendable {
    let projectID, taskID, attemptID: String
    let automatic: Bool
    let savedAt: Date
    private let progressText: String
    private var note: String?
    var summary: String {
        guard let note else { return progressText }
        return progressText + "\nYour note · " + note
    }

    func belongs(to task: J) -> Bool {
        taskID == task.id && projectID == task["project_id"].text && attemptID == task["active_attempt"].id
    }

    static func live(in state: J) -> [RunProgress] {
        let tasks = Set(state["active_sessions"].items.compactMap { session -> String? in
            guard session["status"] == "running", session["setup_operation_id"].isNull,
                  session["provider_failure_holds"].items.isEmpty else { return nil }
            return session["attempt_id"].text
        })
        guard !tasks.isEmpty else { return [] }
        return state["tasks"].items.compactMap { task in
            guard tasks.contains(task["active_attempt"].id), task["lifecycle"] == "in_progress",
                  !task["archived"].flag, !task["workflow"]["agent_check"].flag else { return nil }
            return RunProgress(task: task, state: state)
        }
    }

    init?(task: J, state: J, note: String? = nil) {
        let attempt = task["active_attempt"]
        guard !task.id.isEmpty, !task["project_id"].text.isEmpty, !attempt.id.isEmpty else { return nil }
        projectID = task["project_id"].text
        taskID = task.id
        attemptID = attempt.id
        automatic = note == nil
        savedAt = Date()
        let progress = task["progress"]
        var lines = ["Goal · " + Self.excerpt(task["title"].text, 320),
                     "Phase · " + desktopWords(attempt["phase"].text)]
        if !task["description"].text.isEmpty {
            lines.append(Self.excerpt(task["description"].text, 1200))
        }
        if !progress["last_meaningful_event"].text.isEmpty {
            lines.append("Last step · " + Self.excerpt(progress["last_meaningful_event"].text, 280)
                         + " · " + progress["last_meaningful_at"].text)
        }
        if !progress["waiting_reason"].text.isEmpty {
            lines.append("Status · " + Self.excerpt(progress["waiting_reason"].text, 480))
        }
        let reports = state["active_sessions"].items.compactMap { session -> String? in
            let report = session["latest_invocation_report"]
            guard session["task_id"] == task["id"], session["attempt_id"] == attempt["id"],
                  !report.id.isEmpty else { return nil }
            return session["role"].text.roleTitle + " · " + desktopWords(report["outcome"].text)
        }
        if !reports.isEmpty { lines.append("Reports · " + Self.excerpt(reports.joined(separator: ", "), 400)) }
        if task["workflow"]["family"] == "single_agent" {
            let checks = task["workflow"]["run"]["checks"].items
            let pending = checks.filter { !$0["latest_run_passed"].flag }.count
            lines.append(checks.isEmpty ? "Checks · No results listed" : "Checks · \(pending) of \(checks.count) without a recorded pass")
        } else {
            let checks = state["trip_task_verification"].items.filter {
                $0["attempt_id"] == attempt["id"] && ($0["required"].flag || $0["required"] == 1)
            }
            let names = checks.map { row -> String in
                let check = state.row("trip_checks", row["check_id"].text)
                return check["check_key"].text.isEmpty ? "Unnamed check" : check["check_key"].text
            }
            lines.append(names.isEmpty ? "Checks · No required checks listed. Confirm verification in Decisions."
                         : "Required checks to verify on the result · " + Self.excerpt(names.joined(separator: ", "), 640))
        }
        let next = progress["next_operation"].text
        lines.append("Next step · " + (next.isEmpty ? "Review the current task and outstanding checks in Decisions." : Self.excerpt(next, 320)))
        if let note, !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            self.note = Self.excerpt(note, 2048)
        }
        progressText = lines.map { sensitivePermissionText($0) ? "[Possible credentials omitted]" : $0 }
            .joined(separator: "\n")
    }

    static func excerpt(_ text: String, _ limit: Int) -> String {
        guard text.utf8.count > limit else { return text }
        return String(decoding: text.utf8.prefix(limit), as: UTF8.self) + " […]"
    }

    static func merge(_ updates: [RunProgress], into saved: [RunProgress]) -> [RunProgress] {
        var result = saved
        for var update in updates {
            if let index = result.firstIndex(where: {
                $0.automatic == update.automatic && $0.projectID == update.projectID &&
                $0.taskID == update.taskID && $0.attemptID == update.attemptID
            }) {
                guard update.savedAt > result[index].savedAt,
                      !update.automatic || update.summary != result[index].summary else { continue }
                if !update.automatic && update.note == nil { update.note = result[index].note }
                result.remove(at: index)
            }
            result.insert(update, at: 0)
        }
        return [false, true].flatMap { automatic in result.filter { $0.automatic == automatic }.prefix(32) }
    }
}
