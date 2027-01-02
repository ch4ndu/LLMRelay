import SwiftUI

struct ReadAccess: Equatable {
    var tasks = false
    var search = false
    var export = false
    var details: Set<ReadCategory> = []

    var payload: J {
        var value: J = ["tasks": .bool(tasks), "search": .bool(search), "export": .bool(export)]
        if !details.isEmpty { value["details"] = .array(orderedDetails.map { .string($0.rawValue) }) }
        return value
    }

    var orderedDetails: [ReadCategory] { ReadCategory.details.filter(details.contains) }
    var categories: [ReadCategory] { tasks ? [.project, .tasks] + orderedDetails : [.project] }

    var summary: String {
        var parts = ["Project name"]
        if tasks { parts.append(Self.taskFields) }
        parts += orderedDetails.map(\.fields)
        if search { parts.append("Search") }
        if export { parts.append("Structured export") }
        return parts.joined(separator: " · ")
    }

    static let taskFields = "Task titles, status, priority and shared dependencies"

    func includes(_ other: ReadAccess) -> Bool {
        (tasks || !other.tasks) && (search || !other.search) && (export || !other.export) &&
            other.details.isSubset(of: details)
    }
}

extension ReadAccess: Decodable {
    private enum CodingKeys: String, CodingKey { case tasks, search, export, details }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        tasks = try fields.decode(Bool.self, forKey: .tasks)
        search = try fields.decode(Bool.self, forKey: .search)
        export = try fields.decode(Bool.self, forKey: .export)
        guard fields.contains(.details) else { return }
        let listed = try fields.decode([ReadCategory].self, forKey: .details)
        details = Set(listed)
        guard tasks, !listed.isEmpty, listed == orderedDetails else { throw DesktopError.invalid }
    }
}

enum ReadCategory: String, Decodable {
    case project, tasks, attempts, decisions, activity, workspaces, checks

    static let details: [ReadCategory] = [.attempts, .decisions, .activity, .workspaces, .checks]

    var title: String {
        switch self {
        case .project: return "Project"
        case .tasks: return "Tasks"
        case .attempts: return "Task attempts"
        case .decisions: return "Tool decisions"
        case .activity: return "Agent sessions"
        case .workspaces: return "Workspaces"
        case .checks: return "Check results"
        }
    }

    var fields: String {
        switch self {
        case .project: return "Project name"
        case .tasks: return ReadAccess.taskFields
        case .attempts: return "Task attempts with phase, status and creation time"
        case .decisions: return "Your tool decisions with choice, revision and time, without the command"
        case .activity: return "Agent sessions with role, phase and last recorded status"
        case .workspaces: return "Workspace type and recorded state, without its location"
        case .checks: return "Past check outcomes and finish times, without names or output"
        }
    }

    var limit: Int {
        switch self {
        case .project: return 1
        case .tasks: return 512
        case .attempts, .decisions, .activity, .workspaces, .checks: return 256
        }
    }
}

enum ReadQuery: Equatable {
    case list(ReadCategory)
    case search(ReadCategory, String)
    case export(ReadCategory)
    case detail(ReadCategory, String)

    var operation: String {
        switch self {
        case .list: return "list"
        case .search: return "search"
        case .export: return "export"
        case .detail: return "detail"
        }
    }

    var category: ReadCategory {
        switch self {
        case .list(let category), .search(let category, _), .export(let category), .detail(let category, _): return category
        }
    }

    func payload(cursor: String?) -> J {
        var value: J = ["operation": .string(operation), "category": .string(category.rawValue)]
        if case .search(_, let text) = self { value["text"] = .string(text) }
        if case .detail(_, let reference) = self { value["reference"] = .string(reference) }
        if let cursor { value["cursor"] = .string(cursor) }
        return value
    }
}

enum ApplicationReadRequest {
    case list
    case review(request: String, project: String, version: Int64, access: ReadAccess)
    case read(request: String, review: String, query: ReadQuery, cursor: String?)
    case allow(request: String, review: String, revision: String)
    case deny(request: String)
    case stop(request: String)

    var decides: Bool {
        switch self {
        case .allow, .deny, .stop: return true
        case .list, .review, .read: return false
        }
    }

    var target: String? {
        switch self {
        case .list: return nil
        case .review(let request, _, _, _), .read(let request, _, _, _), .allow(let request, _, _),
             .deny(let request), .stop(let request): return request
        }
    }

    fileprivate var payload: J {
        switch self {
        case .list: return ["kind": "list"]
        case .review(let request, let project, let version, let access):
            return ["kind": "review", "request": .string(request), "project_id": .string(project),
                    "project_version": .int(version), "access": access.payload]
        case .read(let request, let review, let query, let cursor):
            return ["kind": "read", "request": .string(request), "review": .string(review),
                    "query": query.payload(cursor: cursor)]
        case .allow(let request, let review, let revision):
            return ["kind": "allow", "request": .string(request), "review": .string(review),
                    "revision": .string(revision), "confirmed": true]
        case .deny(let request): return ["kind": "deny", "request": .string(request)]
        case .stop(let request): return ["kind": "stop", "request": .string(request)]
        }
    }
}

struct ReadShare: Decodable, Equatable {
    let projectId, review, revision: String
    let access: ReadAccess
}

struct ReadRequestRow: Decodable, Equatable, Identifiable {
    enum State: String, Decodable { case pending, allowed, denied, expired, stopped, changed }

