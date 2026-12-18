import Foundation
import SwiftUI

enum LoginOperation: String, Decodable { case enable, disable }

struct ServiceStatus: Decodable, Equatable {
    enum Observation: String, Decodable {
        case running, draining, offline = "offline_or_unavailable"
    }
    enum StartupState: String, Decodable {
        case starting, exited, notLoaded = "not_loaded", unavailable
    }

    let instance_key: String
    let data_dir: String
    let incarnation: String?
    let generation: String?
    let installed: Bool
    let login_enabled: Bool
    let login_pending: LoginOperation?
    let desired_running: Bool
    let pending_installation: Bool
    let observed: Observation
    let startup_state: StartupState?
    let installed_executable_sha256: String?
    var bundledSHA256: String?

    var online: Bool { observed != .offline }
    var needsUpdate: Bool {
        guard installed, let bundledSHA256, let installed_executable_sha256 else { return false }
        return bundledSHA256 != installed_executable_sha256
    }
    var installTitle: String {
        guard installed && !pending_installation else { return "Install service" }
        return needsUpdate ? "Update service" : "Reinstall service"
    }
    var canInstall: Bool { !online && !desired_running && (pending_installation || login_pending == nil) }
    var canStart: Bool {
        !online && installed && !desired_running && login_pending == nil && !pending_installation && !needsUpdate && startup_state != .starting
    }
    var canStop: Bool { observed == .running || (observed == .offline && desired_running) }
    var canStartFresh: Bool { canInstall && !pending_installation && !login_enabled }
    var canSetUpAndStart: Bool {
        canInstall && !installed && !pending_installation && !login_enabled && login_pending == nil
    }
    var nextLoginOperation: LoginOperation { login_pending ?? (login_enabled ? .disable : .enable) }
    var loginActionTitle: String {
        if let pending = login_pending { return "Finish \(pending.rawValue) start at login" }
        return login_enabled ? "Disable start at login" : "Enable start at login"
    }
    var label: String {
        switch observed {
        case .running: return "Service running"
        case .draining: return "Stopping service…"
        case .offline:
            if pending_installation { return "Installation interrupted" }
            if !installed { return "Set up LLMRelay" }
            if needsUpdate { return "Service update needed" }
            if !desired_running { return "Service offline" }
            switch startup_state {
            case .starting: return "Service not ready"
            case .exited: return "Service exited"
            case .notLoaded: return "Service did not launch"
            case .unavailable, nil: return "Service unavailable"
            }
        }
    }

    var recovery: String {
        if pending_installation { return "Choose Install service to finish the interrupted installation." }
        if login_pending != nil { return "Use the LLMRelay menu bar to finish the interrupted login change." }
        if needsUpdate {
            if desired_running {
                return "This service needs an update. Choose Stop service to clear the start request. Then choose Update service."
            }
            return "Choose Update service to install the copy bundled with this app. Your data stays in this folder. Then choose Start service."
        }
        if desired_running {
            switch startup_state {
            case .starting:
                return "The service process is running but hasn’t responded yet. Refresh status. If this continues, check service-error.log in the diagnostics folder."
            case .exited, .notLoaded:
                return "The last start request is still open. Check the diagnostics folder, then choose Stop service to clear it before starting again."
            case .unavailable, nil:
                return "LLMRelay couldn’t confirm whether the service started. Check the connection before stopping it. Stopping may interrupt work."
            }
        }
        if startup_state == .starting { return "The service is starting. Check the connection again in a moment." }
        if installed { return "Choose Start service to open your workspace. Closing the window leaves the service running. Quitting LLMRelay stops it." }
        return "LLMRelay will install and start a local service on this Mac to manage tickets and agents. Starting at login is optional."
    }
}

struct InstallationFailure: LocalizedError {
    let title: String
    let detail: String
    let recoveryDiagnostic: String?
    let incompatibleVersion: Int?
    var errorDescription: String? { "\(title). \(detail)" }

    init(_ diagnostic: String) {
        let message = diagnostic.trimmingCharacters(in: .whitespacesAndNewlines)
        // Only expose the recognized service refusal, never surrounding stderr.
        let hold = "Unresolved instance recovery has no exact process owner; resolve it before removing the installation"
        recoveryDiagnostic = message.contains(hold) ? hold : nil
        let prefix = "llmrelay: unsupported database schema version "
        let parts = message.dropFirst(prefix.count).components(separatedBy: "; maintenance supports only schemas ")
        incompatibleVersion = message.hasPrefix(prefix) && parts.count == 2 ? Int(parts[0]) : nil
        if recoveryDiagnostic != nil {
            title = "Recovery is blocking installation"
            detail = "An unfinished recovery record has no confirmed owner. Open Recovery steps to check this folder offline or start fresh in another folder."
        } else if let version = incompatibleVersion {
            title = "This database needs a different version of LLMRelay"
            detail = "This folder uses database version \(version). Open it with a version of LLMRelay that supports it. Recovery steps explains when you can start fresh in a separate folder."
        } else {
            title = "Couldn’t install the service"
            detail = "Check the diagnostics folder, refresh status and try again. Your project folders stay in place."
        }
    }
}

