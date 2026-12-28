import Combine
import Foundation

struct WorkspaceJournals: Equatable, Sendable {
    let pending, forms: String
    var retainedGeneration: Int?
}

enum FolderSelection: String, Decodable, Sendable {
    case usual = "default", explicit
}

enum FolderAction: String, Decodable, Sendable {
    case keep, returnTo = "return", recover, reviewDelete = "review_delete", delete, retry, cancel
    case clearPasses = "clear_passes"
}

enum FolderPhase: String, Decodable, Sendable {
    case preview, held, selected, draining, stopped, published, restarting, restoringLogin = "restoring_login"
    case deleteReview = "delete_review", cleaning, partial, complete
}

// The service must include the key even when it cannot determine a value.
@propertyWrapper
struct ReceiptField<Value: Decodable & Sendable>: Decodable, Sendable {
    let wrappedValue: Value?

    init(from decoder: Decoder) throws {
        let field = try decoder.singleValueContainer()
        if field.decodeNil() { wrappedValue = nil }
        else { wrappedValue = try field.decode(Value.self) }
    }
}

enum FolderEntry: Equatable {
    case fresh, folders, recovery, passes

    var command: FolderCommand {
        switch self {
        case .fresh, .folders: return FolderCommand(action: .keep, create: true)
        case .recovery: return FolderCommand(action: .recover, discover: true)
        case .passes: return FolderCommand(action: .clearPasses)
        }
    }
}

struct FolderCommand: Sendable {
    let action: FolderAction
    var destination = WorkspaceFolders.instances.appendingPathComponent(UUID().uuidString.lowercased()).path
    var create = false
    var operationID: String?
    var token: String?
    var journals: WorkspaceJournals?
    var usualRoot: String?
    var discover = false
    var reviewToken: String?
    var fixedSelection: String?
    var recoverySource: String?

    var changesState: Bool { token != nil || action == .reviewDelete }

    var progress: String {
        switch action {
        case .recover: return "Checking the selected folder and saved progress…"
        case .reviewDelete: return create ? "Stopping work and checking what can be deleted…" : "Checking the retained folder…"
        case .cancel: return "Keeping the remaining data…"
        case .retry: return "Checking and finishing the remaining steps…"
        case .delete: return "Checking and deleting the confirmed items…"
        case .clearPasses: return token == nil ? "Checking safety passes…" : "Clearing safety passes…"
        case .keep, .returnTo: return token == nil ? "Checking both folders…" : "Verifying the stop and switching folders…"
        }
    }

    func arguments(selection: FolderSelection, journals: WorkspaceJournals) -> [String] {
        var arguments = ["switch-workspace", destination, "--selection", selection.rawValue,
                         "--pending-sha256", journals.pending, "--forms-sha256", journals.forms]
        if create { arguments.append("--create") }
        if action != .keep && action != .returnTo {
            arguments += ["--action", action.rawValue.replacingOccurrences(of: "_", with: "-")]
        }
        // A preview may name an unfinished operation without knowing its destination.
        if let operationID, action != .recover || !discover { arguments += ["--operation-id", operationID] }
        if let token { arguments += ["--confirm", token] }
        return arguments
    }

    func observe() -> FolderCommand {
        FolderCommand(action: .recover, destination: destination, create: create,
                      operationID: operationID, usualRoot: usualRoot, discover: discover,
                      reviewToken: action == .reviewDelete || action == .delete ? token : reviewToken,
                      recoverySource: recoverySource)
    }