    private enum CodingKeys: String, CodingKey { case request, label, state, requested, shared, secondsLeft }

    let request, label: String
    let state: State
    let requested: ReadAccess
    let shared: ReadShare?
    let secondsLeft: Int?
    private var received = Date()

    var id: String { request }
    var deadline: Date? { secondsLeft.map { received.addingTimeInterval(TimeInterval($0)) } }

    func matches(_ other: ReadRequestRow) -> Bool {
        request == other.request && label == other.label && requested == other.requested
    }

    fileprivate var valid: Bool {
        let live = state == .pending || state == .allowed
        return displayable(request, 64) && displayable(label, 16) && live == (secondsLeft != nil)
            && (0...600).contains(secondsLeft ?? 0) && (state != .allowed || shared != nil)
            && (shared.map { requested.includes($0.access) } ?? true)
    }
}

/// The closed set of facts a detail row can carry.
enum ReadFact: Equatable {
    case attempt(phase: String, status: String, created: String?)
    case decision(choice: String, revision: Int64, decided: String?)
    case session(role: String, phase: String, status: String)
    case workspace(kind: String, state: String)
    case check(outcome: String, finished: String?)

    fileprivate init?(_ type: String, _ fields: KeyedDecodingContainer<ReadItem.CodingKeys>) throws {
        func text(_ key: ReadItem.CodingKeys) throws -> String { try fields.decode(String.self, forKey: key) }
        func time(_ key: ReadItem.CodingKeys) throws -> String? { try fields.decode(String?.self, forKey: key) }
        switch type {
        case "task_attempt":
            self = .attempt(phase: try text(.phase), status: try text(.status), created: try time(.createdAt))
        case "tool_decision":
            self = .decision(choice: try text(.choice), revision: try fields.decode(Int64.self, forKey: .revision),
                             decided: try time(.decidedAt))
        case "agent_session":
            self = .session(role: try text(.role), phase: try text(.phase), status: try text(.status))
        case "workspace": self = .workspace(kind: try text(.kind), state: try text(.state))
        case "verification_run": self = .check(outcome: try text(.outcome), finished: try time(.finishedAt))
        default: return nil
        }
    }

    fileprivate var category: ReadCategory {
        switch self {
        case .attempt: return .attempts
        case .decision: return .decisions
        case .session: return .activity
        case .workspace: return .workspaces
        case .check: return .checks
        }
    }

    fileprivate var valid: Bool {
        func words(_ values: String...) -> Bool {
            values.allSatisfy { value in
                (1...64).contains(value.utf8.count) && value.utf8.allSatisfy { $0 == 95 || (97...122).contains($0) }
            }
        }
        func known(_ time: String?) -> Bool { time.map { $0.utf8.count == 20 && Self.date($0) != nil } ?? true }
        switch self {
        case .attempt(let phase, let status, let created): return words(phase, status) && known(created)
        case .decision(let choice, let revision, let decided): return words(choice) && revision > 0 && known(decided)
        case .session(let role, let phase, let status): return words(role, phase, status)
        case .workspace(let kind, let state): return words(kind, state)
        case .check(let outcome, let finished): return words(outcome) && known(finished)
        }
    }

    fileprivate var projection: J {
        func time(_ value: String?) -> J { value.map { J.string($0) } ?? .null }
        switch self {
        case .attempt(let phase, let status, let created):
            return ["type": "task_attempt", "phase": .string(phase), "status": .string(status), "created_at": time(created)]
        case .decision(let choice, let revision, let decided):
            return ["type": "tool_decision", "choice": .string(choice), "revision": .int(revision), "decided_at": time(decided)]
        case .session(let role, let phase, let status):
            return ["type": "agent_session", "role": .string(role), "phase": .string(phase), "status": .string(status)]
        case .workspace(let kind, let state):
            return ["type": "workspace", "kind": .string(kind), "state": .string(state)]
        case .check(let outcome, let finished):
            return ["type": "verification_run", "outcome": .string(outcome), "finished_at": time(finished)]
        }
    }

    fileprivate var label: String {
        switch self {
        case .attempt(let phase, let status, _): return "Attempt · \(readable(phase)) · \(readable(status))"
        case .decision(let choice, _, _): return "Tool decision · \(readable(choice))"
        case .session(let role, let phase, let status):
            return "\(readable(role)) · \(readable(phase)) · \(readable(status))"
        case .workspace(let kind, let state): return "\(readable(kind)) · \(readable(state))"
        case .check(let outcome, _): return "Check · \(readable(outcome))"
        }
    }

    fileprivate var note: String {
        switch self {
        case .attempt(_, _, let created): return "Created " + Self.shown(created)
        case .decision(_, let revision, let decided): return "Revision \(revision) · Decided " + Self.shown(decided)
        case .session: return "Last recorded status. The session may have changed since."
        case .workspace: return "Recorded state. The folder wasn’t checked."
        case .check(_, let finished):
            let time = finished == nil ? "No finish time recorded" : "Finished " + Self.shown(finished)
            return time + ". This doesn’t verify the current work."
        }
    }

    private static func date(_ time: String) -> Date? { ISO8601DateFormatter().date(from: time) }
    private static func shown(_ time: String?) -> String {
        time.flatMap(date)?.formatted(date: .abbreviated, time: .shortened) ?? "at an unknown time"
    }
}

struct ReadItem: Equatable, Identifiable {
    let reference: String
    let name, title, lifecycle: String?
    let priority: Int64?
    let dependsOn: [String]?
    let task: String?
    let fact: ReadFact?