enum WorkspaceProblem: LocalizedError {
    case configuration(String), incompatible, protocolRefused, tooLarge, invalid, changed, failed

    var invalidatesStatus: Bool {
        switch self {
        case .incompatible, .tooLarge: return false
        default: return true
        }
    }

    var title: String {
        switch self {
        case .configuration: return "Couldn’t open this instance"
        case .incompatible: return "Service update needed"
        case .protocolRefused: return "Incompatible service"
        case .tooLarge: return "Workspace exceeds 8 MiB"
        case .invalid: return "Invalid workspace response"
        case .changed: return "The service changed"
        case .failed: return "Couldn’t refresh the workspace"
        }
    }

    var errorDescription: String? {
        switch self {
        case .configuration(let message): return message
        case .incompatible: return "This service does not support the native workspace. Use Open dashboard until you can safely update the service."
        case .protocolRefused: return "The service and this app use incompatible protocols. Use an app built for this service version."
        case .tooLarge: return "Open the dashboard to browse the full workspace for this instance."
        case .invalid: return "LLMRelay couldn’t verify the data for this instance. Refresh or check the service in the menu bar."
        case .changed: return "Check the selected path and refresh. Quit and relaunch the app to select a different instance."
        case .failed: return "Check the service status and refresh. LLMRelay will also try again automatically."
        }
    }
}

struct WorkspaceSnapshot: Decodable {
    static let maxBytes = 8 * 1024 * 1024

    struct Project: Decodable, Identifiable {
        let id, name, path: String
        let paused: Bool
    }

    struct Task: Decodable, Identifiable {
        let id, project_id, title, description, lifecycle: String
        let truncated: Bool
        let phase, waiting, next: String?
    }

    struct Attention: Decodable, Identifiable, Equatable {
        let id, title, reason, action: String
        let task_id: String?
    }

    struct Session: Decodable, Identifiable {
        let id, provider, readiness: String
        let task_id, role: String?
        var name: String { role.map(displayWords) ?? "Agent session" }
        var metadata: String { "\(displayWords(provider)) · \(displayWords(readiness))" }
    }

    let instance_key, incarnation, revision: String
    let projects: [Project]
    let tasks: [Task]
    let attention: [Attention]
    let sessions: [Session]
    let stop_task_ids: [String?]?
    private(set) var projectByID: [String: Project] = [:]
    private(set) var taskByID: [String: Task] = [:]
    private(set) var projectCounts: [String: Int] = [:]
    private(set) var attentionTasks: Set<String> = []
    var isEmpty: Bool { projects.isEmpty && tasks.isEmpty && attention.isEmpty && sessions.isEmpty }

    private enum CodingKeys: String, CodingKey {
        case instance_key, incarnation, revision, projects, tasks, attention, sessions, stop_task_ids
    }

    static func decode(_ data: Data, instanceKey: String, incarnation: String) throws -> Self {
        guard data.count <= maxBytes + (data.last == 10 ? 1 : 0) else { throw WorkspaceProblem.tooLarge }
        var value: Self
        do { value = try JSONDecoder().decode(Self.self, from: data) }
        catch { throw WorkspaceProblem.invalid }
        guard !instanceKey.isEmpty, value.instance_key == instanceKey,
              !incarnation.isEmpty, value.incarnation == incarnation else { throw WorkspaceProblem.changed }

        func validIDs<Item: Identifiable>(_ items: [Item]) -> Bool where Item.ID == String {
            var ids = Set<String>()
            return items.allSatisfy { !$0.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && ids.insert($0.id).inserted }
        }
        guard !value.revision.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              validIDs(value.projects), validIDs(value.tasks), validIDs(value.attention), validIDs(value.sessions),
              value.projects.allSatisfy({ !$0.name.isEmpty && !$0.path.isEmpty }) else { throw WorkspaceProblem.invalid }
        value.projectByID = Dictionary(uniqueKeysWithValues: value.projects.map { ($0.id, $0) })
        for task in value.tasks {
            let length = task.description.unicodeScalars.count
            guard value.projectByID[task.project_id] != nil, !task.title.isEmpty, !task.lifecycle.isEmpty,
                  length <= 8192, !task.truncated || length == 8192 else { throw WorkspaceProblem.invalid }
            value.taskByID[task.id] = task
            value.projectCounts[task.project_id, default: 0] += 1
        }
        func linked(_ id: String?) -> Bool { id.map { value.taskByID[$0] != nil } ?? true }
        guard value.attention.allSatisfy({ linked($0.task_id) && !$0.title.isEmpty && !$0.action.isEmpty }),
              value.sessions.allSatisfy({ linked($0.task_id) && !$0.provider.isEmpty && !$0.readiness.isEmpty }),
              value.stop_task_ids?.allSatisfy(linked) != false
        else { throw WorkspaceProblem.invalid }
        value.attentionTasks = Set(value.attention.compactMap(\.task_id))
        return value
    }