    func decode(_ data: Data, source: String, key: String, selection: FolderSelection,
                journals: WorkspaceJournals) throws -> FolderReport {
        let receipt: FolderReceipt
        do { receipt = try JSONDecoder().decode(FolderReceipt.self, from: data) }
        catch { throw DesktopError.invalid }
        try receipt.validate()
        // After publication a relaunched app resolves the new default. The operation still names the old source.
        let fromPublishedDefault = action == .recover && discover && selection == .usual &&
            receipt.recovery?.published == true && receipt.selected && receipt.destination == source &&
            receipt.destination_key == key && receipt.destination_pending == (journals.pending != "absent") &&
            receipt.destination_inventory.journals == journals
        guard receipt.action == action, receipt.selection == selection,
              (receipt.source == source && receipt.instance_key == key) || fromPublishedDefault,
              recoverySource == nil || (receipt.selected && receipt.recovery?.published == true),
              (receipt.destination == destination && receipt.destination_key == desktopDigest(destination))
                || (action == .recover && discover && receipt.operationID != nil),
              operationID == nil || operationID == receipt.operationID,
              fixedSelection == nil || receipt.selected_root == fixedSelection,
              selection != .explicit || usualRoot == nil || usualRoot == receipt.default_root else {
            throw DesktopError.changed
        }
        let inventory = receipt.source_inventory
        if !changesState && action != .recover {
            guard [.preview, .held].contains(receipt.phase), !receipt.selected,
                  receipt.pending == (journals.pending != "absent"),
                  inventory.journals == journals else { throw DesktopError.changed }
            if create && receipt.phase == .preview &&
                (receipt.actions.keep.available || receipt.actions.review_delete.available) {
                guard !receipt.destination_pending, receipt.destination_inventory.database.state == .empty,
                      receipt.destination_inventory.form_count.map({ $0 == 0 }) != false else { throw DesktopError.changed }
            }
        } else if changesState {
            guard receipt.phase != .preview else { throw DesktopError.invalid }
            switch action {
            case .keep, .returnTo:
                if receipt.phase == .selected || receipt.phase == .complete {
                    guard receipt.selected, receipt.confirmation == token else { throw DesktopError.changed }
                }
            case .reviewDelete:
                guard !receipt.selected, receipt.phase == .deleteReview || receipt.phase == .held || receipt.unfinished,
                      receipt.deletion?.confirmation == nil || receipt.deletion?.confirmation != token else {
                    throw DesktopError.invalid
                }
            case .delete:
                guard create || !receipt.selected, receipt.phase != .complete || receipt.selected == create else {
                    throw DesktopError.changed
                }
                if receipt.phase == .complete {
                    guard let deletion = receipt.deletion, deletion.remaining.total == 0 else { throw DesktopError.invalid }
                }
            case .clearPasses:
                guard !receipt.selected, receipt.phase == .complete || receipt.phase == .held else {
                    throw DesktopError.changed
                }
            case .cancel, .retry, .recover: break
            }
        }
        var reviewed = self
        if fromPublishedDefault {
            reviewed.discover = false
            reviewed.recoverySource = receipt.source
        }
        if let recovery = receipt.recovery {
            if action == .recover && discover {
                reviewed.create = recovery.create
                reviewed.destination = receipt.destination
                reviewed.discover = false
            } else if changesState || action == .recover {
                guard create == recovery.create else { throw DesktopError.changed }
            }
        }
        return FolderReport(command: reviewed, receipt: receipt,
                            journals: fromPublishedDefault ? inventory.journals : journals)
    }
}

struct FolderReport: Sendable {
    let command: FolderCommand
    let receipt: FolderReceipt
    let journals: WorkspaceJournals

    // An independent launch never confirms a switch or inherits its deletion authority.
    var separateFolder: URL? {
        let source = receipt.source_inventory, target = receipt.destination_inventory
        guard command.action == .keep, command.create, !command.changesState,
              receipt.phase == .held, receipt.operationID == nil, !receipt.selected,
              !receipt.actions.keep.available, !receipt.actions.review_delete.available,
              source.database.retained, source.service_state == .offline,
              !source.desired_running, !source.login_enabled,
              target.identity == nil, target.database.state == .empty, target.held_reason == nil,
              target.service_state == .offline, !target.desired_running, !target.login_enabled,
              target.generation == nil, !receipt.destination_pending, target.form_count == 0,
              receipt.destination != receipt.default_root else { return nil }
        let folder = URL(fileURLWithPath: command.destination, isDirectory: true)
        guard let id = UUID(uuidString: folder.lastPathComponent),
              WorkspaceFolders.instances.appendingPathComponent(id.uuidString.lowercased()).path == receipt.destination,
              command.destination == receipt.destination else { return nil }
        return folder
    }

