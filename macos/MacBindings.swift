import Foundation

struct InstanceIdentity: Decodable {
    let instance_key: String
    let data_dir: String
    let diagnostics: String
    let bundled_executable_sha256: String?

    var bundledSHA256: String? { bundled_executable_sha256?.lowercased() }

    func decodeStatus(_ data: Data) throws -> ServiceStatus {
        var status = try JSONDecoder().decode(ServiceStatus.self, from: data)
        guard status.instance_key == instance_key, status.data_dir.utf8.elementsEqual(data_dir.utf8) else {
            throw WorkspaceProblem.changed
        }
        guard status.online == (status.incarnation != nil),
              !status.online || status.incarnation.flatMap(UUID.init(uuidString:)) != nil,
              status.installed == (status.generation != nil),
              status.installed == (status.installed_executable_sha256 != nil),
              status.has_workspace_data != nil else { throw WorkspaceProblem.invalid }
        status.bundledSHA256 = bundledSHA256
        return status
    }
}

typealias StopPreview = (impact: StopImpact, chats: Int?, status: ServiceStatus)
typealias MenuRunnerFactory = @MainActor (DesktopModel) throws -> any MenuCommands

enum MenuAlertAccess: Sendable {
    case authorized, provisional, denied, unknown
}

@MainActor
protocol MenuAlerts: AnyObject {
    func register(_ activate: @escaping @MainActor ([String: String]) -> Void)
    func checkAccess(_ complete: @escaping @MainActor @Sendable (MenuAlertAccess) -> Void)
    func openSettings() -> Bool
    func requestAccess(_ complete: @escaping @MainActor @Sendable (Bool, Bool) -> Void)
    func loadLedger(for key: String?) throws -> BackgroundAttention.Ledger?
    func persist(_ ledger: BackgroundAttention.Ledger, for key: String?) throws
    func requestIDs(_ complete: @escaping @MainActor @Sendable (Set<String>) -> Void)
    func deliver(_ delivery: BackgroundAttention.Delivery, instance: String,
                 complete: @escaping @MainActor @Sendable (Bool) -> Void)
}

struct SessionLabel {
    let name: String
    let status: String
    let revision: String
    let fullRevision: String

    var badge: String { status + " · " + revision }
}

enum MenuSource {
    case service(slack: SlackAlerts, alerts: any MenuAlerts, makeRunner: MenuRunnerFactory)
    case bound(slack: SlackAlerts, label: SessionLabel, bind: @MainActor (DesktopModel) throws -> BoundWorkspace)

    var slack: SlackAlerts {
        switch self {
        case .service(let slack, _, _), .bound(let slack, _, _): return slack
        }
    }

    var label: SessionLabel? {
        guard case .bound(_, let label, _) = self else { return nil }
        return label
    }

    var alerts: (any MenuAlerts)? {
        guard case .service(_, let alerts, _) = self else { return nil }
        return alerts
    }
}

@MainActor
final class BoundWorkspace {
    let status: ServiceStatus
    let attention: BackgroundControl.Attention
    let workspace: WorkspaceSnapshot
    private let client: NativeClient
    private weak var owner: DesktopModel?
    private var generation: UUID

    init(owner: DesktopModel, client: NativeClient, status: ServiceStatus,
         attention: BackgroundControl.Attention, workspace: WorkspaceSnapshot) throws {
        try Task.checkCancellation()
        guard owner.identity == nil, !owner.hasOpenWork else { throw DesktopError.stale }
        let identity = client.identity
        guard status.instance_key == identity.instanceKey, status.incarnation == identity.incarnation,
              desktopDigest(status.data_dir) == identity.instanceKey, status.observed == .running,
              !status.installed, status.generation == nil, status.bundledSHA256 == nil,
              status.installed_executable_sha256 == nil, !status.pending_installation,
              !status.login_enabled, status.login_pending == nil,
              UUID(uuidString: identity.incarnation) != nil,
              attention.instance_key == identity.instanceKey, attention.incarnation == identity.incarnation,
              workspace.instance_key == identity.instanceKey, workspace.incarnation == identity.incarnation,
              workspace.revision == attention.revision, let revision = UInt64(attention.revision),
              String(revision) == attention.revision else { throw WorkspaceProblem.changed }
        try attention.validate()
        self.owner = owner
        generation = owner.generation
        self.client = client
        self.status = status
        self.attention = attention
        self.workspace = workspace
    }

