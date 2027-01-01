import AppKit
import SwiftUI

private func folderSize(_ value: UInt64?) -> String {
    guard let value else { return "Size unknown" }
    guard let bytes = Int64(exactly: value) else { return "\(value) bytes" }
    return ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
}

@MainActor
struct StartFreshReview: View {
    @ObservedObject var session: FolderReviewSession

    var body: some View {
        Group {
            switch session.page {
            case .working(let message):
                ProgressView(message).frame(maxWidth: .infinity, maxHeight: .infinity)
            case .failed(let message):
                failure(message)
            case .ready(let report):
                review(report)
            }
        }
        .padding(22).frame(width: 668, height: 494)
        .onExitCommand { session.cancel() }
    }

    @ViewBuilder private func review(_ report: FolderReport) -> some View {
        let receipt = report.receipt
        if receipt.phase == .deleteReview, let deletion = receipt.deletion {
            DeleteFolderReview(session: session, report: report, deletion: deletion)
        } else if receipt.unfinished || report.command.changesState || report.command.action == .recover {
            FolderOutcome(session: session, report: report)
        } else if session.entry == .folders {
            RetainedFolders(session: session, report: report)
        } else if let folder = session.separateFolder {
            SeparateFolderPreview(session: session, receipt: receipt, folder: folder)
        } else {
            FolderPreview(session: session, report: report)
        }
    }

    private func failure(_ message: String) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            Text(session.uncertain ? "We couldn’t verify the selected folder" : "We couldn’t verify the folders")
                .font(.title.bold()).accessibilityAddTraits(.isHeader)
            Text(session.uncertain
                 ? "The change may have taken effect. Check again before doing anything else. Argus Prime won’t repeat your request."
                 : "Check that the folders are available. Close this review and refresh if the service or drafts changed.")
            Text(verbatim: message).foregroundColor(.secondary).textSelection(.enabled)
            Spacer()
            Divider()
            HStack {
                CopyReviewText(title: "Copy recovery details", text: session.supportDetails)
                Spacer()
                Button("Close") { session.cancel() }.keyboardShortcut(.cancelAction)
                Button("Check again") { session.checkAgain() }.desktopAction(.primary)
            }
        }
    }
}

private extension FolderReviewSession {
    var supportDetails: String {
        var lines = ["Argus Prime · Data folder recovery", "Workspace " + String(status.instance_key.prefix(12)),
                     "Service " + status.label, "Selection " + selection.rawValue]
        if case .ready(let report) = page {
            lines.append("Step " + report.receipt.phase.rawValue)
            if let id = report.receipt.operationID { lines.append("Operation " + id) }
            lines.append("Database " + report.receipt.source_inventory.database.state.rawValue)
        }
        if uncertain { lines.append("Confirmation not received") }
        return lines.joined(separator: "\n")
    }
}

private struct ReviewBand: View {
    @Environment(\.studio) private var studio
    let message: String
    var warning = false

    var body: some View {
        Text(verbatim: message).font(.body.weight(.medium))
            .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
            .padding(12).background(warning ? studio.colors.warningFill : studio.colors.soft,
                                    in: RoundedRectangle(cornerRadius: 10))
    }
}

private struct FolderRow: View {
    let label: String
    let path: String
    let inventory: FolderInventory

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(verbatim: label).font(.headline)
                Spacer()
                Text(verbatim: folderSize(inventory.bytes)).foregroundColor(.secondary)
            }
            Text(verbatim: path).font(.callout).textSelection(.enabled)
            Text(verbatim: inventory.description).font(.callout).foregroundColor(.secondary)
            if let reason = inventory.held_reason { Text(verbatim: reason).foregroundColor(.orange) }
        }.accessibilityElement(children: .combine)
    }
}

private extension FolderInventory {
    var description: String {
        let state: String
        switch database.state {
        case .empty: state = "Empty"
        case .compatible: state = "Compatible data"
        case .incompatible: state = "Requires a compatible app"
        case .unavailable: state = "Database unavailable"
        }
        let service: String
        switch service_state {
        case .active: service = "Service running"
        case .offline: service = "Service offline"
        case .unknown: service = "Service status unknown"
        }
        return "\(state) · \(service) · Start at login is \(login_enabled ? "on" : "off")"
    }

