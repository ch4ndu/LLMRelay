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
    var offlineWithoutStartRequest: Bool {
        observed == .offline && !desired_running && incarnation == nil && startup_state != .starting &&
            !pending_installation && login_pending == nil && !login_enabled
    }
    var needsUpdate: Bool {
        guard installed, let bundledSHA256, let installed_executable_sha256 else { return false }
        return bundledSHA256.lowercased() != installed_executable_sha256.lowercased()
    }
    var startArguments: [String]? {
        guard let generation, UUID(uuidString: generation) != nil, let has_workspace_data,
              let digest = installed_executable_sha256?.lowercased(),
              digest == bundledSHA256?.lowercased(), digest.utf8.count == 64,
              digest.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { return nil }
        return ["start", "--expected-generation", generation, "--expected-sha256", digest,
                "--expected-login", login_enabled ? "enabled" : "disabled",
                "--expected-workspace", has_workspace_data ? "present" : "absent"]
    }

    static func startRecoveryMessage(_ detail: String) -> String? {
        let refusal = "Login publication is unfinished. Finish the login change before starting."
        let line = detail.last?.isNewline == true ? String(detail.dropLast()) : detail
        guard line == refusal || line == "agentpane: " + refusal else { return nil }
        return "Your Start at login change is unfinished. Repeat the original change in the Argus Prime menu bar, then choose Start service again."
    }

    var installTitle: String {
        guard installed && !pending_installation else { return "Install service" }
        return needsUpdate ? "Update service" : "Reinstall service"
    }
    var canInstall: Bool { !online && !desired_running && (pending_installation || login_pending == nil) }
    var canStart: Bool {
        !online && installed && !desired_running && login_pending == nil && !pending_installation &&
            startArguments != nil && startup_state != .starting
    }
    var canStop: Bool { observed == .running || (observed == .offline && desired_running) }
    var canSetUpAndStart: Bool {
        canInstall && !installed && !pending_installation && !login_enabled && login_pending == nil &&
            has_workspace_data != nil
    }
    func canContinueSetup(from original: ServiceStatus) -> Bool {
        canStart && !login_enabled && !original.login_enabled && has_workspace_data == original.has_workspace_data &&
            instance_key == original.instance_key && data_dir == original.data_dir
    }
    var nextLoginOperation: LoginOperation { login_pending ?? (login_enabled ? .disable : .enable) }
    var loginActionTitle: String {
        if let pending = login_pending {
            return pending == .enable ? "Finish enabling service at login" : "Finish disabling service at login"
        }
        return login_enabled ? "Stop starting the service at login" : "Start the service at login"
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
            case .starting: return "Waiting for the service"
            case .exited: return "Service stopped unexpectedly"
            case .notLoaded: return "Service did not launch"
            case .unavailable, nil: return "Service unavailable"
            }
        }
    }

    var recovery: String {
        if pending_installation { return "Choose Install service to finish the interrupted installation." }
        if login_pending != nil { return "Use the Argus Prime menu bar to finish the interrupted login change." }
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
                return "Argus Prime couldn’t confirm whether the service started. Check the connection before stopping it. Stopping may interrupt work."
            }
        }
        if startup_state == .starting { return "The service is starting. Check the connection again in a moment." }
        if installed { return "Choose Start service to open your workspace. Closing the window leaves the service running. Quitting Argus Prime stops it." }
        return "Argus Prime will install and start a local service on this Mac to manage tasks and agents. Starting at login is optional."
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
        let prefix = "agentpane: unsupported database schema version "
        let number = message.dropFirst(prefix.count).prefix { $0 != ";" }
        incompatibleVersion = message.hasPrefix(prefix) ? Int(number) : nil
        if recoveryDiagnostic != nil {
            title = "Recovery is blocking installation"
            detail = "An unfinished recovery record has no confirmed owner. Open Recovery steps to check this folder offline or start fresh in another folder."
        } else if incompatibleVersion != nil {
            title = "This version can’t open your saved data"
            detail = "Open Recovery steps and choose Start fresh. If Argus Prime can’t verify the old service stopped, you can open a separate window. Your old data stays in its folder."
        } else {
            title = "Couldn’t install the service"
            detail = "Check the diagnostics folder, refresh status and try again. Your project folders stay in place."
        }
    }
}

