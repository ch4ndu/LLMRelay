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
    var has_workspace_data: Bool?

    var startWarning: String? {
        guard (has_workspace_data ?? installed), canStart || canSetUpAndStart else { return nil }
        return "Starting can resume approved work and use provider credits."
    }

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
            if !installed { return "Service not installed" }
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
        if login_pending != nil { return "Use the Taskdeck menu bar to finish the interrupted login change." }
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
                return "Taskdeck couldn’t confirm whether the service started. Check the connection before stopping it. Stopping may interrupt work."
            }
        }
        if startup_state == .starting { return "The service is starting. Check the connection again in a moment." }
        if installed { return "Choose Start service to open your workspace. Closing the window leaves the service running. Quitting Taskdeck stops it." }
        return "Taskdeck will install and start a local service on this Mac to manage tasks and agents. Starting at login is optional."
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
            title = "This database needs a different version of Taskdeck"
            detail = "This folder uses database version \(version). Open it with a version of Taskdeck that supports it. Recovery steps explains when you can start fresh in a separate folder."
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
        case .incompatible: return "This service does not support the native workspace. Update the service when work is idle."
        case .protocolRefused: return "The service and this app use incompatible protocols. Use an app built for this service version."
        case .tooLarge: return "This workspace exceeds the data limit. Open Diagnostics for help."
        case .invalid: return "Taskdeck couldn’t verify the data for this instance. Refresh or check the service in the menu bar."
        case .changed: return "Check the selected path and refresh. Quit and relaunch the app to select a different instance."
        case .failed: return "Check the service status and refresh. Taskdeck will also try again automatically."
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
    }

    let instance_key, incarnation, revision: String
    let projects: [Project]
    let tasks: [Task]
    let attention: [Attention]
    let sessions: [Session]
    let stop_task_ids: [String?]?
    private(set) var projectByID: [String: Project] = [:]
    private(set) var taskByID: [String: Task] = [:]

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
        }
        func linked(_ id: String?) -> Bool { id.map { value.taskByID[$0] != nil } ?? true }
        guard value.attention.allSatisfy({ linked($0.task_id) && !$0.title.isEmpty && !$0.action.isEmpty }),
              value.sessions.allSatisfy({ linked($0.task_id) && !$0.provider.isEmpty && !$0.readiness.isEmpty }),
              value.stop_task_ids?.allSatisfy(linked) != false
        else { throw WorkspaceProblem.invalid }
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

/// Limit support details to service facts and opaque identifiers. A request can
/// contain private ticket text, project paths and the user's original inputs.
@MainActor
struct CopyRecoveryDetails: View {
    @ObservedObject var model: WorkspaceModel
    let pending: SavedMutation