    var stopImpact: StopImpact {
        guard let ids = stop_task_ids else { return .unknown }
        let tasks = Set(ids.compactMap { $0 } + sessions.compactMap(\.task_id))
        let otherWork = ids.contains(nil) || sessions.contains { $0.task_id == nil }
        guard !tasks.isEmpty || otherWork else { return .idle }
        var lines = tasks.sorted().compactMap { id -> String? in
            guard let task = taskByID[id] else { return nil }
            let title = task.title.split(whereSeparator: \.isWhitespace).joined(separator: " ")
            let project = projectByID[task.project_id]?.name ?? task.project_id
            return "• \(project) · \(title) (\(id))"
        }
        if otherWork { lines.append("• Other background work") }
        return .active(lines.joined(separator: "\n"))
    }
}

enum StopImpact: Equatable { case idle, active(String), unknown }
enum ShutdownStep { case checking, stopping }

enum WorkspaceScope: Hashable {
    case all, attention, running, project(String)
}

enum WorkspaceRow: Identifiable {
    case task(WorkspaceSnapshot.Task), attention(WorkspaceSnapshot.Attention), session(WorkspaceSnapshot.Session)
    enum ID: Hashable { case task(String), attention(String), session(String) }
    var id: ID {
        switch self {
        case .task(let task): return .task(task.id)
        case .attention(let item): return .attention(item.id)
        case .session(let session): return .session(session.id)
        }
    }
    var taskID: String? {
        switch self {
        case .task(let task): return task.id
        case .attention(let item): return item.task_id
        case .session(let session): return session.task_id
        }
    }
}

/// Limit support details to service facts and opaque identifiers. A request can
/// contain private ticket text, project paths and the user's original inputs.
@MainActor
struct CopyRecoveryDetails: View {
    @ObservedObject var model: WorkspaceModel
    let pending: SavedMutation

    var body: some View {
        let version = model.installFailure?.incompatibleVersion.map(String.init) ?? "unknown"
        let summary = [
            "LLMRelay · Unconfirmed request",
            "Workspace " + String(pending.identity.instanceKey.prefix(12)),
            "Local reference " + pending.id.uuidString,
            "Service " + model.serviceLabel,
            "Database version " + version
        ].joined(separator: "\n")
        CopyReviewText(title: "Copy recovery details", text: summary)
            .help("Copies the connection status and reference numbers. No request contents, file paths or logs.")
    }
}