enum WorkspaceProblem: LocalizedError {
    case configuration(String), incompatible, protocolRefused, tooLarge, invalid, changed, usualFolderChanged, failed

    var invalidatesStatus: Bool {
        switch self {
        case .incompatible, .tooLarge: return false
        default: return true
        }
    }

    var title: String {
        switch self {
        case .configuration: return "Couldn’t open this data folder"
        case .incompatible: return "Service update needed"
        case .protocolRefused: return "Incompatible service"
        case .tooLarge: return "Too much data to display"
        case .invalid: return "Couldn’t read the service response"
        case .changed: return "The service changed"
        case .usualFolderChanged: return "Couldn’t verify the usual data folder"
        case .failed: return "Couldn’t refresh the workspace"
        }
    }

    var errorDescription: String? {
        switch self {
        case .configuration(let message): return message
        case .incompatible: return "This service does not support the native workspace. Update the service when work is idle."
        case .protocolRefused: return "The app and service versions don’t work together. Open a compatible version of Argus Prime."
        case .tooLarge: return "This workspace exceeds the 8 MiB limit. Open Diagnostics for help."
        case .invalid: return "Argus Prime couldn’t verify this workspace. Refresh or check the service in the menu bar."
        case .changed: return "Check the data folder and refresh. Open Recovery steps to switch folders."
        case .usualFolderChanged:
            return "The usual data folder changed or can’t be verified. Restore the selection and refresh. Or press ⌘Q, choose Quit app only, then reopen Argus Prime."
        case .failed: return "Check the service status and refresh. Argus Prime will also try again automatically."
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

    private struct WaitProjection: Decodable {
        let events: [NotificationWait]?

        init(from decoder: Decoder) throws {
            // Unsupported wait kinds disable this destination only.
            events = try? [NotificationWait](from: decoder)
        }
    }

    private let notification_waits: WaitProjection?
    let notification_delay: String?
    var notificationWaits: [NotificationWait]? {
        guard let events = notification_waits?.events, events.count <= 2048 else { return nil }
        var ids = Set<String>()
        for event in events {
            guard event.id.utf8.count == 67,
                  event.id.range(of: #"^v1:[a-f0-9]{64}$"#, options: .regularExpression) != nil,
                  ids.insert(event.id).inserted, projectByID[event.project_id] != nil else { return nil }
            if let task = event.task_id {
                guard taskByID[task]?.project_id == event.project_id else { return nil }
            } else if event.kind != .blocker {
                return nil
            }
        }
        return events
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
        case instance_key, incarnation, revision, projects, tasks, attention, sessions, stop_task_ids, notification_waits, notification_delay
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
            "Argus Prime · Unconfirmed request",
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
    let slack: SlackAlerts

    init(slack: SlackAlerts) {
        self.slack = slack
    }

    var runningLabel: String?
    @Published var path = "" {
        didSet {
            if startupErrorExpanded && !path.utf8.elementsEqual(oldValue.utf8) { startupErrorExpanded = false }
        }
    }
    // A verified endpoint can serve reads before installation checks finish.
    // Only a missing/refused endpoint with local proof can display offline.
    @Published var live: BackgroundControl.Status?
    @Published var installationIssue: String?
    @Published var status: ServiceStatus?
    var observed: ServiceStatus.Observation? {
        if let live { return live.draining ? .draining : .running }
        return status?.observed
    }
    @Published var busy = false
    @Published var notice = ""
    @Published var notificationsDenied = false
    @Published var notificationsEnabled = false
    @Published var folderReview: FolderReviewSession?
    var pendingDeletionReview: (session: FolderReviewSession, report: FolderReport)?
    @Published var folderRecovery = ""
    var openSessionsAfterRefresh: String?
    @Published var explicitFolder = false
    @Published var settingUp = false
    @Published var installFailure: InstallationFailure?
    @Published var starting = false
    @Published var installing = false
    @Published var justInstalled = false
    @Published var shutdown: ShutdownStep?
    @Published var stopUnconfirmed = false
    @Published var startupErrorExpanded = false
    @Published var startFailure: (generation: String?, message: String, loginRecovery: Bool)? {
        didSet {
            guard startupErrorExpanded else { return }
            if let oldValue, let startFailure, oldValue == startFailure { return }
            startupErrorExpanded = false
        }
    }
    var loginRecovery: String? {
        guard let failure = startFailure, failure.loginRecovery else { return nil }
        return failure.message
    }
    var needsStopVerification: Bool {
        stopUnconfirmed && live == nil && status?.online != true && status?.desired_running != true
    }
    var stopTitle: String { needsStopVerification ? "Verify stop…" : "Stop service…" }
    var canStop: Bool {
        if case .usualFolderChanged? = problem { return false }
        return stopUnconfirmed || live != nil || status?.canStop == true ||
            (!path.isEmpty && status == nil && problem != nil)
    }
    var incompatibleDatabase: Bool { installFailure?.incompatibleVersion != nil }
    var installationHeld: Bool { incompatibleDatabase || installFailure?.recoveryDiagnostic != nil }
    var canSetUpAndStart: Bool { !stopUnconfirmed && !installationHeld && status?.canSetUpAndStart == true }
    var canInstall: Bool { !stopUnconfirmed && !incompatibleDatabase && status?.canInstall == true }
    var canStart: Bool { !stopUnconfirmed && !installationHeld && status?.canStart == true }
    var canChangeLogin: Bool {
        guard let status, status.installed, !status.pending_installation else { return false }
        return !installationHeld || status.login_enabled || status.login_pending != nil
    }
    var serviceLabel: String {
        if shutdown == .checking { return "Checking active work…" }
        if shutdown == .stopping { return "Stopping service…" }
        if settingUp { return "Setting up and starting…" }
        if stopUnconfirmed && live == nil && status?.online != true { return "Stop unconfirmed" }
        if installing { return "Installing service…" }
        if starting { return "Starting service…" }
        if live?.draining == true { return "Stopping service…" }
        if let installationIssue {
            return live == nil ? installationIssue : "Service running · " + installationIssue
        }
        if incompatibleDatabase { return "Incompatible workspace" }
        if justInstalled && status?.canStart == true && status?.desired_running == false { return "Installed · Ready to start" }
        if observed == .running, let runningLabel { return runningLabel }
        return status?.label ?? (problem == nil ? "Connecting" : "Unavailable")
    }
    @Published private(set) var snapshot: WorkspaceSnapshot?
    @Published private(set) var problem: WorkspaceProblem?

    struct AttentionSources: Equatable {
        let ids: Set<String>
        let count: Int
        let state: String

        init(_ attention: BackgroundControl.Attention) {
            ids = Set(attention.entries.map { $0.episode_key ?? $0.attention_id })
            count = attention.count
            state = attention.state
        }
    }

    // Timed waits can change at a fixed revision. Only a displayed reply
    // acknowledges the sources that prompted the read.
    private(set) var displayedSources: AttentionSources?

    func apply(_ value: WorkspaceSnapshot, sources: AttentionSources) {
        problem = nil
        displayedSources = sources
        snapshot = value
    }

    func clear(_ problem: WorkspaceProblem? = nil) {
        if problem?.invalidatesStatus == true { status = nil }
        displayedSources = nil
        snapshot = nil
        self.problem = problem
    }
}

enum WorkspaceFolders {
    static let support = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support")
    static let instances = support.appendingPathComponent("AgentPane/Instances")
}

enum WorkspaceAction: Equatable {
    case refresh, install, start, stop, diagnostics, setupAndStart, login, notificationSettings, notifications
    case folders(FolderEntry)
}

@MainActor
struct WorkspaceHeader: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: WorkspaceModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        HStack(spacing: studio.gap) {
            HStack(spacing: studio.rowGap) {
                Circle().fill(serviceColor).frame(width: 8, height: 8).accessibilityHidden(true)
                Text(verbatim: model.canSetUpAndStart && !model.busy ? "Local workspace" : model.serviceLabel)
                    .font(.headline)
            }
            Divider().frame(height: 18)
            Text(verbatim: model.path)
                .font(studio.secondary).foregroundColor(.secondary).textSelection(.enabled)
                .lineLimit(1).truncationMode(.middle).help(model.path)
                .frame(maxWidth: .infinity, alignment: .leading)
            if model.snapshot != nil && model.busy { ProgressView().controlSize(.small).accessibilityLabel("Refreshing") }
        }
        .padding(.horizontal, studio.inset).padding(.vertical, studio.gap)
    }

    private var serviceColor: Color {
        switch model.observed {
        case .running: return .green
        case .draining: return .orange
        default: return .secondary
        }
    }
}

@MainActor
struct WorkspaceFolderControls: View {
    @Environment(\.studio) private var studio
    @ObservedObject var workspace: WorkspaceModel
    @ObservedObject var desktop: DesktopModel
    let send: (WorkspaceAction) -> Void

    private var block: String? {
        guard let status = workspace.status, status.data_dir == workspace.path else {
            return "Check the connection to verify this folder."
        }
        if workspace.busy || workspace.settingUp { return "Wait for the current action to finish." }
        return desktop.workspaceSwitchBlock
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.gap) {
            Label("Data folders", systemImage: "folder").font(.headline).accessibilityAddTraits(.isHeader)
            Text(workspace.explicitFolder
                 ? "You opened a specific folder. Switching here leaves the usual data folder unchanged."
                 : "Switching changes the usual data folder for Argus Prime and its command line.")
            if desktop.hasOlderJournal {
                Text(verbatim: DesktopError.olderJournal.localizedDescription).foregroundColor(studio.colors.warning)
            } else if desktop.pending != nil {
                Text("Keep this folder to check the unconfirmed request later. Don’t repeat the action.")
                    .foregroundColor(studio.colors.warning)
            }
            if let block {
                Label(block, systemImage: "info.circle").foregroundColor(.secondary)
            }
            HStack {
                Button("Start fresh…") { send(.folders(.fresh)) }.desktopAction(.secondary)
                Button("Data folders…") { send(.folders(.folders)) }
                Button("Check recovery…") { send(.folders(.recovery)) }
            }.disabled(block != nil)
            Text("Valid Mac-wide safety passes can carry over. New projects need their own checks. Signed withdrawals always stay.")
                .font(studio.secondary).foregroundColor(.secondary)
            Button("Clear all passes…") { send(.folders(.passes)) }.disabled(block != nil)
        }.fixedSize(horizontal: false, vertical: true)
    }
}

@MainActor
struct WorkspaceRecovery: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var desktop: DesktopModel
    let send: (WorkspaceAction) -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                Label("Recovery steps", systemImage: "stethoscope").font(studio.title).accessibilityAddTraits(.isHeader)
                Text(verbatim: model.serviceLabel).font(.headline)
                Text(verbatim: model.path).textSelection(.enabled)
                if desktop.pending != nil {
                    Text("One action is still unconfirmed in this workspace. Keep this folder and its saved request. Nothing is sent again when you check the connection.")
                    Text("Reconnect to this workspace and choose Check request status. If it stays offline, copy the recovery details for support. Don’t repeat the action.")
                }
                UnsentReviewDrafts(model: desktop)
                if let diagnostic = model.installFailure?.recoveryDiagnostic {
                    recoveryHold(diagnostic)
                } else if desktop.workspaceIndex.restoreHeld {
                    Text("Work is on hold after a restore. Resolve each affected record in Diagnostics. Only the offline database tools can release the hold. Paused tasks stay paused.")
                } else if model.live == nil && model.status?.online != true {
                    DisclosureGroup("If work is on hold") {
                        Text("Restarting does not clear a hold. Check the logs while offline. When connected, open Diagnostics to review affected tasks, checks and recovery steps. A database restore hold also needs the offline database tools.")
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let problem = model.problem { Text(verbatim: problem.localizedDescription) }
                if let failure = model.installFailure, failure.recoveryDiagnostic == nil { Text(verbatim: failure.detail) }
                if let status = model.status {
                    if status.online {
                        Text("Before stopping, review active tasks and saved requests. A restart can resume work and use credits. Check Diagnostics → Restart.")
                    } else if !model.stopUnconfirmed && model.installFailure == nil {
                        Text(verbatim: model.loginRecovery ?? status.recovery)
                    }
                    if let warning = status.startWarning, model.canStart || model.canSetUpAndStart {
                        Text(warning).foregroundColor(studio.colors.warning)
                    }
                    serviceActions(status)
                } else if model.canStop {
                    Button(model.stopTitle) { send(.stop) }
                }
                Group {
                    if model.stopUnconfirmed {
                        Text("The last stop is unconfirmed. Checking status alone can’t confirm a stop. Stopping again may interrupt work.")
                    }
                    HStack {
                        if desktop.pending == nil { Button("Check connection") { send(.refresh) } }
                        Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.path.isEmpty)
                    }
                    Text("Check service-error.log for the cause. Remove secrets before sharing logs.")
                        .font(studio.secondary).foregroundColor(.secondary)
                    Divider()
                    WorkspaceFolderControls(workspace: model, desktop: desktop, send: send)
                }
            }
            .disabled(model.busy || model.settingUp || desktop.busy || desktop.confirmation != nil)
            .lineLimit(nil)
            .fixedSize(horizontal: false, vertical: true)
            .studioCard().frame(maxWidth: 660, alignment: .leading).padding(studio.inset)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private func recoveryHold(_ diagnostic: String) -> some View {
        Text("Recovery is blocking installation").font(.headline).accessibilityAddTraits(.isHeader)
        Text("An unfinished recovery record has no confirmed owner. Keep the original folder and its locks intact. Restarting won’t clear this record.")
        Text("Check service-error.log and run these read-only checks in Terminal with a compatible copy of Argus Prime. They don’t release a hold.")
        if let command = BundledCLI.databaseCommand(for: model.path) {
            Text(verbatim: "\(command) inspect\n\(command) check")
                .font(studio.code).textSelection(.enabled)
        }
        Text("Resolve reported sessions, checks, claims and external references before installing again. If the owner is still unknown, get help with the recovery record or use Start fresh below.")
        Text("Use database release-hold only for a restore hold, after confirming the service stopped and resolving all reported issues. Paused work stays paused.")
        DisclosureGroup("Installation details") {
            Text(verbatim: diagnostic).font(studio.secondary).textSelection(.enabled)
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
            if model.canChangeLogin {
                Button(status.loginActionTitle) { send(.login) }
            }
        }
        if model.canInstall && !model.installationHeld && status.installed && !status.pending_installation &&
            !status.needsUpdate && model.installFailure == nil {
            Button(status.installTitle) { send(.install) }
        }
    }
}