    func impact(pending: Bool) -> String {
        var lines: [String] = []
        if let work = database.summary {
            lines.append("\(work.active_tasks) active tasks · \(work.active_checks) active checks · \(work.active_sessions) sessions")
            lines.append("Open or unverified chats \(work.active_chats) · All chats (including closed) \(work.chats)")
            lines.append("Saved ideas \(work.saved_ideas) · Draft tasks \(work.draft_tasks) · Queued \(work.queued_tasks)")
            lines.append("Accepted results without a confirmed merge · \(work.unapplied_results)")
            if work.unresolved { lines.append("Some work still needs verification.") }
        } else {
            lines.append("Counts are unknown for saved ideas, tasks, checks, sessions, chats and accepted results without a confirmed merge.")
        }
        let drafts = form_count.map { "\($0) unsent drafts on this Mac" } ?? "Unsent drafts on this Mac unknown"
        lines.append(drafts + (pending ? " · 1 unconfirmed request" : " · No unconfirmed request"))
        return lines.joined(separator: "\n")
    }
}

private struct InventoryListing: View {
    let title: String
    let listing: FolderListing
    var sizes = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            let total = listing.total.map { String($0) } ?? "Unknown"
            Text(verbatim: "\(title) · \(total)").font(.headline).accessibilityAddTraits(.isHeader)
            if listing.truncated || listing.total == nil {
                Text("Showing \(listing.items.count) items. The full list is unavailable.").foregroundColor(.orange)
            }
            ForEach(listing.items.indices, id: \.self) { index in
                item(listing.items[index])
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func item(_ item: FolderListing.Item) -> some View {
        let type = desktopWords(item.kind)
        let name = item.title ?? type
        return VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline) {
                Text(verbatim: name).fontWeight(.medium)
                Spacer()
                if sizes || item.bytes != nil { Text(verbatim: folderSize(item.bytes)) }
            }
            let facts = [name == type ? nil : type, item.state.map(desktopWords), item.active == true ? "Active" : nil]
                .compactMap { $0 }.joined(separator: " · ")
            if !facts.isEmpty { Text(verbatim: facts) }
            if let path = item.path { Text(verbatim: path).textSelection(.enabled) }
            if let reason = item.reason { Text(verbatim: reason).foregroundColor(.secondary) }
        }.font(.callout).accessibilityElement(children: .combine)
    }
}

private struct WorkInventory: View {
    let inventory: FolderInventory

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let work = inventory.database.summary {
                Text("\(work.projects) projects · \(work.tasks) tasks · \(work.workspaces) workspaces")
                InventoryListing(title: "Work and results", listing: work.items)
            } else if inventory.database.state != .empty {
                Text("The work inventory is unavailable. Open this folder with a compatible version to inspect it.")
                    .foregroundColor(.secondary)
            }
            InventoryListing(title: "Known backup locations", listing: inventory.backup_directories)
            InventoryListing(title: "Known backups", listing: inventory.backups, sizes: true)
            Text("Other backups may still contain old chat text.").font(.callout).foregroundColor(.secondary)
        }
    }
}

private struct FolderNotes: View {
    let receipt: FolderReceipt

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            if receipt.selection == .explicit {
                Text("You opened a specific folder. This change leaves the usual folder unchanged.")
                Text(verbatim: receipt.default_root).font(.callout).textSelection(.enabled)
            }
            if !receipt.warnings.isEmpty {
                Text(verbatim: receipt.warnings.joined(separator: "\n")).foregroundColor(.orange)
            }
            if !receipt.retained.isEmpty || !receipt.exclusions.isEmpty {
                Text("Kept").font(.headline)
                Text(verbatim: (receipt.retained + receipt.exclusions).joined(separator: "\n"))
                    .font(.callout).textSelection(.enabled)
            }
        }
    }
}

@MainActor
private struct FolderPreview: View {
    let session: FolderReviewSession
    let report: FolderReport
    @State private var deleting = false