@MainActor
final class WorkspaceModel: ObservableObject {
    @Published var path = ""
    @Published var status: ServiceStatus?
    @Published var busy = false
    @Published var notice = ""
    @Published var notificationsDenied = false
    @Published var settingUp = false
    @Published var installFailure: InstallationFailure?
    @Published var starting = false
    @Published var installing = false
    @Published var justInstalled = false
    @Published var shutdown: ShutdownStep?
    @Published var stopUnconfirmed = false
    @Published var startFailure: (generation: String?, message: String)?
    var needsStopVerification: Bool {
        stopUnconfirmed && status?.observed == .offline && status?.desired_running == false
    }
    var stopTitle: String { needsStopVerification ? "Verify stop…" : "Stop service…" }
    var canStop: Bool { needsStopVerification || status?.canStop == true }
    var incompatibleDatabase: Bool { installFailure?.incompatibleVersion != nil }
    var installationHeld: Bool { incompatibleDatabase || installFailure?.recoveryDiagnostic != nil }
    var canSetUpAndStart: Bool { !stopUnconfirmed && !installationHeld && status?.canSetUpAndStart == true }
    var canInstall: Bool { !stopUnconfirmed && !incompatibleDatabase && status?.canInstall == true }
    var canStart: Bool { !stopUnconfirmed && !installationHeld && status?.canStart == true }
    var serviceLabel: String {
        if shutdown == .checking { return "Checking active work…" }
        if shutdown == .stopping { return "Stopping service…" }
        if settingUp { return "Setting up and starting…" }
        if stopUnconfirmed && status?.online != true { return "Stop unconfirmed" }
        if installing { return "Installing service…" }
        if starting { return "Starting service…" }
        if incompatibleDatabase { return "Different app version required" }
        if justInstalled && status?.canStart == true && status?.desired_running == false { return "Installed · Ready to start" }
        return status?.label ?? (problem == nil ? "Connecting" : "Unavailable")
    }
    @Published var searchRequested = false
    @Published private(set) var snapshot: WorkspaceSnapshot?
    @Published private(set) var problem: WorkspaceProblem?
    @Published private(set) var rows: [WorkspaceRow] = []
    @Published var selection: WorkspaceRow.ID?
    @Published var query = "" { didSet { if query != oldValue { filterRows() } } }
    @Published var scope: WorkspaceScope? = .all {
        didSet {
            guard scope != oldValue else { return }
            selection = nil
            filterRows()
        }
    }
    var selected: WorkspaceRow? {
        guard let selection else { return nil }
        return rows.first { $0.id == selection }
    }
    var searching: Bool { !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    var project: WorkspaceSnapshot.Project? {
        guard case .project(let id) = scope else { return nil }
        return snapshot?.projectByID[id]
    }
    var heading: String {
        switch scope ?? .all {
        case .all: return "All tickets"
        case .attention: return "Needs attention"
        case .running: return "Running"
        case .project: return project?.name ?? "Project"
        }
    }

    func apply(_ value: WorkspaceSnapshot) {
        if let snapshot, snapshot.instance_key != value.instance_key || snapshot.incarnation != value.incarnation {
            clear()
        }
        if case .project(let id) = scope, value.projectByID[id] == nil { scope = .all }
        if case .attention(let item) = selected, !value.attention.contains(item) { selection = nil }
        let previousTask = selected?.taskID
        problem = nil
        snapshot = value
        filterRows()
        if selected?.taskID != previousTask { selection = nil }
    }

    func clear(_ problem: WorkspaceProblem? = nil) {
        if problem?.invalidatesStatus == true { status = nil }
        snapshot = nil
        rows = []
        selection = nil
        scope = .all
        query = ""
        self.problem = problem
    }

    private func filterRows() {
        guard let snapshot else { return }
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        func matches(_ strings: String?...) -> Bool {
            term.isEmpty || strings.contains { $0?.localizedCaseInsensitiveContains(term) == true }
        }
        func taskMatches(_ task: WorkspaceSnapshot.Task) -> Bool {
            matches(task.title, task.id, snapshot.projectByID[task.project_id]?.name,
                    task.lifecycle, task.phase, task.waiting, task.next, task.description)
        }
        func linkedTaskMatches(_ id: String?) -> Bool {
            id.flatMap { snapshot.taskByID[$0] }.map(taskMatches) ?? false
        }
        switch scope ?? .all {
        case .attention:
            rows = snapshot.attention.compactMap {
                matches($0.title, $0.reason, $0.action) || linkedTaskMatches($0.task_id) ? .attention($0) : nil
            }
        case .running:
            rows = snapshot.sessions.compactMap {
                matches($0.name, $0.provider, $0.readiness, $0.id) || linkedTaskMatches($0.task_id) ? .session($0) : nil
            }
        case .all, .project:
            let projectID = project?.id
            rows = snapshot.tasks.compactMap {
                (projectID == nil || $0.project_id == projectID) && taskMatches($0) ? .task($0) : nil
            }
        }
        if selection != nil && selected == nil { selection = nil }
    }
}

private func displayWords(_ code: String) -> String {
    let words = desktopWords(code)
    return words.prefix(1).uppercased() + String(words.dropFirst())
}

enum WorkspaceAction {
    case refresh, dashboard, install, start, stop, diagnostics, startFresh, setupAndStart, login, notificationSettings
}

@MainActor
struct WorkspaceHeader: View {
    @ObservedObject var model: WorkspaceModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        HStack(spacing: 14) {
            HStack(spacing: 6) {
                Circle().fill(serviceColor).frame(width: 8, height: 8).accessibilityHidden(true)
                Text(verbatim: model.serviceLabel)
                    .font(.headline)
            }
            Divider().frame(height: 18)
            Text(verbatim: model.path)
                .font(.callout).foregroundColor(.secondary).textSelection(.enabled)
                .lineLimit(1).truncationMode(.middle).help(model.path)
                .frame(maxWidth: .infinity, alignment: .leading)
            if model.snapshot != nil && model.busy { ProgressView().controlSize(.small).accessibilityLabel("Refreshing") }
            Button("Open dashboard") { send(.dashboard) }
                .disabled(model.status?.online != true || model.busy)
                .help("Open the dashboard in your browser for compatibility with older services.")
        }
        .padding(.horizontal, 16).padding(.vertical, 12)
    }

    private var serviceColor: Color {
        switch model.status?.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }
}