@MainActor
struct WorkspaceView: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: WorkspaceModel
    @ObservedObject var desktop: DesktopModel
    let send: (WorkspaceAction) -> Void
    var showRecovery: (() -> Void)? = nil

    var body: some View {
        Group {
            if let snapshot = model.snapshot, model.observed == .running {
                service(snapshot)
            } else {
                ScrollView {
                    connection.studioCard().frame(maxWidth: 560).padding(studio.inset)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private var connection: some View {
        if model.shutdown != nil || model.settingUp || model.installing || model.starting {
            ProgressView(model.serviceLabel)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if model.problem != nil || model.installationIssue != nil || model.observed == .draining ||
                    (model.stopUnconfirmed && model.status == nil) {
            VStack(spacing: studio.gap) {
                if let problem = model.problem {
                    placeholder("exclamationmark.triangle", problem.title, problem.localizedDescription)
                } else {
                    Text(verbatim: model.serviceLabel).font(.headline)
                }
                startupDetails
                if model.canStop {
                    Button(model.stopTitle) { send(.stop) }.disabled(model.busy || desktop.busy || desktop.confirmation != nil)
                }
                Button("Check connection") { send(.refresh) }.desktopAction(.primary).disabled(model.busy)
                Button("Recovery steps") {
                    if let showRecovery { showRecovery() } else { desktop.navigate(.diagnostics) }
                }.desktopAction(.navigation)
            }.frame(maxWidth: .infinity)
        } else if let status = model.status, !status.online {
            VStack(spacing: studio.gap) {
                if model.canSetUpAndStart, status.has_workspace_data == false, model.installFailure == nil,
                   model.startFailure == nil, model.folderRecovery.isEmpty, desktop.pending == nil, !desktop.hasOlderJournal {
                    StudioArtwork(artwork: .lookout, size: 64)
                } else {
                    Image(systemName: model.installFailure == nil && !status.desired_running && model.startFailure == nil
                          ? "power" : "exclamationmark.triangle")
                        .font(.largeTitle).foregroundColor(studio.colors.accent)
                        .padding(studio.gap)
                        .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                }
                let failedBeforeLaunch = model.startFailure != nil && !status.desired_running
                Text(verbatim: model.installFailure?.title ?? (failedBeforeLaunch ? "Couldn’t start the service" :
                    (model.canSetUpAndStart ? "Set up Argus Prime" : model.serviceLabel)))
                    .font(studio.title)
                if model.stopUnconfirmed {
                    Text("The last stop is unconfirmed. Stopping again may interrupt work.")
                    if desktop.pending == nil { Button("Check connection") { send(.refresh) }.disabled(model.busy) }
                } else {
                    Text(verbatim: model.installFailure?.detail ?? model.loginRecovery ?? (failedBeforeLaunch
                        ? "Review the startup error and refresh status before retrying." : status.recovery))
                        .multilineTextAlignment(.center).frame(maxWidth: 480).textSelection(.enabled)
                }
                startupDetails
                if let warning = status.startWarning, model.canStart || model.canSetUpAndStart {
                    Text(warning).font(studio.secondary).foregroundColor(studio.colors.warning)
                }
                if model.canSetUpAndStart {
                    Button("Set up and start") { send(.setupAndStart) }
                        .desktopAction(.primary).controlSize(.large).disabled(model.busy)
                    Text("Close the window to keep working in the background. Quitting stops the service.")
                        .font(studio.secondary).foregroundColor(.secondary)
                } else if model.canInstall && !model.installationHeld
                            && (status.pending_installation || status.needsUpdate || model.installFailure != nil) {
                    Button(status.installTitle) { send(.install) }
                        .desktopAction(.primary).disabled(model.busy)
                } else if model.canStart {
                    Button("Start service") { send(.start) }
                        .desktopAction(.primary).disabled(model.busy)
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
            .disabled(desktop.busy || desktop.confirmation != nil)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ProgressView("Opening your projects…").frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    @ViewBuilder private var startupDetails: some View {
        if let failure = model.startFailure, !failure.loginRecovery {
            StudioDisclosure("Startup error", isExpanded: $model.startupErrorExpanded) {
                ScrollView {
                    Text(verbatim: failure.message).font(studio.secondary).textSelection(.enabled)
                }.frame(maxHeight: 112)
            }.frame(maxWidth: 480)
        }
        if model.startFailure != nil || model.status?.desired_running == true || model.stopUnconfirmed {
            Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.busy)
        }
    }

    private func placeholder(_ symbol: String, _ title: String, _ message: String) -> some View {
        VStack(spacing: studio.gap) {
            Image(systemName: symbol).font(.largeTitle).foregroundColor(.secondary).accessibilityHidden(true)
            Text(verbatim: title).font(.title3.bold())
            Text(verbatim: message).foregroundColor(.secondary).frame(maxWidth: 380)
        }
        .multilineTextAlignment(.center).padding(studio.inset)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func service(_ snapshot: WorkspaceSnapshot) -> some View {
        let connected = !desktop.readOnly && !desktop.state.isNull
        return ScrollView {
            VStack(alignment: .leading, spacing: studio.gap) {
                HStack {
                    Label("Service and recovery", systemImage: "server.rack").font(studio.title)
                    Spacer()
                    Button("Check connection") { send(.refresh) }.disabled(model.busy)
                }
                VStack(alignment: .leading, spacing: studio.gap) {
                    StudioBadge("Service running", .success)
                    Text(verbatim: model.path).textSelection(.enabled).foregroundColor(studio.muted)
                    Text("Closing this window keeps the queue running. Quitting Argus Prime stops the service.")
                    if let issue = model.installationIssue { Text(verbatim: issue).foregroundColor(studio.colors.warning) }
                    if let status = model.status, model.canChangeLogin {
                        Button(status.loginActionTitle) { send(.login) }
                            .disabled(model.busy || model.settingUp || desktop.busy || desktop.confirmation != nil)
                    }
                    if !connected {
                        Text("The service is running, but Argus Prime hasn’t loaded this workspace. Check the connection or open Recovery steps.")
                            .foregroundColor(studio.colors.warning)
                    }
                }.taskPanel()
                VStack(alignment: .leading, spacing: studio.gap) {
                    Text("Current work").font(.headline)
                    Text("\(snapshot.projects.count) projects · \(snapshot.sessions.count) live sessions · \(snapshot.attention.count) need attention")
                    switch snapshot.stopImpact {
                    case .idle: Text("No work is running.")
                    case .active(let tasks):
                        Label("Stopping may interrupt these tasks", systemImage: "exclamationmark.triangle")
                            .foregroundColor(studio.colors.warning)
                        Text(verbatim: tasks).textSelection(.enabled)
                    case .unknown:
                        Text("Argus Prime couldn’t check all active work. Stopping may interrupt tasks.")
                            .foregroundColor(studio.colors.warning)
                    }
                    HStack {
                        Button("All projects") { desktop.filterWorkspace("") }.disabled(!connected)
                        Button("Watch") {
                            desktop.openOverview(.sessions, revision: desktop.state["revision"].text, project: "")
                        }.disabled(!connected)
                    }
                }.taskPanel()
                WorkspaceFolderControls(workspace: model, desktop: desktop, send: send)
                Divider()
                HStack {
                    Button("Recovery steps") {
                        if let showRecovery { showRecovery() } else { desktop.navigate(.diagnostics) }
                    }
                    Button("Diagnostics") { desktop.navigate(.diagnostics) }.disabled(!connected)
                    Spacer()
                    if model.canStop {
                        Button(model.stopTitle) { send(.stop) }.disabled(model.busy || desktop.busy || desktop.confirmation != nil)
                    }
                }
                Button("Show diagnostics folder") { send(.diagnostics) }.disabled(model.path.isEmpty)
            }.padding(studio.inset).frame(maxWidth: 760)
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