    private var receipt: FolderReceipt { report.receipt }
    private var returning: Bool { report.command.action == .returnTo }
    private var passes: Bool { report.command.action == .clearPasses }
    private var action: FolderAction { deleting ? .reviewDelete : report.command.action }
    private var block: String? {
        let reason: String?
        if passes { reason = receipt.actions.clear_passes.block }
        else if returning { reason = report.returnBlock }
        else { reason = deleting ? report.reviewBlock : (receipt.actions.keep.block ?? receipt.source_inventory.switchBlock) }
        guard reason == nil && receipt.phase == .held else { return reason }
        return receipt.source_inventory.held_reason ?? receipt.destination_inventory.held_reason
            ?? receipt.warnings.first ?? "Argus Prime couldn’t verify the folders. Check recovery before continuing."
    }

    private var heading: String {
        if passes { return "Clear all safety passes?" }
        if returning { return "Return to this folder?" }
        if receipt.source_inventory.database.state == .incompatible { return "This version can’t open your data" }
        return "Start fresh?"
    }

    private var button: String {
        if passes { return "Clear all passes" }
        if returning { return "Return to folder" }
        return deleting ? "Stop and review deletion" : "Start fresh"
    }

    private var explanation: String {
        if passes { return "Argus Prime will remove safety passes. You’ll need to check the affected agents again. Signed withdrawals stay in effect." }
        if returning { return "Argus Prime will stop current work. Restarting the other folder may resume approved work and use provider credits." }
        if deleting { return "Argus Prime will stop work for review. Your current folder stays selected until you confirm deletion." }
        return "Open an empty data folder. Argus Prime will stop active work before switching."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(verbatim: heading).font(.title.bold()).accessibilityAddTraits(.isHeader)
            ScrollView {
                VStack(alignment: .leading, spacing: 13) {
                    ReviewBand(message: explanation, warning: returning || deleting || passes)
                    if let block { Label(block, systemImage: "info.circle").foregroundColor(.orange) }
                    if !passes { switchDetails }
                    FolderRow(label: receipt.selection == .explicit ? "Current folder · Opened explicitly" : "Current folder · Default",
                              path: receipt.source, inventory: receipt.source_inventory)
                    if !passes {
                        FolderRow(label: returning ? "Return to" : "New folder",
                                  path: receipt.destination, inventory: receipt.destination_inventory)
                        if returning {
                            Text(verbatim: receipt.destination_inventory.impact(pending: receipt.destination_pending))
                            WorkInventory(inventory: receipt.destination_inventory)
                        }
                    }
                    FolderNotes(receipt: receipt)
                    if !passes { WorkInventory(inventory: receipt.source_inventory) }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.trailing, 8)
            }
            Divider()
            controls
        }
    }

    @ViewBuilder private var switchDetails: some View {
        Text(verbatim: receipt.source_inventory.impact(pending: receipt.pending)).fontWeight(.medium)
        Text("Argus Prime must verify that open chat CLIs have stopped before switching. Unsent input can be lost. Chats won’t reopen automatically.")
        if receipt.source_inventory.database.state == .incompatible {
            Text("This version can’t open the old tasks or drafts. Starting fresh won’t migrate them. Use a compatible app to review the old folder.")
        }
        if receipt.pending || receipt.destination_pending {
            Text("Argus Prime won’t resend a saved request. Keep its folder and check the outcome with a compatible app.")
                .foregroundColor(.orange)
        }
        if returning {
            Text("Both folders keep their data, including saved ideas, drafts, requests, saved recordings and any old chat text.")
        } else {
            Picker("What happens to the old data?", selection: Binding(get: { deleting }, set: { choice in
                if !choice || report.reviewBlock == nil { deleting = choice }
            })) {
                choice("Keep old data", "Saved recordings and old chat text stay in this folder. Return with a compatible version.").tag(false)
                choice("Delete old data", "This can remove saved ideas and recordings. Review each item and confirm again before deletion.")
                    .tag(true).disabled(report.reviewBlock != nil)
            }.pickerStyle(.radioGroup).labelsHidden()
            if let reason = report.reviewBlock {
                Text(verbatim: "Deletion unavailable. " + reason).font(.callout).foregroundColor(.secondary)
            }
            Text("Your teams, appearance, icon and Start at login preference stay. Only verified Mac-wide passes can carry over. Project approvals don’t carry over.")
                .font(.callout).foregroundColor(.secondary)
        }
    }

    private func choice(_ title: String, _ detail: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(verbatim: title).font(.headline)
            Text(verbatim: detail).font(.callout).foregroundColor(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }.padding(.vertical, 3).accessibilityElement(children: .combine)
    }

    private var controls: some View {
        HStack {
            if block != nil || receipt.source_inventory.database.state == .incompatible {
                CopyReviewText(title: "Copy recovery details", text: session.supportDetails)
            }
            Spacer()
            Button("Cancel") { session.cancel() }.keyboardShortcut(.cancelAction).desktopAction(.navigation)
            if block != nil {
                Button("Check again") { session.checkAgain() }
            }
            Group {
                if passes {
                    Button(button) { session.choose(action) }.desktopAction(.destructive)
                        .background(CancelDeletionOnReturn { session.cancel() })
                } else {
                    Button(button) { session.choose(action) }
                        .buttonStyle(.borderedProminent).controlSize(.large)
                        .tint(Color(red: 0.22, green: 0.29, blue: 0.36))
                }
            }.disabled(block != nil || report.followUp(action) == nil)
        }
    }
}