    var id: String { reference }
    var label: String { title ?? name ?? fact?.label ?? "" }

    fileprivate func valid(in category: ReadCategory) -> Bool {
        let taskFields = title != nil && lifecycle != nil && priority != nil && dependsOn != nil
        let noTaskFields = title == nil && lifecycle == nil && priority == nil && dependsOn == nil
        let shaped: Bool
        switch category {
        case .project: shaped = name != nil && noTaskFields && task == nil && fact == nil
        case .tasks: shaped = taskFields && name == nil && task == nil && fact == nil
        case .attempts, .decisions, .activity, .workspaces, .checks:
            shaped = name == nil && noTaskFields && task.map { displayable($0, 64) } == true &&
                fact?.category == category && fact?.valid == true
        }
        return shaped && displayable(reference, 64) && label.utf8.count <= 1024
            && label.unicodeScalars.allSatisfy { $0.properties.generalCategory != .control }
    }

    fileprivate var projection: J {
        var value: J = fact?.projection ?? [:]
        value["reference"] = .string(reference)
        if let task { value["task"] = .string(task) }
        if let name { value["name"] = .string(name) }
        if let title { value["title"] = .string(title) }
        if let lifecycle { value["lifecycle"] = .string(lifecycle) }
        if let priority { value["priority"] = .int(priority) }
        if let dependsOn { value["depends_on"] = .array(dependsOn.map { .string($0) }) }
        return value
    }
}

extension ReadItem: Decodable {
    fileprivate enum CodingKeys: String, CodingKey {
        case reference, name, title, lifecycle, priority, dependsOn, task, type
        case phase, status, createdAt, choice, revision, decidedAt, role, kind, state, outcome, finishedAt
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        reference = try fields.decode(String.self, forKey: .reference)
        name = try fields.decodeIfPresent(String.self, forKey: .name)
        title = try fields.decodeIfPresent(String.self, forKey: .title)
        lifecycle = try fields.decodeIfPresent(String.self, forKey: .lifecycle)
        priority = try fields.decodeIfPresent(Int64.self, forKey: .priority)
        dependsOn = try fields.decodeIfPresent([String].self, forKey: .dependsOn)
        task = try fields.decodeIfPresent(String.self, forKey: .task)
        fact = try fields.decodeIfPresent(String.self, forKey: .type).flatMap { try ReadFact($0, fields) }
    }
}

struct ReadPage: Decodable, Equatable {
    let operation, revision: String
    let category: ReadCategory
    let format: String?
    let project: ReadItem?
    let total: Int
    let rows: [ReadItem]
    let nextCursor: String?

    // The service sends exactly these fields. Comparing the whole reply refuses anything else.
    fileprivate var projection: J {
        var value: J = ["kind": "page", "operation": .string(operation), "category": .string(category.rawValue),
                        "revision": .string(revision), "total": .int(Int64(total))]
        value["rows"] = .array(rows.map(\.projection))
        value["next_cursor"] = nextCursor.map { J.string($0) } ?? .null
        if let format { value["format"] = .string(format) }
        if let project { value["project"] = project.projection }
        return value
    }

    fileprivate func answers(_ query: ReadQuery, in body: J) -> Bool {
        let exporting = query.operation == "export"
        guard operation == query.operation, category == query.category, displayable(revision, 64),
              format == (exporting ? "agentpane-application-read-v1" : nil),
              nextCursor.map({ displayable($0, 128) }) ?? true else { return false }
        if exporting && category != .project {
            guard let project, project.valid(in: .project) else { return false }
        } else if project != nil { return false }
        return rows.count <= 25 && Set(rows.map(\.reference)).count == rows.count
            && rows.allSatisfy { $0.valid(in: category) } && projection == body
    }

    fileprivate func fits(at start: Int) -> Bool {
        let end = start + rows.count
        return total <= category.limit && end <= total && (end == total) == (nextCursor == nil)
    }

    fileprivate func structuredText() throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return String(decoding: try encoder.encode(projection), as: UTF8.self)
    }
}

private struct ReadDetail: Decodable {
    let operation, revision: String
    let category: ReadCategory
    let item: ReadItem
}

private struct ReadReview: Decodable {
    let request: ReadRequestRow
    let project: ReadItem
    let page: ReadPage
}

private struct ReadRequests: Decodable {
    let requests: [ReadRequestRow]
}

private struct ReadOutcome: Decodable {
    let request: ReadRequestRow
}

enum ApplicationReadReply {
    case requests([ReadRequestRow])
    case review(ReadRequestRow, project: String, page: ReadPage)
    case request(ReadRequestRow)
    case page(ReadPage)
    case item(ReadItem, revision: String)

