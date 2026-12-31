import AppKit

struct BoardNotice: Equatable {
    let revision: Int64
    let stamp: String

    init?(revision: String, stamp: String?) {
        guard let stamp, J.string(stamp).validBoardStamp, let revision = J.string(revision).boardRevision else { return nil }
        self.revision = revision
        self.stamp = stamp
    }
}

/// The latest poll as a full read sees it. A poll without a usable stamp still names a revision.
struct BoardRequirement: Equatable {
    let revision: Int64?
    let notice: BoardNotice?
    let targetDigest: String?
    let invalidation: Int

    /// Whether a read that began under an earlier requirement also satisfies this one.
    /// A matching stamp never excuses an older revision.
    func isMet(by snapshot: J, startedUnder earlier: BoardRequirement?) -> Bool {
        guard invalidation == earlier?.invalidation, let revision,
              let loaded = snapshot["revision"].boardRevision, loaded >= revision,
              targetDigest == earlier?.targetDigest || targetDigest == snapshot.fields["target_observation"]?.text
        else { return false }
        return self == earlier || loaded > revision || (notice != nil && notice?.stamp == snapshot["display_stamp"].text)
    }
}

/// The last full read, with the notice it started after.
struct BoardStampRecheck {
    let notice: BoardNotice?
    let loadedRevision, loadedStamp: J

    init(_ notice: BoardNotice?, state: J) {
        self.notice = notice
        loadedRevision = state["revision"]
        loadedStamp = state["display_stamp"]
    }

    func covers(_ notice: BoardNotice, state: J) -> Bool {
        self.notice == notice && loadedRevision == state["revision"] && loadedStamp == state["display_stamp"]
    }
}

struct BoardConfirmation {
    let baseline: BoardBaseline
    let revision: Int64
    let time: Date
}

/// Cards can appear in their new column before disappearing from the old one.
struct BoardVisibility {
    private var appearances: [String: Int] = [:]

    mutating func appeared(_ id: String) { appearances[id, default: 0] += 1 }

    mutating func disappeared(_ id: String) {
        let remaining = (appearances[id] ?? 0) - 1
        appearances[id] = remaining > 0 ? remaining : nil
    }

    func contains(_ id: String) -> Bool { appearances[id] != nil }
}

struct BoardOpening {
    let id = UUID()
    let project, task: J
    // Closing the window doesn't always suspend the model.
    let window: NSWindow?

    func matches(_ state: J) -> Bool {
        let currentProject = state.row("projects", project.id), currentTask = state.row("tasks", task.id)
        return !currentProject.isNull && !currentTask.isNull &&
            currentProject["version"] == project["version"] &&
            currentProject["repository_identity"] == project["repository_identity"] &&
            currentTask["project_id"] == task["project_id"] && currentTask["version"] == task["version"] &&
            currentTask["active_attempt"]["id"] == task["active_attempt"]["id"]
    }
}

struct BoardBaseline: Equatable, Sendable {
    static let path = "/api/state/board"
    static let taskLimit = 40
    static let responseLimit = 256 * 1024

    let incarnation, projectID: String
    let projectVersion: Int64
    let taskCount, readyCount: Int64
    let rows: [J]

    init?(incarnation: String, project: J, tickets: [WorkspaceTicket], visible: BoardVisibility) {
        guard let version = project["version"].number else { return nil }
        let rows = tickets.filter { visible.contains($0.id) }.map { Self.row($0.task) }
        guard rows.count <= Self.taskLimit, rows.allSatisfy(\.validBoardRow) else { return nil }
        self.incarnation = incarnation
        projectID = project.id
        projectVersion = version
        taskCount = Int64(tickets.count)
        readyCount = Int64(tickets.filter { $0.task["lifecycle"] == "ready" }.count)
        self.rows = rows
    }

    private static func row(_ task: J) -> J {
        let attempt = task["active_attempt"]
        return ["id": task["id"], "version": task["version"], "title": task["title"], "priority": task["priority"],
                "lifecycle": task["lifecycle"], "attention": task["attention"],
                "attempt": attempt.isNull ? .null : ["id": attempt["id"], "status": attempt["status"], "phase": attempt["phase"]]]
    }

    func query(token: String, minimumRevision: Int64) -> J {
        ["version": 1, "incarnation": .string(incarnation), "project_id": .string(projectID),
         "project_version": .int(projectVersion), "minimum_revision": .string(String(minimumRevision)),
         "token": .string(token), "task_ids": .array(rows.map { $0["id"] })]
    }