@MainActor
private struct SeparateFolderPreview: View {
    @EnvironmentObject private var preferences: MacPreferences
    let session: FolderReviewSession
    let receipt: FolderReceipt
    let folder: URL
    @State private var error = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Start fresh in a separate window").font(.title.bold()).accessibilityAddTraits(.isHeader)
            ReviewBand(message: "Argus Prime can’t verify that the old service stopped. Switching or deleting this folder is blocked.", warning: true)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text("Open an empty workspace and choose Set up and start there. Your usual folder stays selected. This leaves any old work running and keeps all old data, including chat text.")
                    FolderRow(label: "New window", path: folder.path, inventory: receipt.destination_inventory)
                    Button("Reopen a separate folder…") { reopen() }
                    Divider()
                    FolderRow(label: "Kept folder", path: receipt.source, inventory: receipt.source_inventory)
                    Text(verbatim: receipt.source_inventory.impact(pending: receipt.pending))
                    if receipt.pending { Text("Check the saved request with a compatible version before sending it again.") }
                    WorkInventory(inventory: receipt.source_inventory)
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.trailing, 8)
            }
            if !error.isEmpty { Text(verbatim: error).foregroundColor(.orange) }
            Divider()
            HStack {
                CopyReviewText(title: "Copy recovery details", text: session.supportDetails)
                Spacer()
                Button("Cancel") { session.cancel() }.keyboardShortcut(.cancelAction)
                Button("Check again") { session.checkAgain() }
                Button("Open separate window") { open(folder, new: true) }.desktopAction(.primary)
            }
        }
    }

    private func reopen() {
        let panel = NSOpenPanel()
        panel.directoryURL = WorkspaceFolders.instances
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = false
        panel.resolvesAliases = false
        panel.prompt = "Open separately"
        panel.message = "Choose a previously opened workspace in Instances. Starting its service can resume approved work and use provider credits."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        open(url, new: false)
    }

    private func open(_ url: URL, new: Bool) {
        guard session.separateFolder == folder, url.deletingLastPathComponent().path == WorkspaceFolders.instances.path,
              url.path != receipt.source, url.path != receipt.default_root,
              new ? url == folder : preferences.store.string(forKey: "root." + desktopDigest(url.path)) == url.path else {
            error = "Choose a different Argus Prime workspace you previously opened in Instances."
            return
        }
        let preview = session.page
        session.page = .working("Opening a separate Argus Prime window…")
        Task {
            let ready = await Task.detached {
                guard url.resolvingSymlinksInPath().path == url.path else { return false }
                if new { return mkdir(url.path, 0o700) == 0 }
                var info = stat()
                return lstat(url.path, &info) == 0 && info.st_mode & S_IFMT == S_IFDIR &&
                    info.st_uid == getuid() && info.st_mode & 0o077 == 0
            }.value
            guard ready else {
                session.lastCommand = FolderEntry.fresh.command
                session.page = .failed("Argus Prime couldn’t verify this separate folder. Check its location and permissions.")
                return
            }
            let config = NSWorkspace.OpenConfiguration()
            config.createsNewApplicationInstance = true
            config.arguments = ["--data-dir", url.path]
            do {
                _ = try await NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: config)
                session.page = preview
                session.close(false)
            } catch {
                session.lastCommand = FolderEntry.fresh.command
                session.page = .failed("Argus Prime couldn’t open the separate window. Your usual folder is unchanged.")
            }
        }
    }
}