    fileprivate init(_ body: J, answering request: ApplicationReadRequest) throws {
        let data = try JSONEncoder().encode(body)
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        switch request {
        case .list:
            guard body["kind"] == "requests" else { throw DesktopError.invalid }
            let rows = try decoder.decode(ReadRequests.self, from: data).requests
            guard rows.count <= 64, rows.allSatisfy(\.valid), Set(rows.map(\.request)).count == rows.count
            else { throw DesktopError.invalid }
            self = .requests(rows)
        case .review(let id, let project, _, let access):
            guard body["kind"] == "review" else { throw DesktopError.invalid }
            let review = try decoder.decode(ReadReview.self, from: data)
            guard review.request.request == id, review.request.valid, review.request.state == .pending,
                  let share = review.request.shared, share.projectId == project, share.access == access,
                  share.revision == review.page.revision,
                  review.page.answers(.list(access.tasks ? .tasks : .project), in: body["page"]),
                  review.project.valid(in: .project), review.project.projection == body["project"]
            else { throw DesktopError.invalid }
            self = .review(review.request, project: review.project.label, page: review.page)
        case .read(_, _, let query, _):
            if case .detail(let category, let reference) = query {
                guard body["kind"] == "item" else { throw DesktopError.invalid }
                let detail = try decoder.decode(ReadDetail.self, from: data)
                guard detail.operation == query.operation, detail.category == category,
                      detail.item.reference == reference, detail.item.valid(in: category),
                      detail.item.projection == body["item"] else { throw DesktopError.invalid }
                self = .item(detail.item, revision: detail.revision)
            } else {
                let page = try decoder.decode(ReadPage.self, from: data)
                guard page.answers(query, in: body) else { throw DesktopError.invalid }
                self = .page(page)
            }
        case .allow(let id, _, _), .deny(let id), .stop(let id):
            guard body["kind"] == "request" else { throw DesktopError.invalid }
            let row = try decoder.decode(ReadOutcome.self, from: data).request
            guard row.request == id, row.valid else { throw DesktopError.invalid }
            self = .request(row)
        }
    }
}

struct ApplicationReadRefusal: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

private func displayable(_ text: String, _ limit: Int) -> Bool {
    !text.isEmpty && text.utf8.count <= limit && text.rangeOfCharacter(from: .controlCharacters) == nil
}

private func readable(_ value: String) -> String {
    let words = value.replacingOccurrences(of: "_", with: " ")
    return words.prefix(1).uppercased() + words.dropFirst()
}

extension NativeClient {
    func applicationReads(_ request: ApplicationReadRequest) async throws -> ApplicationReadReply {
        let envelope: J = ["incarnation": .string(identity.incarnation), "method": "POST",
                           "path": "/desktop/reads", "body": request.payload]
        let data = try JSONEncoder().encode(envelope)
        guard data.count <= 16 * 1024 else { throw DesktopError.tooLarge }
        try Task.checkCancellation()
        let response = try await exchange(data, 15)
        try Task.checkCancellation()
        guard response.count <= 256 * 1024 else { throw DesktopError.tooLarge }
        guard let frame = try? JSONDecoder().decode(J.self, from: response) else { throw DesktopError.invalid }
        guard frame["instance_key"].text == identity.instanceKey, frame["incarnation"].text == identity.incarnation
        else { throw DesktopError.changed }
        let body = frame["body"]
        if frame["status"] == 409, body["code"].present, displayable(body["error"].text, 512) {
            throw ApplicationReadRefusal(message: body["error"].text)
        }
        guard frame["status"] == 200 else { throw DesktopError.invalid }
        do { return try ApplicationReadReply(body, answering: request) } catch { throw DesktopError.invalid }
    }
}

struct ApplicationReadsButton: View {
    @ObservedObject var model: DesktopModel
    let project: J
    @State private var showing = false

    var body: some View {
        Button("Read access") { showing = true }
            .desktopAction(.secondary)
            .disabled(model.mobileClient == nil)
            .help("Review requests from tools that want to read this project")
            .sheet(isPresented: $showing) {
                ApplicationReadsPanel(model: model, project: project) { showing = false }
                    .frame(minWidth: 560, idealWidth: 640, maxWidth: 760, minHeight: 480, idealHeight: 620)
                    .desktopDialog()
            }
    }
}

struct UnresolvedReadDecisions: Equatable {
    enum Choice: String { case allow, deny, stop }

    struct Entry: Equatable, Identifiable {
        let request, code: String
        let choice: Choice
        let identity: DesktopIdentity

        var id: String { choice.rawValue + ":" + request }

        var uncertainty: String {
            switch choice {
            case .allow: return "Your choice to allow request \(code) wasn’t confirmed, so sharing may be on."
            case .deny: return "Your choice to deny request \(code) wasn’t confirmed."
            case .stop: return "Your choice to stop sharing with request \(code) wasn’t confirmed, so sharing may still be on."
            }
        }

        fileprivate func settled(by state: ReadRequestRow.State) -> Bool {
            state != .pending && (choice != .stop || state != .allowed)
        }
    }

    private(set) var entries: [Entry] = []

    mutating func record(_ request: ApplicationReadRequest, code: String, identity: DesktopIdentity) {
        let entry: Entry
        switch request {
        case .allow(let id, _, _): entry = Entry(request: id, code: code, choice: .allow, identity: identity)
        case .deny(let id): entry = Entry(request: id, code: code, choice: .deny, identity: identity)
        case .stop(let id): entry = Entry(request: id, code: code, choice: .stop, identity: identity)
        case .list, .review, .read: return
        }
        if !entries.contains(entry) { entries.append(entry) }
    }

    mutating func settle(with row: ReadRequestRow, from identity: DesktopIdentity) {
        entries.removeAll { $0.identity == identity && $0.request == row.request && $0.settled(by: row.state) }
    }

    /// Settles against the service's whole list and returns the codes of requests that have closed.
    mutating func settle(with rows: [ReadRequestRow], from identity: DesktopIdentity) -> [String] {
        for row in rows { settle(with: row, from: identity) }
        // The service lists every request until its command closes, which also ends its access.
        let listed = Set(rows.map(\.request))
        let closed = entries.filter { $0.identity == identity && !listed.contains($0.request) }
        entries.removeAll { closed.contains($0) }
        return closed.map(\.code)
    }
}