    var body: some View {
        let version = model.installFailure?.incompatibleVersion.map(String.init) ?? "unknown"
        let summary = [
            "Taskdeck · Unconfirmed request",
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
    @Published var notificationsEnabled = false
    @Published var otherWorkspaces: [String] = []
    @Published var explicitFolder = false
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
    @Published private(set) var snapshot: WorkspaceSnapshot?
    @Published private(set) var problem: WorkspaceProblem?

    func apply(_ value: WorkspaceSnapshot) {
        problem = nil
        snapshot = value
    }

    func clear(_ problem: WorkspaceProblem? = nil) {
        if problem?.invalidatesStatus == true { status = nil }
        snapshot = nil
        self.problem = problem
    }
}

enum WorkspaceFolders {
    static let support = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
    static let instances = support.appendingPathComponent("LLMRelay/Instances")

    // The service independently checks the actual selector, paths and owners.
    static func others(excluding selected: String) -> [String] {
        let files = FileManager.default
        let original = instances.appendingPathComponent("Default")
        let fallback = files.fileExists(atPath: original.path) ? original : support.appendingPathComponent("AgenticJira")
        let candidates = (try? files.contentsOfDirectory(atPath: instances.path)) ?? []
        let created = candidates.filter { UUID(uuidString: $0)?.uuidString.lowercased() == $0 }
            .sorted().map { instances.appendingPathComponent($0) }
        return ([fallback] + created).compactMap { folder in
            guard folder.path != selected, folder.resolvingSymlinksInPath().path == folder.path,
                  let attrs = try? files.attributesOfItem(atPath: folder.path),
                  attrs[.type] as? FileAttributeType == .typeDirectory,
                  (attrs[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
                  let mode = attrs[.posixPermissions] as? NSNumber, mode.intValue & 0o077 == 0 else { return nil }
            return folder.path
        }
    }
}

enum WorkspaceAction: Equatable {
    case refresh, install, start, stop, diagnostics, startFresh, setupAndStart, login, notificationSettings, notifications
    case selectWorkspace(String)
}

@MainActor
struct WorkspaceHeader: View {
    @ObservedObject var model: WorkspaceModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        HStack(spacing: 14) {
            HStack(spacing: 6) {
                Circle().fill(serviceColor).frame(width: 8, height: 8).accessibilityHidden(true)
                Text(verbatim: model.canSetUpAndStart ? "Local workspace" : model.serviceLabel)
                    .font(.headline)
            }
            Divider().frame(height: 18)
            Text(verbatim: model.path)
                .font(.callout).foregroundColor(.secondary).textSelection(.enabled)
                .lineLimit(1).truncationMode(.middle).help(model.path)
                .frame(maxWidth: .infinity, alignment: .leading)
            if model.snapshot != nil && model.busy { ProgressView().controlSize(.small).accessibilityLabel("Refreshing") }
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

    private var switchBlock: String? {
        guard let status = model.status, status.data_dir == model.path else { return "Refresh to verify this workspace." }
        if model.explicitFolder { return "You opened a specific data folder. Reopen Taskdeck without a folder to switch the default workspace." }
        if model.stopUnconfirmed { return "Confirm the stop above before switching workspaces." }
        if status.online || status.desired_running { return "Stop the service first. Review active tasks before you stop it." }
        if status.pending_installation {
            return model.incompatibleDatabase ? "Open this workspace in a compatible version to finish installation first."
                : "Finish installing the service first."
        }
        if status.login_pending != nil || status.login_enabled { return "Finish any login change and disable start at login first." }
        if desktop.hasDraft { return "Save or discard open edits first." }
        if desktop.hasComments { return "Finish your unsent comments first." }
        if !desktop.storageAvailable { return "Refresh to check saved requests first." }
        return status.canStartFresh ? nil : "Refresh to check the service status."
    }

    private var freshBlock: String? {
        if let switchBlock { return switchBlock }
        if let status = model.status, !status.installed, status.has_workspace_data == false, desktop.pending == nil {
            return "This workspace is already empty. Choose Set up and start to use it."
        }
        return nil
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
                    Text("Work is on hold after a restore. Resolve each affected record in Diagnostics. Only the offline database tools can release the hold. Paused tasks stay paused.")
                } else if model.status?.online != true {
                    DisclosureGroup("If work is on hold") {
                        Text("Restarting does not clear a hold. Check the logs while offline. When connected, open Diagnostics to review affected tasks, checks and recovery steps. A database restore hold also needs the offline database tools.")
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let problem = model.problem { Text(verbatim: problem.localizedDescription) }
                if let failure = model.installFailure, failure.recoveryDiagnostic == nil { Text(verbatim: failure.detail) }
                if let status = model.status {
                    if status.online {
                        Text("Review active tasks and saved requests before stopping. Restarting can resume eligible work and use provider quota. Check the restart choices in Diagnostics.")
                    } else if !model.stopUnconfirmed && model.installFailure == nil {
                        Text(verbatim: status.recovery)
                    }
                    if model.stopUnconfirmed {
                        Text("The last stop is unconfirmed. Checking status alone can’t confirm a stop. Stopping again may interrupt work.")
                    }
                    if let warning = status.startWarning, model.canStart || model.canSetUpAndStart {
                        Text(warning).foregroundColor(.orange)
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
                    Text("Switch workspace").font(.headline).accessibilityAddTraits(.isHeader)
                    Text("The app and command line will use the selected folder by default. Projects, drafts and unconfirmed requests stay in their own folders. Switching won’t start a service or resend anything.")
                    if desktop.pending != nil {
                        Text("To check this request later, return to this folder in Recovery steps. Don’t repeat the action in another workspace.")
                            .foregroundColor(.orange)
                    }
                    if let reason = freshBlock { Text(verbatim: reason).foregroundColor(.secondary) }
                    Button("Start fresh…") { send(.startFresh) }.disabled(freshBlock != nil)
                    if !model.otherWorkspaces.isEmpty {
                        Text("Other workspaces").font(.headline)
                        ForEach(model.otherWorkspaces, id: \.self) { path in
                            HStack {
                                Text(verbatim: path).font(.callout).textSelection(.enabled)
                                Spacer()
                                Button("Return to folder…") { send(.selectWorkspace(path)) }
                                    .disabled(switchBlock != nil)
                            }
                        }
                    }
                }
            }
            .disabled(model.busy || model.settingUp || desktop.busy)
            .frame(maxWidth: 620, alignment: .leading).padding(24)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private func recoveryHold(_ diagnostic: String) -> some View {
        Text("Recovery is blocking installation").font(.headline).accessibilityAddTraits(.isHeader)
        Text("An unfinished recovery record has no confirmed owner. Keep the original folder and its locks intact. Restarting won’t clear this record.")
        Text("Check service-error.log and run these read-only checks in Terminal with a compatible copy of Taskdeck. They don’t release a hold.")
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

    var body: some View {
        Group {
            if let snapshot = model.snapshot, model.status?.observed == .running {
                service(snapshot)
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
                Text(verbatim: model.installFailure?.title ?? (failedBeforeLaunch ? "Couldn’t start the service" :
                    (model.canSetUpAndStart ? "Set up Taskdeck" : model.serviceLabel)))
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
                if let warning = status.startWarning, model.canStart || model.canSetUpAndStart {
                    Text(warning).font(.callout).foregroundColor(.orange)
                }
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

    private func service(_ snapshot: WorkspaceSnapshot) -> some View {
        let connected = !desktop.readOnly && !desktop.state.isNull
        return ScrollView {
            VStack(alignment: .leading, spacing: 19) {
                HStack {
                    Text("Local service").font(.title.bold())
                    Spacer()
                    Button("Check connection") { send(.refresh) }.disabled(model.busy)
                }
                VStack(alignment: .leading, spacing: 10) {
                    Label("Service running", systemImage: "checkmark.circle").font(.headline)
                        .foregroundColor(.green)
                    Text("Closing this window keeps the queue running. Quitting Taskdeck stops the service.")
                    if !connected {
                        Text("The service is running, but Taskdeck hasn’t loaded this workspace. Check the connection or open Recovery steps.")
                            .foregroundColor(.orange)
                    }
                }.taskPanel()
                VStack(alignment: .leading, spacing: 12) {
                    Text("Current work").font(.headline)
                    Text("\(snapshot.projects.count) projects · \(snapshot.sessions.count) live sessions · \(snapshot.attention.count) need attention")
                    switch snapshot.stopImpact {
                    case .idle: Text("No work is running.")
                    case .active(let tasks):
                        Text("Stopping can interrupt this work").fontWeight(.medium)
                        Text(verbatim: tasks).textSelection(.enabled)
                    case .unknown:
                        Text("Taskdeck couldn’t check all active work. Stopping may interrupt tasks.").foregroundColor(.orange)
                    }
                    HStack {
                        Button("All projects") { desktop.filterWorkspace("") }.disabled(!connected)
                        Button("Sessions") {
                            desktop.openOverview(.sessions, revision: desktop.state["revision"].text, project: "")
                        }.disabled(!connected)
                    }
                }.taskPanel()
                HStack {
                    Button("Recovery steps") {
                        if let showRecovery { showRecovery() } else { desktop.navigate(.diagnostics) }
                    }
                    Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.path.isEmpty)
                    Spacer()
                    if model.canStop { Button(model.stopTitle) { send(.stop) }.disabled(model.busy) }
                }
            }.padding(26).frame(maxWidth: 760)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