    var reviewBlock: String? {
        if let block = receipt.actions.review_delete.block { return block }
        if let block = receipt.destination_inventory.held_reason { return block }
        if receipt.pending { return "Keep this folder to check the unconfirmed request." }
        return receipt.source_inventory.deletionBlock
    }

    var returnBlock: String? {
        if let block = receipt.actions.return.block { return block }
        if let block = receipt.source_inventory.switchBlock { return block }
        if let block = receipt.destination_inventory.chatStopBlock { return block }
        switch receipt.destination_inventory.database.state {
        case .compatible, .empty: return receipt.destination_inventory.held_reason
        case .incompatible: return "This data requires a compatible version of Argus Prime."
        case .unavailable: return "Argus Prime can’t verify this folder. Check the folder and try again."
        }
    }

    private var deletionTarget: FolderInventory {
        command.create ? receipt.source_inventory : receipt.destination_inventory
    }

    private var deletionPending: Bool {
        command.create ? receipt.pending : receipt.destination_pending
    }

    var deleteBlock: String? {
        if let block = receipt.actions.delete.block { return block }
        if deletionPending { return "Keep this folder to check the unconfirmed request." }
        guard receipt.source_inventory.journals == journals else {
            return "Saved requests or drafts changed. Review both folders again."
        }
        guard let deletion = receipt.deletion, !deletion.complete, deletion.completeListing,
              deletion.targets.total == deletion.remaining.total,
              let confirmation = deletion.confirmation, confirmation != command.reviewToken,
              confirmation != receipt.confirmation,
              !deletion.targets.items.isEmpty, deletion.targets.bytes != nil,
              deletion.targets.items.allSatisfy({ $0.path.map(validPath) == true }) else {
            return "Argus Prime couldn’t verify the complete list and sizes. Keep these items."
        }
        guard command.action == .reviewDelete || (command.action == .recover && !command.discover) else {
            return "Cancel this review and review these items again to verify both folders."
        }
        let inventory = deletionTarget
        if let block = inventory.chatStopBlock { return block }
        guard inventory.service_state == .offline, inventory.database.summary?.unresolved != true else {
            return "Some work may still be running. Verify that it stopped before deleting these items."
        }
        return inventory.deletionBlock
    }

    var retryBlock: String? {
        if let reason = receipt.actions.retry.block { return reason }
        guard let recovery = receipt.recovery, receipt.unfinished, recovery.phase != .deleteReview,
              command.action == .recover || command.changesState else { return "Check the recorded outcome first." }
        if recovery.published && (recovery.restart_pending || recovery.login_pending) {
            let selected = receipt.selected ? receipt.destination_inventory : receipt.source_inventory
            if !selected.database.canOpen { return "Use a compatible version to reopen this folder." }
        }
        if !recovery.published {
            if let block = receipt.source_inventory.switchBlock { return block }
            if let block = receipt.destination_inventory.chatStopBlock { return block }
            guard receipt.destination_inventory.database.canOpen else {
                return "Use a compatible version to open the destination folder."
            }
        }
        if recovery.cleanup_pending {
            if deletionPending { return "Keep this folder to check the unconfirmed request." }
            if let block = deletionTarget.chatStopBlock { return block }
            if deletionTarget.database.retained, let block = deletionTarget.deletionBlock { return block }
            guard recovery.published, let deletion = receipt.deletion, deletion.completeListing,
                  deletion.remaining.bytes != nil, deletion.complete == deletion.remaining.items.isEmpty,
                  deletion.remaining.items.allSatisfy({ $0.path.map(validPath) == true }) else {
                return "The remaining items could not all be verified. Reconnect the backup disk and check again."
            }
        }
        return nil
    }