private struct ShownPage: Equatable {
    let page: ReadPage
    let query: ReadQuery
    let start: Int
    let structured: String?
}

private struct ApplicationReadsPanel: View {
    @ObservedObject var model: DesktopModel
    let project: J
    let close: () -> Void
    @Environment(\.studio) private var studio
    @Environment(\.isEnabled) private var isEnabled
    @State private var rows: [ReadRequestRow]?
    @State private var selected: ReadRequestRow?
    @State private var choice = ReadAccess()
    @State private var codesMatch = false
    @State private var reviewedName: String?
    @State private var category = ReadCategory.project
    @State private var shown: ShownPage?
    @State private var detail: ReadItem?
    @State private var searchText = ""
    @State private var notice = ""
    @State private var operation: Task<Void, Never>?
    @State private var unresolved = UnresolvedReadDecisions()
    @State private var sending: String?

    private static let detailChanges = "Access ends when a shared detail changes, such as an agent starting or stopping, a task moving to its next phase or an update to a tool decision, including its delivery. For steadier access, turn off the details and share just tasks."

    private var busy: Bool { operation.map { !$0.isCancelled } ?? false }
    // The window behind this sheet disables it when the service stops, sometimes before the client is gone.
    private var connected: Bool { isEnabled && model.mobileClient != nil }
    private var unconfirmed: [UnresolvedReadDecisions.Entry] {
        unresolved.entries.filter { !busy || $0.id != sending }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            HStack {
                Text("Read access").font(studio.title).accessibilityAddTraits(.isHeader)
                Spacer()
                if connected {
                    if busy { ProgressView().controlSize(.small).accessibilityLabel("Checking read access") }
                    Button("Refresh") { refresh() }.desktopAction(.secondary).disabled(busy)
                }
                // A disabled parent must not trap the person in this sheet. `disabled(false)` can't undo it.
                Button("Close", action: close).desktopAction(.secondary).keyboardShortcut(.cancelAction)
                    .environment(\.isEnabled, true)
            }
            Text("A command or tool on this Mac can ask to read this project. It can’t change anything. Closing this window doesn’t stop sharing.")
                .foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            unresolvedDecisions
            if connected {
                if !notice.isEmpty {
                    Text(verbatim: notice).foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
                }
                ScrollView {
                    VStack(alignment: .leading, spacing: studio.gap) {
                        if let selected {
                            TimelineView(.periodic(from: .now, by: 1)) { clock in
                                VStack(alignment: .leading, spacing: studio.gap) {
                                    if let deadline = selected.deadline, clock.date < deadline {
                                        requestDetail(selected, remaining: deadline.timeIntervalSince(clock.date))
                                    } else {
                                        Text("This request expired. Refresh to see current requests.").foregroundColor(studio.muted)
                                    }
                                }
                            }
                        } else { requestList }
                    }.padding(2).frame(maxWidth: .infinity, alignment: .leading)
                }
            } else {
                Text("Read access can’t be checked right now. When AgentPane reconnects, choose Refresh to see current requests. If this window has closed, open Read access again in Project settings.")
                    .foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
        }
        .padding(studio.inset)
        .onAppear { refresh() }
        .onDisappear { reset("") }
        .onChange(of: project["version"]) { _ in reset("The project changed. Refresh and review it again.") }
        .onChange(of: connected) { if !$0 { reset("") } }
        .task(id: selected?.deadline) { await clearAtDeadline() }
    }