    func covers(_ other: BoardBaseline) -> Bool {
        incarnation == other.incarnation && projectID == other.projectID && projectVersion == other.projectVersion &&
            taskCount == other.taskCount && readyCount == other.readyCount && other.rows.allSatisfy(rows.contains)
    }

    func matches(_ page: J) -> Bool {
        page["task_count"].number == taskCount && page["ready_count"].number == readyCount &&
            page["rows"].items.count == rows.count &&
            zip(page["rows"].items, rows).allSatisfy { $0.sameBoardValue($1) }
    }
}

extension NativeClient {
    /// Returns the confirmed revision, or nil when the page differs from the displayed board.
    func confirmBoard(_ baseline: BoardBaseline, token: String, minimumRevision: Int64) async throws -> Int64? {
        let page = try await read(BoardBaseline.path, body: baseline.query(token: token, minimumRevision: minimumRevision))
        return baseline.matches(page) ? page["revision"].boardRevision : nil
    }
}

extension J {
    var validBoardStamp: Bool {
        guard text.hasPrefix("v1:") else { return false }
        return J.string(String(text.dropFirst(3))).validWorkspaceKey
    }

    var validBoardQuery: Bool {
        guard hasExactly(Self.boardQueryKeys), self["version"] == 1,
              self["incarnation"].boundedIdentifier, self["project_id"].boardIdentifier,
              (self["project_version"].number ?? -1) >= 0, self["minimum_revision"].boardRevision != nil,
              let token = UUID(uuidString: self["token"].text), token.uuidString.lowercased() == self["token"].text,
              case .array(let ids) = self["task_ids"], ids.count <= BoardBaseline.taskLimit else { return false }
        return ids.allSatisfy(\.boardIdentifier) && Set(ids.map(\.text)).count == ids.count
    }

    func matchesBoardPage(_ query: J) -> Bool {
        guard hasExactly(Self.boardQueryKeys + ["revision", "task_count", "ready_count", "rows"]),
              Self.boardQueryKeys.allSatisfy({ self[$0].sameBoardValue(query[$0]) }),
              let floor = query["minimum_revision"].boardRevision,
              let revision = self["revision"].boardRevision, revision >= floor,
              let total = self["task_count"].number, let ready = self["ready_count"].number,
              ready >= 0, ready <= total, case .array(let rows) = self["rows"], rows.count <= total else { return false }
        let ids = query["task_ids"].items
        return rows.count == ids.count && zip(rows, ids).allSatisfy { $0.validBoardRow && $0["id"].sameBoardValue($1) }
    }

    private static var boardQueryKeys: [String] {
        ["version", "incarnation", "project_id", "project_version", "minimum_revision", "token", "task_ids"]
    }

    fileprivate var validBoardRow: Bool {
        let attempt = self["attempt"]
        return hasExactly(["id", "version", "title", "priority", "lifecycle", "attention", "attempt"]) &&
            self["id"].boardIdentifier && (self["version"].number ?? -1) >= 0 && self["priority"].number != nil &&
            has("title", "lifecycle", "attention") &&
            (attempt.isNull || (attempt.hasExactly(["id", "status", "phase"]) && attempt.has("id", "status", "phase")))
    }

    fileprivate var boardRevision: Int64? {
        guard let value = Int64(text), value >= 0, String(value) == text else { return nil }
        return value
    }

    private var boardIdentifier: Bool { present && text.utf8.count <= 256 }

    private func hasExactly(_ keys: [String]) -> Bool {
        fields.count == keys.count && keys.allSatisfy { fields[$0] != nil }
    }

    // Swift strings compare canonically equivalent Unicode as equal. The host identifies raw UTF-8.
    fileprivate func sameBoardValue(_ other: J) -> Bool {
        switch (self, other) {
        case (.string(let left), .string(let right)): return left.utf8.elementsEqual(right.utf8)
        case (.array(let left), .array(let right)):
            return left.count == right.count && zip(left, right).allSatisfy { $0.sameBoardValue($1) }
        case (.object(let left), .object(let right)):
            return left.count == right.count && left.allSatisfy { key, value in right[key]?.sameBoardValue(value) == true }
        default: return self == other
        }
    }
}