    func followUp(_ action: FolderAction) -> FolderCommand? {
        let preview = receipt.phase == .preview && !receipt.unfinished
        var next = FolderCommand(action: action, destination: receipt.destination, create: command.create,
                                 token: receipt.confirmation, journals: journals, usualRoot: receipt.default_root)
        switch action {
        case .keep:
            guard preview, command.action == .keep, receipt.actions.keep.available,
                  receipt.source_inventory.switchBlock == nil, receipt.destination_inventory.held_reason == nil else { return nil }
        case .returnTo:
            guard preview, command.action == .returnTo, returnBlock == nil else { return nil }
        case .clearPasses:
            guard preview, command.action == .clearPasses, receipt.actions.clear_passes.available,
                  receipt.source_inventory.database.canOpen, receipt.source_inventory.held_reason == nil else { return nil }
        case .reviewDelete:
            guard preview, command.action == .keep, reviewBlock == nil else { return nil }
        case .delete, .retry, .cancel:
            guard let id = receipt.operationID, command.action == .recover || command.changesState else { return nil }
            next.operationID = id
            next.recoverySource = command.recoverySource
            if action == .delete {
                guard receipt.phase == .deleteReview, deleteBlock == nil, let token = receipt.deletion?.confirmation else { return nil }
                next.token = token
            } else if action == .retry {
                guard receipt.phase != .deleteReview, retryBlock == nil else { return nil }
                if receipt.recovery?.published == true { next.fixedSelection = receipt.selected_root }
            } else {
                guard receipt.unfinished || receipt.phase == .deleteReview else { return nil }
                next.fixedSelection = receipt.selected_root
            }
        case .recover:
            next = command.observe()
            next.destination = receipt.destination
            next.usualRoot = receipt.default_root
            next.operationID = receipt.operationID
            // A regular preview can advertise an operation with a different target.
            if !command.changesState && command.action != .recover {
                next.create = false
                next.discover = true
            }
        }
        return next
    }
}

@MainActor
final class FolderReviewSession: ObservableObject, Identifiable {
    enum Page {
        case working(String)
        case ready(FolderReport)
        case failed(String)
    }

    let id = UUID()
    let status: ServiceStatus
    let pending: SavedMutation?
    let hasOlderJournal: Bool
    let selection: FolderSelection
    let canOpenSession: Bool
    let run: (FolderCommand) -> Void
    let close: (Bool) -> Void
    @Published var page: Page = .working("Checking data folders…")
    @Published var entry: FolderEntry
    var changed = false
    var uncertain = false
    var lastCommand: FolderCommand
    var selectedRoot: String?

    init(entry: FolderEntry, status: ServiceStatus, pending: SavedMutation?, hasOlderJournal: Bool, selection: FolderSelection,
         canOpenSession: Bool, run: @escaping (FolderCommand) -> Void, close: @escaping (Bool) -> Void) {
        self.entry = entry
        self.status = status
        self.pending = pending
        self.hasOlderJournal = hasOlderJournal
        self.selection = selection
        self.canOpenSession = canOpenSession
        self.run = run
        self.close = close
        lastCommand = entry.command
    }

    func choose(_ action: FolderAction) {
        guard case .ready(let report) = page, let command = report.followUp(action) else { return }
        if report.receipt.phase == .preview && command.changesState && !matchesService(report) { return }
        run(command)
    }

    var separateFolder: URL? {
        guard entry == .fresh, !changed, !uncertain, status.offlineWithoutStartRequest,
              case .ready(let report) = page, report.receipt.source == status.data_dir,
              report.receipt.instance_key == status.instance_key, report.receipt.selection == selection else { return nil }
        return report.separateFolder
    }