    func isCurrent(for model: DesktopModel) -> Bool {
        !Task.isCancelled && owner === model && generation == model.generation &&
            (model.identity == nil || model.identity == client.identity)
    }

    func connect(_ model: DesktopModel, force: Bool, observation: TargetObservation?) -> Bool {
        guard isCurrent(for: model) else { return false }
        model.connect(client, revision: attention.revision, force: force, targetObservation: observation)
        // The first connect replaces the generation before starting the state read.
        guard owner === model, model.identity == client.identity else { return false }
        generation = model.generation
        return true
    }

    func invalidate() {
        if let owner, owner.generation == generation, owner.identity == client.identity {
            owner.disconnect()
        }
        owner = nil
    }
}

protocol MenuCommands: Sendable {
    func checkUsualFolder(_ identity: InstanceIdentity) throws
    func readLaunchFolders(_ select: (String) throws -> Void) rethrows
    @MainActor func showDiagnostics(_ identity: InstanceIdentity)
    @MainActor func schedulePoll(failures: Int, poll: @escaping @MainActor @Sendable () -> Void) -> Timer
    func resolve(root: String, expectedInstanceKey: String?,
                 completion: @escaping @MainActor @Sendable (Result<InstanceIdentity, Error>) -> Void)
    func run<Value: Sendable>(_ identity: InstanceIdentity, selection: FolderSelection, arguments: [String],
                              decode: @escaping @Sendable (Data) throws -> Value,
                              completion: @escaping @MainActor @Sendable (Result<Value, Error>) -> Void)
    func backgroundControl(_ identity: InstanceIdentity) -> BackgroundControl
    func backgroundInstallation(_ identity: InstanceIdentity) -> any InstallationObserver
    func recheck(_ identity: InstanceIdentity, selection: FolderSelection,
                 completion: @escaping @MainActor @Sendable (Result<ServiceStatus, Error>) -> Void)
    func folders(_ command: FolderCommand, source: InstanceIdentity, selection: FolderSelection,
                 journal: any DesktopJournal, pending: SavedMutation?, checkRequest: Bool,
                 completion: @escaping @MainActor @Sendable (Result<FolderReport, Error>) -> Void)
    func previewStop(_ identity: InstanceIdentity, selection: FolderSelection,
                     completion: @escaping @MainActor @Sendable (Result<StopPreview, Error>) -> Void)
    func desktopClient(root: String, identity: DesktopIdentity) -> NativeClient
}

enum DesktopIntent {
    case submit(DesktopRequest)
    case probe(DesktopRequest)
    case stop(SavedMutation)
    case check(SavedMutation)
    case recover(SavedMutation)
    case remove(SavedMutation)
}

typealias DesktopAdmission = @MainActor (DesktopIntent, DesktopModel) throws -> Void

struct InputHeld: Error {
    // Only this exact refusal proves that none of the input was written.
    static func holdsInput(_ reply: J, for command: J) -> Bool {
        guard command["kind"] == "attachment_send_input", reply["ok"] == false,
              reply.fields.count == 3, reply["result"] == ["written": 0], reply["error"].present,
              let bytes = Data(base64Encoded: command["data_base64"].text) else { return false }
        return !bytes.isEmpty
    }
}

protocol WatchConnection: AnyObject, Sendable {
    func connect(_ identity: DesktopIdentity, complete: @escaping @MainActor @Sendable (Bool) -> Void)
    func submit(_ commands: [J], complete: @escaping @MainActor @Sendable (Result<J, Error>) -> Void)
    func close()
}

typealias WatchConnectionFactory = @MainActor @Sendable () -> (any WatchConnection)?