    @ViewBuilder private var unresolvedDecisions: some View {
        if !unconfirmed.isEmpty {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                ForEach(unconfirmed) { entry in Text(verbatim: entry.uncertainty) }
                if let current = model.mobileClient?.identity, unconfirmed.contains(where: { $0.identity != current }) {
                    Text("The service restarted, so this window can’t confirm an earlier choice. Check current requests.")
                } else {
                    Text("Once AgentPane is connected, choose Refresh and check the request with this code. Your choice won’t be sent again.")
                }
            }.foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
        }
    }

    @ViewBuilder private var requestList: some View {
        if let rows {
            if rows.isEmpty {
                Text("No requests. Start the agentpane read command or connect a tool, then choose Refresh.")
                    .foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            }
            ForEach(rows) { row in
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    HStack {
                        requestCode(row)
                        StudioBadge(title(row.state), tone(row.state))
                        Spacer()
                        rowActions(row)
                    }
                    Text(verbatim: "Asked for: \(row.requested.summary)").font(studio.secondary).foregroundColor(studio.muted)
                    if row.state == .allowed, let share = row.shared, share.projectId != project.id {
                        Text("Shares another project. Open that project to see what is shared.")
                            .font(studio.secondary).foregroundColor(studio.muted)
                    }
                }.studioCard()
            }
        } else if !busy {
            Text("Choose Refresh to see current requests.").foregroundColor(studio.muted)
        }
    }

    @ViewBuilder private func rowActions(_ row: ReadRequestRow) -> some View {
        switch row.state {
        case .pending:
            Button("Review") { select(row) }.desktopAction(.secondary).disabled(busy)
        case .allowed:
            if row.shared?.projectId == project.id {
                Button("View") { select(row) }.desktopAction(.secondary).disabled(busy)
            }
            Button("Stop sharing") { send(.stop(request: row.request)) }.desktopAction(.destructive).disabled(busy)
        case .denied, .expired, .stopped, .changed: EmptyView()
        }
    }

    @ViewBuilder private func requestCode(_ row: ReadRequestRow) -> some View {
        Text(verbatim: row.label).font(studio.code.weight(.bold))
            .accessibilityLabel(Text(verbatim: "Request code \(row.label)"))
        Text("AgentPane command on this Mac").font(studio.secondary)
    }

    @ViewBuilder private func requestDetail(_ row: ReadRequestRow, remaining: TimeInterval) -> some View {
        let seconds = max(0, Int(remaining.rounded(.up)))
        let time = String(format: "%d:%02d", seconds / 60, seconds % 60)
        HStack {
            requestCode(row)
            StudioBadge(title(row.state), tone(row.state))
            Text(verbatim: row.state == .allowed ? "Access ends in \(time)" : "Request expires in \(time)")
                .font(studio.secondary).foregroundColor(studio.muted)
        }
        Text("AgentPane verified its own bundled command. It can’t identify which tool started that command.")
            .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
        if row.state == .allowed { sharedView(row) } else if let reviewedName { reviewView(row, name: reviewedName) } else { choices(row) }
    }

    @ViewBuilder private func choices(_ row: ReadRequestRow) -> some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Toggle("This code matches the one my command or tool shows", isOn: $codesMatch)
            Text("If you didn’t start this request or the codes differ, deny it.")
                .font(studio.secondary).foregroundColor(studio.muted)
        }.studioCard()
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Text("Choose what to share").font(.headline).accessibilityAddTraits(.isHeader)
            Text("The project name is always included.").foregroundColor(studio.muted)
            if row.requested.tasks {
                Toggle(ReadAccess.taskFields, isOn: Binding(get: { choice.tasks }, set: {
                    choice.tasks = $0
                    if !$0 { choice.details = [] }
                }))
            }
            ForEach(row.requested.orderedDetails, id: \.self) { detail in
                Toggle(detail.fields, isOn: Binding(get: { choice.details.contains(detail) }, set: {
                    if $0 { choice.details.insert(detail) } else { choice.details.remove(detail) }
                })).disabled(!choice.tasks)
            }
            if !row.requested.details.isEmpty {
                Text("Task details need tasks. Each category can have up to 256 entries. If one is over the limit, leave it out or share just tasks.")
                    .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                Text(Self.detailChanges).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if row.requested.search { Toggle("Search the shared information", isOn: $choice.search) }
            if row.requested.export { Toggle("Structured export", isOn: $choice.export) }
            Text("Project knowledge, memory, reports, messages, commands and file locations are never shared.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
        }.studioCard().disabled(busy)
        HStack {
            Button("Review information") { review(row) }.desktopAction(.primary)
                .disabled(busy || !codesMatch || project["version"].number == nil)
            Button("Back") { refresh() }.desktopAction(.secondary).disabled(busy)
            Spacer()
            Button("Deny request") { send(.deny(request: row.request)) }.desktopAction(.destructive).disabled(busy)
        }
    }

    @ViewBuilder private func reviewView(_ row: ReadRequestRow, name: String) -> some View {
        if let share = row.shared {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                Text(verbatim: "Share from \(name)").font(.headline).accessibilityAddTraits(.isHeader)
                Text(verbatim: "Includes: \(share.access.summary)")
                Text("Archived tasks and dependencies outside this list are left out. Access lasts 10 minutes and ends sooner if this information changes or the command closes. The tool can keep anything it has already read, and may send it to its AI provider.")
                    .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
                if !share.access.details.isEmpty {
                    Text(Self.detailChanges).font(studio.secondary).fixedSize(horizontal: false, vertical: true)
                }
            }.studioCard()
            categoryPicker(row, share)
            pageView(row)
            Text(verbatim: "Allow this command to read: \(share.access.summary)").fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Allow reading") {
                    send(.allow(request: row.request, review: share.review, revision: share.revision))
                }.desktopAction(.primary).disabled(busy || !codesMatch || shown == nil)
                Button("Cancel") { refresh() }.desktopAction(.secondary).disabled(busy)
                Spacer()
                Button("Deny request") { send(.deny(request: row.request)) }.desktopAction(.destructive).disabled(busy)
            }
        }
    }

    @ViewBuilder private func sharedView(_ row: ReadRequestRow) -> some View {
        if let share = row.shared {
            Text(verbatim: "Includes: \(share.access.summary)")
            categoryPicker(row, share)
            HStack {
                Button("Show all") { read(row, .list(category)) }.desktopAction(.secondary)
                if share.access.export {
                    Button("Show export") { read(row, .export(category)) }.desktopAction(.secondary)
                }
                Spacer()
                Button("Back") { refresh() }.desktopAction(.secondary)
                Button("Stop sharing") { send(.stop(request: row.request)) }.desktopAction(.destructive)
            }.disabled(busy)
            if share.access.search {
                HStack {
                    TextField(searchPrompt, text: $searchText)
                        .onSubmit { search(row) }
                    Button("Search") { search(row) }.desktopAction(.secondary)
                        .disabled(busy || !validSearch)
                }
            }
            Text("Stopping prevents new reads. It can’t take back anything the tool has already read.")
                .font(studio.secondary).foregroundColor(studio.muted).fixedSize(horizontal: false, vertical: true)
            pageView(row)
        }
    }

    @ViewBuilder private func categoryPicker(_ row: ReadRequestRow, _ share: ReadShare) -> some View {
        if share.access.tasks {
            Picker("Shared information", selection: Binding(get: { category }, set: { show($0, of: row) })) {
                ForEach(share.access.categories, id: \.self) { Text(verbatim: $0.title).tag($0) }
            }.pickerStyle(.menu).fixedSize().disabled(busy)
        }
    }

    private var searchPrompt: String {
        switch category {
        case .project: return "Search the shared project name"
        case .tasks: return "Search shared task titles"
        case .attempts, .decisions, .activity, .workspaces, .checks: return "Search by type, status or task reference"
        }
    }

    @ViewBuilder private func pageView(_ row: ReadRequestRow) -> some View {
        if let shown {
            VStack(alignment: .leading, spacing: studio.rowGap) {
                if let structured = shown.structured {
                    Text("Select the text below to copy this page.").font(studio.secondary).foregroundColor(studio.muted)
                    Text(verbatim: structured).font(studio.code).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityLabel("Structured export").accessibilityValue(Text(verbatim: structured))
                } else if shown.page.rows.isEmpty {
                    Text(verbatim: shown.query.operation == "search" ? "No matches." :
                        "Nothing to share in \(shown.page.category.title).").foregroundColor(studio.muted)
                } else {
                    ForEach(shown.page.rows) { item in itemView(row, item, category: shown.page.category) }
                }
                HStack {
                    if !shown.page.rows.isEmpty {
                        Text(verbatim: "\(shown.start + 1)–\(shown.start + shown.page.rows.count) of \(shown.page.total)")
                            .font(studio.secondary).foregroundColor(studio.muted)
                    }
                    Spacer()
                    if shown.start > 0 {
                        Button("First page") { read(row, shown.query) }.desktopAction(.secondary)
                    }
                    if let next = shown.page.nextCursor {
                        Button("Next page") {
                            read(row, shown.query, cursor: next, start: shown.start + shown.page.rows.count)
                        }.desktopAction(.secondary)
                    }
                }.disabled(busy)
            }.studioCard()
        }
    }

    @ViewBuilder private func itemView(_ row: ReadRequestRow, _ item: ReadItem, category: ReadCategory) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                Text(verbatim: item.label).fixedSize(horizontal: false, vertical: true)
                Spacer()
                if detail?.reference != item.reference {
                    Button("Details") { read(row, .detail(category, item.reference)) }.desktopAction(.navigation).disabled(busy)
                        .accessibilityLabel(Text(verbatim: "Details for \(item.label)"))
                }
            }
            if let lifecycle = item.lifecycle, let priority = item.priority {
                let count = item.dependsOn?.count ?? 0
                Text(verbatim: "\(readable(lifecycle)) · Priority \(priority) · " +
                    (count == 0 ? "No shared dependencies" : count == 1 ? "1 shared dependency" : "\(count) shared dependencies"))
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            if let fact = item.fact, let task = item.task {
                Text(verbatim: fact.note).font(studio.secondary).foregroundColor(studio.muted)
                Text(verbatim: "For \(task)").font(studio.secondary).foregroundColor(studio.muted).textSelection(.enabled)
            }
            if let detail, detail.reference == item.reference {
                Text(verbatim: "Shared as \(detail.reference)").font(studio.secondary).textSelection(.enabled)
                ForEach(detail.dependsOn ?? [], id: \.self) { dependency in
                    Text(verbatim: "Depends on \(dependency)").font(studio.secondary).textSelection(.enabled)
                }
            }
        }
    }

    private var validSearch: Bool {
        let text = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        return displayable(text, 128)
    }

    private func title(_ state: ReadRequestRow.State) -> String {
        switch state {
        case .pending: return "Waiting for you"
        case .allowed: return "Sharing"
        case .denied: return "Denied"
        case .expired: return "Expired"
        case .stopped: return "Stopped"
        case .changed: return "Ended by a change"
        }
    }

    private func tone(_ state: ReadRequestRow.State) -> StudioBadge.Tone {
        state == .allowed ? .success : state == .pending ? .pending : .neutral
    }

    private func clearSelection() {
        shown = nil
        detail = nil
        reviewedName = nil
        category = .project
        searchText = ""
        selected = nil
        choice = ReadAccess()
        codesMatch = false
    }

    private func reset(_ message: String) {
        operation?.cancel()
        clearSelection()
        rows = nil
        notice = message
    }

    private func clearAtDeadline() async {
        guard let deadline = selected?.deadline else { return }
        try? await Task.sleep(nanoseconds: UInt64(max(0, deadline.timeIntervalSinceNow) * 1_000_000_000))
        guard !Task.isCancelled else { return }
        reset("The request or its access expired. Refresh to see current requests.")
    }

    private func refresh() {
        guard connected, !busy else { return }
        reset("")
        send(.list)
    }

    private func select(_ row: ReadRequestRow) {
        guard !busy else { return }
        clearSelection()
        notice = ""
        selected = row
        if row.state == .allowed, let share = row.shared { show(share.access.tasks ? .tasks : .project, of: row) }
    }

    private func show(_ next: ReadCategory, of row: ReadRequestRow) {
        guard !busy else { return }
        category = next
        searchText = ""
        read(row, .list(next))
    }

    private func review(_ row: ReadRequestRow) {
        guard codesMatch, let version = project["version"].number else { return }
        send(.review(request: row.request, project: project.id, version: version, access: choice))
    }

    private func search(_ row: ReadRequestRow) {
        guard validSearch else { return }
        read(row, .search(category, searchText.trimmingCharacters(in: .whitespacesAndNewlines)))
    }

    private func read(_ row: ReadRequestRow, _ query: ReadQuery, cursor: String? = nil, start: Int = 0) {
        guard !busy, let share = row.shared else { return }
        detail = nil
        if query.operation != "detail" { shown = nil }
        send(.read(request: row.request, review: share.review, query: query, cursor: cursor), start: start)
    }

    private func send(_ request: ApplicationReadRequest, start: Int = 0) {
        guard connected, !busy else { return }
        // A cancelled request still occupies its slot until it finishes.
        let previous = operation
        let code = rows?.first { $0.request == request.target }?.label ?? ""
        operation = Task { @MainActor in
            await previous?.value
            guard !Task.isCancelled else { return }
            let earlier = unresolved
            if let identity = model.mobileClient?.identity { unresolved.record(request, code: code, identity: identity) }
            sending = unresolved == earlier ? nil : unresolved.entries.last?.id
            do {
                let reply = try await model.applicationReads(request, project: project)
                guard !Task.isCancelled else { return }
                try accept(reply, to: request, start: start)
            } catch {
                guard !Task.isCancelled else { return }
                // A refusal answers this choice. Earlier unconfirmed choices stay open.
                if error is ApplicationReadRefusal { unresolved = earlier }
                sending = nil
                await recover(from: error, after: request)
                guard !Task.isCancelled else { return }
            }
            operation = nil
        }
    }

    private func accept(_ reply: ApplicationReadReply, to request: ApplicationReadRequest, start: Int) throws {
        switch reply {
        case .requests(let current):
            clearSelection()
            rows = current
            settle(with: current)
        case .review(let row, let name, let page):
            guard let selected, row.matches(selected), selected.state == .pending, codesMatch, page.fits(at: 0)
            else { throw DesktopError.invalid }
            self.selected = row
            reviewedName = name
            category = page.category
            detail = nil
            shown = ShownPage(page: page, query: .list(page.category), start: 0, structured: nil)
        case .page(let page):
            guard case .read(let id, let review, let query, _) = request, page.fits(at: start),
                  holds(id, review, page.revision, page.category) else { throw DesktopError.invalid }
            let structured = try query.operation == "export" ? page.structuredText() : nil
            detail = nil
            shown = ShownPage(page: page, query: query, start: start, structured: structured)
        case .item(let item, let revision):
            guard case .read(let id, let review, let query, _) = request, holds(id, review, revision, query.category),
                  shown?.page.rows.contains(where: { $0.reference == item.reference }) == true
            else { throw DesktopError.invalid }
            detail = item
        case .request(let row):
            guard let known = rows?.first(where: { $0.request == row.request }), row.matches(known)
            else { throw DesktopError.invalid }
            if case .allow = request {
                guard let selected, row.matches(selected), row.state == .allowed, row.shared == selected.shared
                else { throw DesktopError.invalid }
                self.selected = row
                detail = nil
            } else {
                guard row.state != .allowed, row.state != .pending else { throw DesktopError.invalid }
                clearSelection()
            }
            rows = rows?.map { $0.request == row.request ? row : $0 }
            if let identity = model.mobileClient?.identity { unresolved.settle(with: row, from: identity) }
        }
    }

    private func settle(with current: [ReadRequestRow]) {
        guard let identity = model.mobileClient?.identity else { return }
        let closed = unresolved.settle(with: current, from: identity)
        if !closed.isEmpty {
            notice = "Your choice couldn’t be confirmed, but request \(closed.joined(separator: ", ")) has closed and is no longer sharing."
        }
    }

    private func holds(_ id: String, _ review: String, _ revision: String, _ category: ReadCategory) -> Bool {
        guard let selected, let share = selected.shared, let deadline = selected.deadline else { return false }
        return selected.request == id && share.projectId == project.id && share.review == review
            && share.revision == revision && self.category == category && Date() < deadline
    }

    // A lost reply never repeats a decision. Only the original request's status is read again.
    private func recover(from error: Error, after request: ApplicationReadRequest) async {
        clearSelection()
        rows = nil
        if error is CancellationError, !request.decides {
            notice = "The selected workspace changed. Refresh to see current requests."
            return
        }
        let unsupported: Bool
        if case DesktopError.unsupported = error { unsupported = true } else { unsupported = false }
        if unsupported {
            notice = "Read access needs a newer background service. Update the service when work is idle."
            return
        }
        guard request.decides, !(error is ApplicationReadRefusal), let target = request.target else {
            if case DesktopError.uncertain = error {
                notice = "This information couldn’t be shown. Refresh and review it again."
            } else {
                notice = (error as? LocalizedError)?.errorDescription ?? "The request did not finish. Refresh and try again."
            }
            return
        }
        notice = "The reply couldn’t be confirmed. Check the request’s status here. If it’s sharing and you don’t want that, choose Stop sharing."
        let status = try? await model.applicationReads(.list, project: project)
        guard !Task.isCancelled else { return }
        guard case .requests(let current)? = status else {
            notice = "The request’s status couldn’t be read. Refresh to check it."
            return
        }
        let original = current.filter { $0.request == target }
        if !original.isEmpty { rows = original }
        settle(with: current)
    }
}