    func inspect(_ path: String, action: FolderAction) {
        guard case .ready(let report) = page, entry == .folders, !report.receipt.unfinished,
              action == .returnTo || action == .reviewDelete, validPath(path), path != report.receipt.selected_root,
              let folder = report.receipt.known_folders.items.first(where: { $0.path == path }),
              action != .returnTo || folder.state != "incompatible", matchesService(report) else { return }
        entry = .fresh
        run(FolderCommand(action: action, destination: path, journals: report.journals,
                          usualRoot: report.receipt.default_root))
    }

    private func matchesService(_ report: FolderReport) -> Bool {
        let inventory = report.receipt.source_inventory
        guard inventory.service_state == .active else { return true }
        guard status.online, let boot = status.incarnation, !boot.isEmpty, inventory.boot_id == boot,
              inventory.generation == status.generation else {
            page = .failed("The service changed. Close this review and check the connection.")
            return false
        }
        return true
    }

    func checkAgain() {
        switch page {
        case .working: return
        case .failed:
            run(lastCommand.changesState ? lastCommand.observe() : lastCommand)
        case .ready(let report):
            if report.command.changesState || report.receipt.unfinished || report.command.action == .recover {
                choose(.recover)
            } else {
                run(report.command)
            }
        }
    }

    func cancel() {
        switch page {
        case .working: return
        case .ready(let report) where report.receipt.phase == .deleteReview:
            choose(.cancel)
        default: close(false)
        }
    }
}

private func validDigest(_ text: String) -> Bool {
    text.utf8.count == 64 && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
}

private func validPath(_ path: String) -> Bool {
    path.hasPrefix("/") && path.utf8.count <= 4096 && !path.utf8.contains(0)
        && !path.split(separator: "/").contains(where: { $0 == "." || $0 == ".." })
}

struct FolderIdentity: Decodable, Equatable, Sendable {
    let device, inode: UInt64
}

struct FolderListing: Decodable, Sendable {
    struct Item: Decodable, Sendable {
        let kind: String
        @ReceiptField var id: String?
        @ReceiptField var task_id: String?
        @ReceiptField var title: String?
        @ReceiptField var state: String?
        @ReceiptField var path: String?
        @ReceiptField var reason: String?
        @ReceiptField var manifest_sha256: String?
        @ReceiptField var active: Bool?
        @ReceiptField var version: Int?
        @ReceiptField var identity: FolderIdentity?
        @ReceiptField var bytes: UInt64?
    }

    @ReceiptField var total: UInt64?
    let limit: Int
    let truncated: Bool
    let seal: String
    let items: [Item]

    var valid: Bool {
        guard limit == 32, items.count <= limit, items.allSatisfy({
            !$0.kind.isEmpty && $0.kind != "chat" && $0.kind != "conversation"
                && $0.manifest_sha256.map(validDigest) != false
        }) else { return false }
        guard let total else { return true }
        return total >= UInt64(items.count) && truncated == (total > UInt64(items.count))
    }

    var complete: Bool { !truncated && total == UInt64(items.count) && !seal.isEmpty }

    var bytes: UInt64? {
        guard complete else { return nil }
        var size: UInt64 = 0
        for item in items {
            guard let amount = item.bytes, amount <= UInt64.max - size else { return nil }
            size += amount
        }
        return size
    }
}

struct FolderInventory: Decodable, Sendable {
    enum Service: String, Decodable, Sendable { case active, offline, unknown }

    struct Database: Decodable, Sendable {
        enum State: String, Decodable, Sendable { case empty, compatible, incompatible, unavailable }
        let state: State
        @ReceiptField var schema: Int?
        @ReceiptField var identity: FolderIdentity?
        @ReceiptField var committed_wal_bytes: UInt64?
        @ReceiptField var seal: String?
        @ReceiptField var summary: Summary?