@MainActor
struct WorkspaceRecovery: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var desktop: DesktopModel
    let send: (WorkspaceAction) -> Void

    private var freshBlock: String? {
        guard let status = model.status, status.data_dir == model.path else { return "Refresh to verify this workspace." }
        if model.stopUnconfirmed { return "Confirm the stop above before switching workspaces." }
        if status.online || status.desired_running { return "Stop the service first. Review active tickets before you stop it." }
        if status.pending_installation {
            return model.incompatibleDatabase ? "Open this workspace in a compatible version to finish installation first."
                : "Finish installing the service first."
        }
        if status.login_pending != nil || status.login_enabled { return "Finish any login change and disable start at login first." }
        if desktop.hasDraft { return "Save or discard open edits first." }
        if desktop.hasComments { return "Finish your unsent comments first." }
        if desktop.pending != nil { return "Switching is locked until the saved request is resolved in this workspace." }
        if !desktop.storageAvailable { return "Refresh to check saved requests first." }
        return status.canStartFresh ? nil : "Refresh to check the service status."
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Recovery steps").font(.title.bold()).accessibilityAddTraits(.isHeader)
                Text(verbatim: model.serviceLabel).font(.headline)
                Text(verbatim: model.path).textSelection(.enabled)
                if desktop.pending != nil {
                    Text("One action is still unconfirmed in this workspace. Keep this folder and its saved request. Nothing is sent again when you check the connection.")
                    Text("Reconnect to this workspace and choose Check request status. If it stays offline, copy the recovery details for support. Don’t repeat the action.")
                }
                if desktop.hasComments { UnsentReviewDrafts(model: desktop) }
                if let diagnostic = model.installFailure?.recoveryDiagnostic {
                    recoveryHold(diagnostic)
                } else if desktop.workspaceIndex.restoreHeld {
                    Text("Work is on hold after a restore. Resolve each affected record in Diagnostics. Only the offline database tools can release the hold. Paused tickets stay paused.")
                } else if model.status?.online != true {
                    DisclosureGroup("If work is on hold") {
                        Text("Restarting does not clear a hold. Check the logs while offline. When connected, open Diagnostics to review affected tickets, checks and recovery steps. A database restore hold also needs the offline database tools.")
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let problem = model.problem { Text(verbatim: problem.localizedDescription) }
                if let failure = model.installFailure, failure.recoveryDiagnostic == nil { Text(verbatim: failure.detail) }
                if let status = model.status {
                    if status.online {
                        Text("Review active tickets and saved requests before stopping. Restarting can resume eligible work and use provider quota. Check the restart choices in Diagnostics.")
                    } else if !model.stopUnconfirmed && model.installFailure == nil {
                        Text(verbatim: status.recovery)
                    }
                    if model.stopUnconfirmed {
                        Text("The last stop is unconfirmed. Checking status alone can’t confirm a stop. Stopping again may interrupt work.")
                    }
                    serviceActions(status)
                }
                HStack {
                    if desktop.pending == nil { Button("Check connection") { send(.refresh) } }
                    Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.path.isEmpty)
                }
                Text("Check service-error.log for the cause. Remove secrets before sharing logs.")
                    .font(.callout).foregroundColor(.secondary)
                Group {
                    Divider()
                    Text("Start fresh").font(.headline).accessibilityAddTraits(.isHeader)
                    Text("Create a separate empty workspace. The app and command line will use the new folder by default. The original data, projects and local drafts stay in their current folders. Review both paths before switching.")
                    if let reason = freshBlock { Text(verbatim: reason).foregroundColor(.secondary) }
                    Button("Start fresh…") { send(.startFresh) }.disabled(freshBlock != nil)
                }
            }
            .disabled(model.busy || model.settingUp || desktop.busy)
            .frame(maxWidth: 620, alignment: .leading).padding(24)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private func recoveryHold(_ diagnostic: String) -> some View {
        Text("Recovery is blocking installation").font(.headline).accessibilityAddTraits(.isHeader)
        Text("An unfinished recovery record has no confirmed owner. Keep the original folder and its locks intact. Restarting won’t clear this record.")
        Text("Check service-error.log and run these read-only checks in Terminal with a compatible copy of LLMRelay. They don’t release a hold.")
        if model.path.hasPrefix("/") {
            let folder = "'" + model.path.replacingOccurrences(of: "'", with: "'\\''") + "'"
            Text(verbatim: "llmrelay database --data-dir \(folder) inspect\nllmrelay database --data-dir \(folder) check")
                .font(.callout.monospaced()).textSelection(.enabled)
        }
        Text("Resolve reported sessions, checks, claims and external references before installing again. If the owner is still unknown, get help with the recovery record or use Start fresh below.")
        Text("Use database release-hold only for a restore hold, after confirming the service stopped and resolving all reported issues. Paused work stays paused.")
        DisclosureGroup("Installation details") {
            Text(verbatim: diagnostic).font(.callout).textSelection(.enabled)
        }
    }

    @ViewBuilder private func serviceActions(_ status: ServiceStatus) -> some View {
        HStack {
            if model.installationHeld && model.canInstall {
                Button("Retry installation after recovery") { send(.install) }
            } else if model.canSetUpAndStart {
                Button("Set up and start") { send(.setupAndStart) }.desktopAction(.primary)
            } else if model.canInstall && (status.pending_installation || status.needsUpdate || model.installFailure != nil) {
                Button(status.installTitle) { send(.install) }
            } else if model.canStart {
                Button("Start service") { send(.start) }.desktopAction(.primary)
            }
            if model.canStop { Button(model.stopTitle) { send(.stop) } }
            if status.installed && !status.pending_installation && (status.login_enabled || status.login_pending != nil) {
                Button(status.loginActionTitle) { send(.login) }
            }
        }
    }
}