@MainActor
private struct RetainedFolders: View {
    let session: FolderReviewSession
    let report: FolderReport
    private var receipt: FolderReceipt { report.receipt }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Data folders").font(.title.bold()).accessibilityAddTraits(.isHeader)
            Text("This window uses one folder at a time. Return with a compatible app to see its tasks and drafts. Kept folders may contain old chat text.")
            ScrollView {
                VStack(alignment: .leading, spacing: 15) {
                    FolderRow(label: "Active", path: receipt.selected_root, inventory: receipt.source_inventory)
                    Text(verbatim: receipt.source_inventory.impact(pending: receipt.pending))
                    let folders = receipt.known_folders
                    if folders.total == nil || folders.truncated {
                        Text("The list is incomplete. Showing \(folders.items.count) of \(folders.total.map { String($0) } ?? "an unknown number of") known folders.")
                    }
                    ForEach(folders.items.indices, id: \.self) { index in
                        let folder = folders.items[index]
                        if let path = folder.path, path != receipt.selected_root {
                            Divider()
                            retained(folder, path: path)
                        }
                    }
                    FolderNotes(receipt: receipt)
                }.padding(.trailing, 8)
            }
            Divider()
            HStack {
                Button("Check again") { session.checkAgain() }
                Spacer()
                Button("Done") { session.cancel() }.keyboardShortcut(.cancelAction)
                Button("Start fresh…") { session.entry = .fresh }.desktopAction(.primary)
            }
        }
    }

    private func retained(_ item: FolderListing.Item, path: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(verbatim: item.title ?? URL(fileURLWithPath: path).lastPathComponent).font(.headline)
                Spacer()
                Text(verbatim: folderSize(item.bytes))
            }
            Text(verbatim: path).font(.callout).textSelection(.enabled)
            if item.state == "incompatible" {
                Text("Return requires a compatible version of Argus Prime. Old chat text may remain here.")
            } else {
                Text(verbatim: item.state.map(desktopWords) ?? "Compatibility unknown · Review the folder to check it.")
            }
            if let reason = item.reason { Text(verbatim: reason).foregroundColor(.secondary) }
            HStack {
                Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)]) }
                Spacer()
                Button("Review old data…") { session.inspect(path, action: .reviewDelete) }
                Button("Return…") { session.inspect(path, action: .returnTo) }
                    .disabled(item.state == "incompatible")
            }
        }.accessibilityElement(children: .contain)
    }
}

@MainActor
private struct DeleteFolderReview: View {
    let session: FolderReviewSession
    let report: FolderReport
    let deletion: FolderReceipt.Deletion
    private var receipt: FolderReceipt { report.receipt }