        var canOpen: Bool {
            (state == .compatible && schema == 6) || (state == .empty && schema == nil)
        }

        var retained: Bool {
            state == .incompatible && (schema == 1 || schema == 2 || schema == 3 || schema == 4 || schema == 5)
        }
    }

    struct Summary: Decodable, Sendable {
        let revision, projects, tasks, queued_tasks, draft_tasks, active_tasks, active_checks: UInt64
        let active_sessions, active_chats, chats, saved_ideas, unapplied_results, workspaces: UInt64
        let unresolved: Bool
        let items: FolderListing
    }

    @ReceiptField var identity: FolderIdentity?
    @ReceiptField var bytes: UInt64?
    let service_state: Service
    @ReceiptField var boot_id: String?
    @ReceiptField var instance_sha256: String?
    @ReceiptField var generation: String?
    @ReceiptField var revision: UInt64?
    let desired_running, login_enabled: Bool
    @ReceiptField var manifest_sha256: String?
    @ReceiptField var pending_sha256: String?
    @ReceiptField var forms_sha256: String?
    @ReceiptField var form_count: UInt64?
    let database: Database
    let backup_directories, backups: FolderListing
    @ReceiptField var held_reason: String?

    var journals: WorkspaceJournals {
        let pending = pending_sha256 ?? "absent"
        let forms = forms_sha256 ?? "absent"
        let retained = database.retained && (pending != "absent" || forms != "absent")
        return WorkspaceJournals(pending: pending, forms: forms, retainedGeneration: retained ? database.schema : nil)
    }

    func valid(pending: Bool) -> Bool {
        guard backups.valid, backup_directories.valid, database.summary?.items.valid != false,
              database.canOpen || database.retained || (database.state == .unavailable && database.schema == nil),
              instance_sha256.map(validDigest) != false, manifest_sha256.map(validDigest) != false,
              [pending_sha256, forms_sha256].compactMap({ $0 }).allSatisfy({ $0 == "absent" || validDigest($0) }),
              (journals.pending != "absent") == pending else { return false }
        if let summary = database.summary {
            guard database.state == .compatible || database.state == .empty, summary.active_tasks <= summary.tasks,
                  summary.draft_tasks <= summary.tasks, summary.queued_tasks <= summary.tasks,
                  summary.active_chats <= summary.chats,
                  database.state != .empty || (summary.chats == 0 && summary.saved_ideas == 0) else { return false }
        }
        return true
    }

    var chatStopBlock: String? {
        guard let summary = database.summary, summary.active_chats > 0 else { return nil }
        return "Some chats may still be running. Verify that they stopped before switching or deleting this folder."
    }

    var switchBlock: String? {
        if let held_reason { return held_reason }
        if service_state == .unknown { return "Check the service status before switching folders." }
        if service_state == .offline, let block = chatStopBlock { return block }
        if database.canOpen { return nil }
        // The helper independently checks shutdown ownership. An old database is never opened here.
        guard database.retained, service_state == .offline, !desired_running,
              generation == nil || manifest_sha256 != nil else {
            return "Use a compatible version to verify the stopped folder before switching."
        }
        return nil
    }

    var deletionBlock: String? {
        if service_state == .offline, let block = chatStopBlock { return block }
        guard held_reason == nil, identity != nil, bytes != nil, service_state != .unknown, form_count != nil,
              backups.complete, backup_directories.complete else {
            return "Argus Prime can’t verify every folder, draft and backup. Keep this data."
        }
        switch database.state {
        case .compatible:
            guard database.summary?.items.complete == true else {
                return "The work inventory is incomplete. Deletion is unavailable."
            }
        case .incompatible:
            // The helper verifies the ownership record. An installation manifest alone cannot authorize deletion.
            guard switchBlock == nil, journals.pending == "absent",
                  database.identity != nil, database.committed_wal_bytes != nil,
                  database.seal.map(validDigest) == true else {
                return "Use a compatible version to verify this folder before deletion."
            }
        case .unavailable: return "Argus Prime can’t read the database. Keep this folder."
        case .empty: break
        }
        return nil
    }
}