@MainActor
struct WorkspaceView: View {
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var desktop: DesktopModel
    let send: (WorkspaceAction) -> Void
    var showRecovery: (() -> Void)? = nil
    @FocusState private var searchFocused: Bool

    var body: some View {
        Group {
            if let snapshot = model.snapshot, snapshot.isEmpty {
                VStack(spacing: 16) {
                    Image(systemName: "folder.badge.plus")
                        .font(.system(size: 42)).foregroundColor(.accentColor)
                    Text("Add your first project").font(.title.bold())
                    Text("Choose a project folder. You can set up a writer and draft a ticket while Automatic start is off.")
                        .multilineTextAlignment(.center).foregroundColor(.secondary)
                        .frame(maxWidth: 380)
                    Button("Add project…") {
                        guard snapshot.revision == desktop.state["revision"].text else {
                            desktop.showError(DesktopError.stale.localizedDescription)
                            return
                        }
                        desktop.addProject()
                    }
                    .buttonStyle(.borderedProminent).controlSize(.large)
                    .disabled(desktop.state.isNull)
                    Button("Inspect installed providers") {
                        desktop.openOverview(.providers, revision: snapshot.revision, project: "")
                    }
                    .buttonStyle(.link).disabled(desktop.state.isNull)
                }.padding(24)
            } else if let snapshot = model.snapshot {
                HSplitView {
                    sidebar(snapshot).frame(minWidth: 176, idealWidth: 208, maxWidth: 300)
                    browser(snapshot).frame(minWidth: 246, idealWidth: 316, maxWidth: 460)
                    if let row = model.selected {
                        WorkspaceDetail(snapshot: snapshot, row: row, desktop: desktop)
                            .id(row.id)
                            .frame(minWidth: 320, maxWidth: .infinity)
                    } else {
                        placeholder("rectangle.split.3x1", "Select an item", "Choose a row to see its details.")
                            .frame(minWidth: 320)
                    }
                }
            } else {
                connection
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private var connection: some View {
        if model.shutdown != nil || model.settingUp || model.installing || model.starting || model.status?.observed == .draining {
            ProgressView(model.serviceLabel)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if let problem = model.problem {
            VStack(spacing: 16) {
                placeholder("exclamationmark.triangle", problem.title, problem.localizedDescription)
                startupDetails
                Button("Check connection") { send(.refresh) }.disabled(model.busy)
            }
        } else if let status = model.status, !status.online {
            VStack(spacing: 16) {
                Image(systemName: model.installFailure == nil && !status.desired_running && model.startFailure == nil
                      ? "power" : "exclamationmark.triangle")
                    .font(.largeTitle).foregroundColor(.secondary)
                let failedBeforeLaunch = model.startFailure != nil && !status.desired_running
                Text(verbatim: model.installFailure?.title ?? (failedBeforeLaunch ? "Couldn’t start the service" : model.serviceLabel))
                    .font(.title2.bold())
                if model.stopUnconfirmed {
                    Text("The last stop is unconfirmed. Stopping again may interrupt work.")
                    if desktop.pending == nil { Button("Check connection") { send(.refresh) }.disabled(model.busy) }
                } else {
                    Text(verbatim: model.installFailure?.detail ?? (failedBeforeLaunch
                        ? "Review the startup error and refresh status before retrying." : status.recovery))
                        .multilineTextAlignment(.center).frame(maxWidth: 480).textSelection(.enabled)
                }
                startupDetails
                if model.canSetUpAndStart {
                    Button("Set up and start") { send(.setupAndStart) }
                        .desktopAction(.primary).controlSize(.large).disabled(model.busy)
                    Text("Close the window to keep working in the background. Quitting stops the service.")
                        .font(.callout).foregroundColor(.secondary)
                } else if model.canInstall && !model.installationHeld
                            && (status.pending_installation || status.needsUpdate || model.installFailure != nil) {
                    Button(status.installTitle) { send(.install) }
                        .buttonStyle(.borderedProminent).disabled(model.busy)
                } else if model.canStart {
                    Button("Start service") { send(.start) }
                        .buttonStyle(.borderedProminent).disabled(model.busy)
                }
                if model.canStop {
                    Button(model.stopTitle) { send(.stop) }.disabled(model.busy)
                }
                if status.desired_running && !model.stopUnconfirmed && desktop.pending == nil {
                    Button("Check connection") { send(.refresh) }.disabled(model.busy)
                }
                Button("Recovery steps") {
                    if let showRecovery { showRecovery() } else { desktop.navigate(.diagnostics) }
                }.desktopAction(model.installationHeld ? .primary : .navigation)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ProgressView("Loading workspace…").frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    @ViewBuilder private var startupDetails: some View {
        if let failure = model.startFailure {
            DisclosureGroup("Startup error") {
                ScrollView {
                    Text(verbatim: failure.message).font(.callout).textSelection(.enabled)
                }.frame(maxHeight: 112)
            }.frame(maxWidth: 480)
        }
        if model.startFailure != nil || model.status?.desired_running == true || model.stopUnconfirmed {
            Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.busy)
        }
    }

    private func placeholder(_ symbol: String, _ title: String, _ message: String) -> some View {
        VStack(spacing: 10) {
            Image(systemName: symbol).font(.largeTitle).foregroundColor(.secondary).accessibilityHidden(true)
            Text(verbatim: title).font(.title3.bold())
            Text(verbatim: message).foregroundColor(.secondary).frame(maxWidth: 380)
        }
        .multilineTextAlignment(.center).padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func sidebar(_ snapshot: WorkspaceSnapshot) -> some View {
        List(selection: $model.scope) {
            Section("Workspace") {
                destination(.all, "All tickets", "checklist", snapshot.tasks.count)
                destination(.attention, "Needs attention", "exclamationmark.circle", snapshot.attention.count)
                destination(.running, "Running", "waveform.path.ecg", snapshot.sessions.count)
            }
            Section("Projects") {
                if snapshot.projects.isEmpty { Text("No projects").foregroundColor(.secondary) }
                ForEach(snapshot.projects) { project in
                    destination(.project(project.id), project.name, project.paused ? "pause.circle" : "folder",
                                snapshot.projectCounts[project.id, default: 0])
                        .help(project.path)
                        .accessibilityHint(project.paused ? "Project queue paused" : project.path)
                        .contextMenu {
                            projectLinks(project, snapshot)
                        }
                }
            }
        }
        .listStyle(.sidebar)
    }

    @ViewBuilder private func projectLinks(_ project: WorkspaceSnapshot.Project, _ snapshot: WorkspaceSnapshot) -> some View {
        Button("Project settings") {
            desktop.openOverview(.projects, revision: snapshot.revision, project: project.id)
        }
        Button("Tickets") {
            desktop.openOverview(.tickets, revision: snapshot.revision, project: project.id)
        }
    }

    private func destination(_ scope: WorkspaceScope, _ title: String, _ symbol: String, _ count: Int) -> some View {
        Label {
            HStack(spacing: 4) {
                Text(verbatim: title).lineLimit(1)
                Spacer(minLength: 2)
                Text(verbatim: String(count)).font(.caption.monospacedDigit()).foregroundColor(.secondary)
            }
        } icon: {
            Image(systemName: symbol)
        }
        .accessibilityElement(children: .combine).tag(scope)
    }

    private func browser(_ snapshot: WorkspaceSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                Text(verbatim: model.heading).font(.title2.bold()).lineLimit(2)
                if let project = model.project {
                    Text(verbatim: project.path).font(.caption).lineLimit(1).truncationMode(.middle)
                        .foregroundColor(.secondary).help(project.path).textSelection(.enabled)
                    if project.paused { Label("Queue paused", systemImage: "pause.circle").foregroundColor(.orange) }
                    HStack { projectLinks(project, snapshot) }
                        .controlSize(.small).disabled(desktop.state.isNull)
                }
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass").foregroundColor(.secondary).accessibilityHidden(true)
                    TextField("Search", text: $model.query)
                        .textFieldStyle(.plain).focused($searchFocused)
                        .accessibilityLabel("Search this list")
                        .onAppear { focusSearchIfRequested() }
                        .onChange(of: model.searchRequested) { _ in focusSearchIfRequested() }
                        .onExitCommand { model.query = "" }
                    if !model.query.isEmpty {
                        Button { model.query = "" } label: { Image(systemName: "xmark.circle.fill") }
                            .buttonStyle(.plain).foregroundColor(.secondary).accessibilityLabel("Clear search")
                    }
                }
                .padding(7).background(Color.secondary.opacity(0.1), in: RoundedRectangle(cornerRadius: 7))
            }
            .padding(14)
            Divider()
            if model.rows.isEmpty {
                emptyList
            } else {
                List(selection: $model.selection) {
                    ForEach(model.rows) { row in
                        summary(row, snapshot).tag(row.id)
                    }
                }
                .listStyle(.inset)
            }
        }
    }

    private func focusSearchIfRequested() {
        guard model.searchRequested else { return }
        searchFocused = true
        model.searchRequested = false
    }

    @ViewBuilder private var emptyList: some View {
        if model.searching {
            placeholder("magnifyingglass", "No matches", "Try another search or clear the search field.")
        } else if model.scope == .attention {
            placeholder("checkmark.circle", "Nothing needs attention", "New items will appear here.")
        } else if model.scope == .running {
            placeholder("waveform.path.ecg", "No running sessions", "Active sessions will appear here.")
        } else {
            placeholder("checklist", "No tickets", "Choose Add project or New ticket in the sidebar.")
        }
    }

    @ViewBuilder private func summary(_ row: WorkspaceRow, _ snapshot: WorkspaceSnapshot) -> some View {
        let linked = row.taskID.flatMap { snapshot.taskByID[$0] }
        VStack(alignment: .leading, spacing: 4) {
            switch row {
            case .task(let task):
                Text(verbatim: task.title).font(.headline).lineLimit(2)
                if model.project == nil, let project = snapshot.projectByID[task.project_id] {
                    Text(verbatim: project.name).foregroundColor(.secondary).lineLimit(1)
                }
                HStack(spacing: 5) {
                    if snapshot.attentionTasks.contains(task.id) {
                        Image(systemName: "exclamationmark.circle.fill").foregroundColor(.orange)
                            .accessibilityLabel("Needs attention")
                    }
                    Text(verbatim: displayWords(task.lifecycle)).lineLimit(1)
                    if let phase = task.phase { Text(verbatim: "· \(displayWords(phase))").lineLimit(1) }
                }
                .font(.caption).foregroundColor(.secondary)
            case .attention(let item):
                Text(verbatim: item.title).font(.headline).lineLimit(2)
                Text(verbatim: linked?.title ?? "No linked task").lineLimit(1).foregroundColor(.secondary)
                Text(verbatim: item.action).font(.caption).lineLimit(2)
            case .session(let session):
                Text(verbatim: linked?.title ?? session.name).font(.headline).lineLimit(2)
                Text(verbatim: linked == nil ? "No linked task · \(session.id)" : session.name)
                    .lineLimit(1).truncationMode(.middle).foregroundColor(.secondary)
                Text(verbatim: session.metadata).font(.caption).lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 7)
        .accessibilityElement(children: .combine)
    }
}

@MainActor
private struct WorkspaceDetail: View {
    let snapshot: WorkspaceSnapshot
    let row: WorkspaceRow
    @ObservedObject var desktop: DesktopModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                switch row {
                case .attention(let item): attention(item)
                case .session(let value): session(value)
                case .task: EmptyView()
                }
                if let task = row.taskID.flatMap({ snapshot.taskByID[$0] }) {
                    taskDetail(task)
                } else {
                    Text("No task is linked in this workspace.")
                        .foregroundColor(.secondary)
                }
            }
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(24)
        }
        .background(Color(nsColor: .textBackgroundColor))
    }

    @ViewBuilder private func taskDetail(_ task: WorkspaceSnapshot.Task) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let project = snapshot.projectByID[task.project_id] {
                Label { Text(verbatim: project.name) } icon: { Image(systemName: "folder") }
                    .foregroundColor(.secondary)
            }
            Text(verbatim: task.title).font(.title.bold()).accessibilityAddTraits(.isHeader)
            Text(verbatim: task.id).font(.caption.monospaced()).foregroundColor(.secondary)
            HStack {
                ForEach([DesktopPage.tickets, .decisions, .history], id: \.self) { page in
                    Button(page.rawValue.capitalized) {
                        desktop.openOverview(page, revision: snapshot.revision, project: task.project_id, task: task.id)
                    }
                }
            }.disabled(desktop.state.isNull)
            HStack {
                Text(verbatim: displayWords(task.lifecycle)).font(.callout.bold())
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Color.accentColor.opacity(0.12), in: Capsule())
                if let phase = task.phase { Text(verbatim: displayWords(phase)).foregroundColor(.secondary) }
            }
        }
        ForEach(snapshot.attention.filter { $0.task_id == task.id && row.id != .attention($0.id) }) { item in
            attention(item)
        }
        if let reason = task.waiting, !reason.isEmpty { field("Status reason", reason) }
        if let next = task.next, !next.isEmpty { field("Next step", next) }
        ForEach(snapshot.sessions.filter { $0.task_id == task.id && row.id != .session($0.id) }) { value in
            session(value)
        }
        Divider()
        field("Description", task.description.isEmpty ? "No description" : task.description)
        if task.truncated {
            Text("Preview limited to 8,192 characters. Open Tickets for the full description.")
                .font(.callout).foregroundColor(.secondary)
        }
    }

    private func field(_ title: String, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
            Text(verbatim: text).fixedSize(horizontal: false, vertical: true)
        }
    }

    private func attention(_ item: WorkspaceSnapshot.Attention) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Needs attention", systemImage: "exclamationmark.circle.fill").foregroundColor(.orange)
            field(item.title, item.reason)
            Button(item.action) {
                desktop.openOverviewAttention(item.id, revision: snapshot.revision)
            }.disabled(desktop.state.isNull)
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(14)
        .background(Color.orange.opacity(0.09), in: RoundedRectangle(cornerRadius: 10))
    }

    private func session(_ session: WorkspaceSnapshot.Session) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Running session", systemImage: "waveform.path.ecg").foregroundColor(.secondary)
            Text(verbatim: session.name).font(.headline)
            Text(verbatim: session.metadata)
            Text(verbatim: session.id).font(.caption.monospaced()).foregroundColor(.secondary)
            Button("Open session") {
                let task = session.task_id.flatMap { snapshot.taskByID[$0] }
                desktop.openOverview(.sessions, revision: snapshot.revision, project: task?.project_id ?? "",
                                     task: task?.id ?? "", session: session.id)
            }.disabled(desktop.state.isNull)
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(14)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
    }
}