    private var button: String {
        let count = deletion.targets.items.count
        return "Delete \(count) \(count == 1 ? "item" : "items")" + (report.command.create ? " and start fresh" : "")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Permanently delete these items?").font(.title.bold()).accessibilityAddTraits(.isHeader)
            ScrollView {
                VStack(alignment: .leading, spacing: 13) {
                    ReviewBand(message: report.command.create
                        ? "Argus Prime will switch folders before deleting these items. Cancel keeps the current folder selected. Stopped work may stay stopped."
                        : "Your active folder stays selected. Argus Prime can’t restore deleted items.", warning: true)
                    FolderRow(label: "Active folder", path: receipt.selected_root, inventory: receipt.source_inventory)
                    if report.command.create {
                        Text(verbatim: "New folder\n" + receipt.destination).textSelection(.enabled)
                    } else {
                        FolderRow(label: "Retained folder", path: receipt.destination, inventory: receipt.destination_inventory)
                    }
                    Text(verbatim: report.command.create
                         ? receipt.source_inventory.impact(pending: receipt.pending)
                         : receipt.destination_inventory.impact(pending: receipt.destination_pending))
                    Text("This can remove saved ideas, draft tasks, unsent local drafts, accepted results without a confirmed merge, chat recordings, old chat text and task worktree registrations. Deleting a saved request cannot undo work already sent.")
                    if let block = report.deleteBlock { Text(verbatim: block).foregroundColor(.orange) }
                    InventoryListing(title: "Selected for deletion", listing: deletion.targets, sizes: true)
                    Group {
                        Divider()
                        Text("Original project files, commits, CLI sign-ins and history, saved teams, appearance and icon stay. Backups elsewhere may contain old chat text.")
                        InventoryListing(title: "Kept items", listing: deletion.excluded, sizes: true)
                        FolderNotes(receipt: receipt)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.trailing, 8)
            }
            Text(verbatim: "\(folderSize(deletion.targets.bytes)) selected. Pressing Return cancels.")
                .font(.callout).foregroundColor(.secondary)
            Divider()
            HStack {
                Spacer()
                Button("Cancel") { session.cancel() }.keyboardShortcut(.defaultAction)
                Button(button) { session.choose(.delete) }.desktopAction(.destructive)
                    .disabled(report.deleteBlock != nil)
            }
        }
        .background(CancelDeletionOnReturn { session.cancel() })
    }
}

// Return must cancel even when keyboard navigation has focused the destructive button.
private struct CancelDeletionOnReturn: NSViewRepresentable {
    let cancel: () -> Void

    final class Anchor: NSView {
        var monitor: Any?
    }

    func makeNSView(context: Context) -> Anchor {
        let anchor = Anchor()
        anchor.monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak anchor] event in
            guard let window = anchor?.window, event.window === window,
                  event.keyCode == 36 || event.keyCode == 76 else { return event }
            if !event.isARepeat { cancel() }
            return nil
        }
        return anchor
    }

    func updateNSView(_ view: Anchor, context: Context) {}

    static func dismantleNSView(_ view: Anchor, coordinator: ()) {
        if let monitor = view.monitor { NSEvent.removeMonitor(monitor) }
        view.monitor = nil
    }
}

@MainActor
private struct FolderOutcome: View {
    let session: FolderReviewSession
    let report: FolderReport
    private var receipt: FolderReceipt { report.receipt }
    private var recovery: FolderReceipt.Recovery? { receipt.recovery }
    private var cleanup: Bool { recovery?.cleanup_pending == true }
    private var held: Bool { receipt.phase == .held || (receipt.unfinished && recovery?.published != true) }
    private var stopUnconfirmed: Bool {
        guard held, recovery?.published != true else { return false }
        switch report.command.action {
        case .clearPasses, .delete, .cancel: return false
        case .reviewDelete: return report.command.create
        default: return true
        }
    }
    private var selected: FolderInventory { receipt.selected ? receipt.destination_inventory : receipt.source_inventory }
    private var retainedReview: Bool { report.command.action == .reviewDelete && !report.command.create }

    private var heading: String {
        if cleanup { return "Some items still need cleanup" }
        if stopUnconfirmed { return "We couldn’t confirm a stop" }
        if held { return "The change is on hold" }
        if receipt.unfinished { return "The folder change needs attention" }
        if receipt.action == .clearPasses { return "Safety passes cleared" }
        if receipt.action == .cancel { return "Remaining data kept" }
        if receipt.action == .delete { return "Deletion finished" }
        return "Selected data folder"
    }