struct FolderReceipt: Decodable, Sendable {
    struct Permission: Decodable, Sendable {
        let available: Bool
        @ReceiptField var reason: String?

        var block: String? {
            available ? nil : reason ?? "The service can’t verify this action. Check recovery before continuing."
        }
    }

    struct Actions: Decodable, Sendable {
        let keep, `return`, review_delete, delete, retry, clear_passes: Permission
    }

    struct Recovery: Decodable, Sendable {
        let operation_id: String
        let phase: FolderPhase
        let published, create, restart_pending, login_pending, cleanup_pending: Bool
        @ReceiptField var login_before: Bool?
        @ReceiptField var reason: String?
    }

    struct Deletion: Decodable, Sendable {
        @ReceiptField var confirmation: String?
        let targets, excluded, remaining: FolderListing
        let complete: Bool

        var completeListing: Bool { targets.complete && excluded.complete && remaining.complete }
    }

    let version: Int
    let action: FolderAction
    let selection: FolderSelection
    let phase: FolderPhase
    @ReceiptField var operation_id: String?
    let instance_key, destination_key, confirmation, source, destination, default_root, selected_root: String
    let selected, pending, destination_pending: Bool
    let source_inventory, destination_inventory: FolderInventory
    let known_folders: FolderListing
    let warnings, retained, exclusions: [String]
    let actions: Actions
    @ReceiptField var recovery: Recovery?
    @ReceiptField var deletion: Deletion?

    var operationID: String? { recovery?.operation_id ?? operation_id }
    var unfinished: Bool {
        if let recovery {
            return (recovery.phase != .complete && recovery.phase != .selected)
                || recovery.restart_pending || recovery.login_pending || recovery.cleanup_pending
        }
        return operation_id != nil && phase != .complete && phase != .selected
    }

    fileprivate func validate() throws {
        guard version == 1, validDigest(confirmation), [source, destination, selected_root, default_root].allSatisfy(validPath),
              source != destination, instance_key == desktopDigest(source), destination_key == desktopDigest(destination),
              selected_root == source || selected_root == destination,
              selection != .usual || selected_root == default_root,
              selected == (selected_root == destination),
              !selected || destination_inventory.database.canOpen,
              known_folders.valid, known_folders.items.allSatisfy({ $0.path.map(validPath) != false }),
              source_inventory.valid(pending: pending),
              destination_inventory.valid(pending: destination_pending) else { throw DesktopError.invalid }
        if let operationID, UUID(uuidString: operationID) == nil { throw DesktopError.invalid }
        if let recovery {
            guard operation_id == nil || recovery.operation_id == operation_id,
                  recovery.published || !selected else { throw DesktopError.changed }
        }
        switch phase {
        case .preview, .draining, .stopped, .deleteReview:
            guard !selected else { throw DesktopError.changed }
        case .selected:
            guard selected else { throw DesktopError.changed }
        case .published, .restarting, .restoringLogin, .cleaning:
            guard recovery?.published == true else { throw DesktopError.changed }
        case .partial:
            guard recovery != nil else { throw DesktopError.invalid }
        case .held, .complete: break
        }
        if let deletion {
            guard deletion.targets.valid, deletion.remaining.valid, deletion.excluded.valid,
                  deletion.confirmation.map(validDigest) != false else { throw DesktopError.invalid }
        }
        if phase == .deleteReview {
            guard action == .reviewDelete || action == .recover,
                  let deletion, operationID != nil, !selected, let recovery,
                  recovery.published != recovery.create, !deletion.complete,
                  !actions.delete.available || deletion.confirmation != nil else { throw DesktopError.invalid }
        }
    }
}