    private var result: String {
        if session.uncertain {
            return "The original reply was missing or couldn’t be verified. This is the recorded selection. Argus Prime didn’t repeat the action."
        }
        if cleanup { return "The selection is saved. Check the remaining items or keep them. No second reset is needed." }
        if stopUnconfirmed { return "Check the session before continuing. If needed, use a compatible app to finish stopping work." }
        if held { return "Check the folder and the service status before continuing." }
        if receipt.action == .cancel { return "Argus Prime won’t remove more items. Stopped work may stay stopped." }
        if receipt.action == .clearPasses { return "Signed withdrawals remain in effect. Check your agents again before using them." }
        if receipt.action == .recover && !receipt.unfinished { return "Check the selected folder before continuing. No work was sent again." }
        return "Argus Prime will refresh this folder when you close the review. Kept folders may contain old chat text."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(verbatim: heading).font(.title.bold()).accessibilityAddTraits(.isHeader)
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    ReviewBand(message: result, warning: held || receipt.unfinished || session.uncertain)
                    FolderRow(label: "Selected folder", path: receipt.selected_root, inventory: selected)
                    if let recovery { progress(recovery) }
                    if retainedReview {
                        FolderRow(label: "Retained folder", path: receipt.destination, inventory: receipt.destination_inventory)
                        if let reason = receipt.actions.review_delete.block {
                            Text(verbatim: reason).foregroundColor(.orange)
                        }
                    } else if !receipt.selected && receipt.action != .clearPasses {
                        Text(verbatim: receipt.source_inventory.impact(pending: receipt.pending))
                    }
                    if receipt.selected {
                        FolderRow(label: "Previous folder", path: receipt.source, inventory: receipt.source_inventory)
                    }
                    if let deletion = receipt.deletion {
                        InventoryListing(title: "Remaining", listing: deletion.remaining, sizes: true)
                        InventoryListing(title: "Kept items", listing: deletion.excluded, sizes: true)
                    }
                    if receipt.unfinished, let reason = report.retryBlock { Text(verbatim: reason).foregroundColor(.orange) }
                    FolderNotes(receipt: receipt)
                    if held { WorkInventory(inventory: retainedReview ? receipt.destination_inventory : receipt.source_inventory) }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(.trailing, 8)
            }
            Divider()
            actions
        }
        .background(Group {
            if cleanup { CancelDeletionOnReturn { session.close(false) } }
        })
    }

    private func progress(_ saved: FolderReceipt.Recovery) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if let reason = saved.reason { Text(verbatim: reason).fontWeight(.medium) }
            Text(verbatim: "Last recorded step · " + desktopWords(saved.phase.rawValue))
            if saved.restart_pending { Text("The service still needs to restart. Approved work may resume and use credits.") }
            if saved.login_pending { Text("Start at login still needs to be restored.") }
            if let login = saved.login_before { Text("Start at login was \(login ? "on" : "off") before the change.") }
            if saved.cleanup_pending {
                Text("Reconnect any missing backup disks. Check again before finishing deletion.")
                if let deletion = receipt.deletion, let total = deletion.targets.total,
                   let remaining = deletion.remaining.total, total >= remaining {
                    Text("\(total - remaining) of \(total) items removed · \(folderSize(deletion.remaining.bytes)) remaining")
                }
            }
        }
    }

    private var actions: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                CopyReviewText(title: "Copy recovery details", text: session.supportDetails)
                if stopUnconfirmed && session.canOpenSession && selected.service_state == .active {
                    Button("Open session") { session.close(true) }
                }
                Spacer()
                Button("Close") { session.cancel() }.keyboardShortcut(.cancelAction)
                if held || receipt.unfinished || session.uncertain {
                    Button(stopUnconfirmed ? "Verify stop" : "Check again") { session.checkAgain() }
                }
            }
            if receipt.unfinished && report.followUp(.cancel) != nil {
                HStack {
                    Spacer()
                    Button(cleanup ? "Keep remaining items" : "Cancel remaining steps") { session.choose(.cancel) }
                    Button(cleanup ? "Finish deletion" : "Finish remaining steps") { session.choose(.retry) }
                        .desktopAction(cleanup ? .destructive : .primary).disabled(report.retryBlock != nil)
                }
            }
        }
    }
}
