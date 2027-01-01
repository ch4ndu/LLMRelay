import AppKit
import Foundation
import SwiftUI
import UserNotifications
import Combine
import Darwin

private struct InstanceIdentity: Decodable {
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

    // Resolve remains authoritative. A change to the usual selector must
    // interrupt reads of the old folder, never retarget an open workspace.
    func checkUsualFolder() throws {
        let instances = WorkspaceFolders.instances
        let fd = Darwin.open(instances.appendingPathComponent("current").path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        let name: String
        if fd < 0 {
            guard errno == ENOENT else { throw WorkspaceProblem.usualFolderChanged }
            name = "Default"
        } else {
            defer { Darwin.close(fd) }
            var info = stat()
            var bytes = [UInt8](repeating: 0, count: 37)
            guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid(),
                  info.st_mode & 0o077 == 0, info.st_size == 36, Darwin.read(fd, &bytes, 37) == 36,
                  let id = UUID(uuidString: String(decoding: bytes.prefix(36), as: UTF8.self)) else {
                throw WorkspaceProblem.usualFolderChanged
            }
            name = id.uuidString.lowercased()
            var directory = stat()
            guard lstat(instances.appendingPathComponent(name).path, &directory) == 0,
                  directory.st_mode & S_IFMT == S_IFDIR, directory.st_uid == geteuid(),
                  directory.st_mode & 0o077 == 0 else { throw WorkspaceProblem.usualFolderChanged }
        }
        let path = instances.appendingPathComponent(name).resolvingSymlinksInPath().path
        guard data_dir.utf8.elementsEqual(path.utf8) else { throw WorkspaceProblem.usualFolderChanged }
    }
}
private enum MenuError: LocalizedError {
    case message(String, loginRecovery: Bool = false)
    var errorDescription: String? { if case .message(let text, _) = self { return text }; return nil }
}

private final class CommandRunner: Sendable {
    private let queue = DispatchQueue(label: "com.agentpane.menu.commands")
    private let desktopQueue = OperationQueue()
    private let executable: URL
    init() throws {
        let url = BundledCLI.url
        let values = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
        guard values.isRegularFile == true, values.isSymbolicLink != true else {
            throw MenuError.message("Argus Prime can’t safely open its bundled service. Reinstall the app.")
        }
        executable = url
        desktopQueue.maxConcurrentOperationCount = 3
    }

    func resolve(root: String, expectedInstanceKey: String?,
                 completion: @escaping @MainActor @Sendable (Result<InstanceIdentity, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            let data = try self.invoke(root: root, expectedInstanceKey: expectedInstanceKey, arguments: ["resolve"])
            return try JSONDecoder().decode(InstanceIdentity.self, from: data)
        }, completion: completion)
    }

    func run<Value: Sendable>(_ identity: InstanceIdentity, selection: FolderSelection, arguments: [String],
                              decode: @escaping @Sendable (Data) throws -> Value,
                              completion: @escaping @MainActor @Sendable (Result<Value, Error>) -> Void) {
        schedule(duringShutdown: arguments == ["quit"], operation: {
            try decode(self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key,
                                   arguments: arguments, usualFolder: selection == .usual ? identity : nil))
        }, completion: completion)
    }

    func backgroundControl(_ identity: InstanceIdentity) -> BackgroundControl {
        BackgroundControl(root: identity.data_dir, instanceKey: identity.instance_key)
    }

    func backgroundInstallation(_ identity: InstanceIdentity) -> BackgroundInstallation {
        BackgroundInstallation(root: identity.data_dir, instanceKey: identity.instance_key) { arguments, cancellation in
            guard arguments == ["installation"] || arguments == ["installation", "--missing-endpoint"] else {
                throw WorkspaceProblem.invalid
            }
            return try self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key,
                                   arguments: arguments, cancellation: cancellation)
        }
    }

    func recheck(_ identity: InstanceIdentity, selection: FolderSelection,
                 completion: @escaping @MainActor @Sendable (Result<ServiceStatus, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            if selection == .usual { try identity.checkUsualFolder() }
            let data = try self.invoke(root: identity.data_dir, expectedInstanceKey: identity.instance_key, arguments: ["status"])
            if selection == .usual { try identity.checkUsualFolder() }
            return try identity.decodeStatus(data)
        }, completion: completion)
    }

    func folders(_ command: FolderCommand, source: InstanceIdentity, selection: FolderSelection,
                 journal: DesktopJournal, pending: SavedMutation?, checkRequest: Bool,
                 completion: @escaping @MainActor @Sendable (Result<FolderReport, Error>) -> Void) {
        schedule(duringShutdown: false, operation: {
            let root = command.recoverySource ?? source.data_dir
            if command.recoverySource != nil {
                guard selection == .usual, command.operationID != nil, source.data_dir == command.destination,
                      [.recover, .retry, .cancel].contains(command.action) else { throw DesktopError.changed }
            }
            let key = command.recoverySource == nil ? source.instance_key : desktopDigest(root)
            let journals = try journal.workspaceJournals(key, expected: pending, checkRequest: checkRequest)
            guard command.journals == nil || command.journals == journals else { throw DesktopError.stale }
            let arguments = command.arguments(selection: selection, journals: journals)
            // Recovery can legitimately name the source after the new default was published.
            let newChange = command.changesState && command.operationID == nil
            let data = try self.invoke(root: root, expectedInstanceKey: key, arguments: arguments,
                                       usualFolder: selection == .usual && newChange ? source : nil)
            return try command.decode(data, source: root, key: key, selection: selection, journals: journals)
        }, completion: completion)
    }

    typealias StopPreview = (impact: StopImpact, chats: Int?, status: ServiceStatus)

    func previewStop(_ identity: InstanceIdentity, selection: FolderSelection,
                     completion: @escaping @MainActor @Sendable (Result<StopPreview, Error>) -> Void) {
        schedule(duringShutdown: true, operation: {
            if selection == .usual { try identity.checkUsualFolder() }
            let preview = Result { try self.stopImpact(identity) }
            // A failed preview normally permits a Stop with unknown impact.
            // A changed selection must take precedence even on that path.
            if selection == .usual { try identity.checkUsualFolder() }
            return try preview.get()
        }, completion: completion)
    }

    private func stopImpact(_ identity: InstanceIdentity) throws -> StopPreview {
        let key = identity.instance_key, root = identity.data_dir
        let data = try invoke(root: root, expectedInstanceKey: key, arguments: ["status"])
        let status = try JSONDecoder().decode(ServiceStatus.self, from: data)
        guard status.instance_key == key, status.data_dir == root else { throw WorkspaceProblem.changed }
        if !status.online { return (status.desired_running ? .unknown : .idle, nil, status) }
        guard let boot = status.incarnation else { throw WorkspaceProblem.changed }
        let snapshot = try invoke(root: root, expectedInstanceKey: key, arguments: ["workspace"])
        let impact = try WorkspaceSnapshot.decode(snapshot, instanceKey: key, incarnation: boot).stopImpact
        // Closing the window releases the desktop snapshot while the service can still own chats.
        let client = desktopClient(root: root, identity: DesktopIdentity(instanceKey: key, incarnation: boot))
        let request = DesktopRequest(path: "/api/state", body: nil)
        let payload = try request.encoded(for: client.identity)
        guard let response = try? invoke(root: root, expectedInstanceKey: key, arguments: ["desktop"], input: payload),
              let state = try? client.decode(response, for: request) else { return (impact, nil, status) }
        return (impact, state.fields["chat"]?.chatActiveCount, status)
    }

    private func schedule<Value: Sendable>(duringShutdown: Bool, operation: @escaping @Sendable () throws -> Value,
                                           completion: @escaping @MainActor @Sendable (Result<Value, Error>) -> Void) {
        queue.async {
            let result = Result { try operation() }
            if duringShutdown {
                // AppKit spins a nested run loop while waiting for the termination
                // reply. A quit invoked on the main queue can block that queue.
                RunLoop.main.perform(inModes: [.common, .modalPanel]) {
                    MainActor.assumeIsolated { completion(result) }
                }
            } else {
                DispatchQueue.main.async { completion(result) }
            }
        }
    }

    func desktopClient(root: String, identity: DesktopIdentity) -> NativeClient {
        NativeClient(identity: identity) { input, timeout in
            try await self.desktop(root: root, identity: identity, input: input, timeout: timeout)
        }
    }

    private func desktop(root: String, identity: DesktopIdentity, input: Data, timeout: TimeInterval) async throws -> Data {
        let cancellation = Progress(totalUnitCount: 1)
        let deadline = DispatchTime.now() + timeout
        return try await withTaskCancellationHandler(operation: {
            try await withCheckedThrowingContinuation { continuation in
                desktopQueue.addOperation {
                    do {
                        guard !cancellation.isCancelled else { throw CancellationError() }
                        let request = try JSONDecoder().decode(J.self, from: input)
                        let data: Data
                        // Cursors and attachment bindings belong to the app's process identity.
                        if request["path"].oneOf("/api/chat/read", "/api/chat/terminal") {
                            data = try TerminalSocket.chatDesktop(request, root: root, identity: identity,
                                                                  cancellation: cancellation, deadline: deadline)
                        } else if request["path"] == "/desktop/reads" {
                            data = try TerminalSocket.applicationReads(request, root: root, identity: identity,
                                                                       cancellation: cancellation, deadline: deadline)
                        } else {
                            data = try self.invoke(root: root, expectedInstanceKey: identity.instanceKey, arguments: ["desktop"],
                                                   input: input, cancellation: cancellation, desktopTimeout: timeout)
                        }
                        continuation.resume(returning: data)
                    } catch let error as DesktopError {
                        continuation.resume(throwing: error)
                    } catch is CancellationError {
                        continuation.resume(throwing: CancellationError())
                    } catch {
                        continuation.resume(throwing: DesktopError.unavailable)
                    }
                }
            }
        }, onCancel: { cancellation.cancel() })
    }

    private func invoke(root: String, expectedInstanceKey: String?, arguments: [String], usualFolder: InstanceIdentity? = nil,
                        input: Data? = nil, cancellation: Progress? = nil, desktopTimeout: TimeInterval = 15) throws -> Data {
        if cancellation?.isCancelled == true { throw CancellationError() }
        let desktop = arguments == ["desktop"]
        let switching = arguments.first == "switch-workspace"
        let guardArguments = expectedInstanceKey.map { ["--expected-instance-key", $0] } ?? []
        let serviceArguments = guardArguments + arguments
        let useDefault = root.isEmpty && arguments == ["resolve"]
        guard useDefault || root.hasPrefix("/"), root.utf8.count <= 4096,
              expectedInstanceKey != nil || arguments == ["resolve"], desktop == (input != nil),
              (input?.count ?? 0) <= 1024 * 1024 - 4096,
              serviceArguments.count <= (switching ? 17 : 12), serviceArguments.allSatisfy({ $0.utf8.count <= 4096 }) else {
            throw MenuError.message("Check the selected data folder and try again.")
        }
        let process = Process()
        let output = Pipe(), errors = Pipe()
        process.executableURL = executable
        process.arguments = (useDefault ? ["service"] : ["service", "--data-dir", root]) + serviceArguments
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        process.environment = ["HOME": home, "USER": NSUserName(), "LOGNAME": NSUserName(),
            "PATH": "/opt/homebrew/bin:/usr/local/bin:\(home)/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": "/private/tmp"]
        process.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        let pipe = input.map { _ in Pipe() }
        if let pipe { process.standardInput = pipe } else { process.standardInput = FileHandle.nullDevice }
        process.standardOutput = output
        process.standardError = errors
        try usualFolder?.checkUsualFolder()
        try process.run()
        var writer = pipe?.fileHandleForWriting
        defer {
            try? writer?.close()
            if process.isRunning {
                process.terminate()
                let until = ProcessInfo.processInfo.systemUptime + 0.3
                while process.isRunning && ProcessInfo.processInfo.systemUptime < until { usleep(10_000) }
                if process.isRunning { kill(process.processIdentifier, SIGKILL) }
                process.waitUntilExit()
            }
            try? output.fileHandleForReading.close()
            try? errors.fileHandleForReading.close()
        }
        var handles = [output.fileHandleForReading, errors.fileHandleForReading]
        if let writer {
            // The CLI may refuse negotiation before it reads any input.
            guard fcntl(writer.fileDescriptor, F_SETNOSIGPIPE, 1) == 0 else { throw DesktopError.unavailable }
            handles.append(writer)
        }
        for handle in handles {
            let flags = fcntl(handle.fileDescriptor, F_GETFL)
            guard flags >= 0, fcntl(handle.fileDescriptor, F_SETFL, flags | O_NONBLOCK) >= 0 else {
                throw MenuError.message("Couldn’t read the service response safely. Refresh status before trying again.")
            }
        }
        let timeout: TimeInterval
        switch arguments.first {
        case "start": timeout = 55
        case "quit": timeout = 45
        case "desktop": timeout = desktopTimeout
        case "switch-workspace":
            if !arguments.contains("--confirm") { timeout = 30 }
            else if arguments.contains("review-delete") { timeout = 65 }
            else if arguments.contains("clear-passes") || arguments.contains("cancel") { timeout = 90 }
            else { timeout = 210 } // A single confirmation can drain, restart and clean up.
        default: timeout = 15
        }
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        let workspace = arguments == ["workspace"]
        let serviceLimit = switching ? 1024 * 1024 : 128 * 1024
        let outputLimit = desktop ? NativeClient.responseLimit + 1 : (workspace ? WorkspaceSnapshot.maxBytes + 1 : serviceLimit)
        var written = 0
        var stdout = Data(), stderr = Data()
        func readAvailable(_ handle: FileHandle, _ data: inout Data, limit: Int) throws {
            var buffer = [UInt8](repeating: 0, count: 4096)
            while true {
                let count = Darwin.read(handle.fileDescriptor, &buffer, buffer.count)
                if count == 0 { return }
                if count < 0 {
                    if errno == EINTR { continue }
                    if errno == EAGAIN || errno == EWOULDBLOCK { return }
                    throw MenuError.message("Couldn’t read the response. Refresh status before trying again.")
                }
                data.append(contentsOf: buffer.prefix(count))
                if data.count > limit {
                    if desktop { throw DesktopError.tooLarge }
                    if workspace && handle === output.fileHandleForReading { throw WorkspaceProblem.tooLarge }
                    throw MenuError.message("The command response exceeded the desktop size limit.")
                }
            }
        }
        repeat {
            if cancellation?.isCancelled == true { throw CancellationError() }
            if let input, let handle = writer {
                let count = input.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) -> Int in
                    Darwin.write(handle.fileDescriptor, bytes.baseAddress?.advanced(by: written), input.count - written)
                }
                if count > 0 { written += count }
                if count < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR {
                    throw DesktopError.unavailable
                }
                if written == input.count {
                    try handle.close()
                    writer = nil
                }
            }
            try readAvailable(output.fileHandleForReading, &stdout, limit: outputLimit)
            try readAvailable(errors.fileHandleForReading, &stderr, limit: 16 * 1024)
            if !process.isRunning { break }
            if ProcessInfo.processInfo.systemUptime >= deadline {
                if desktop { throw DesktopError.unavailable }
                if arguments == ["quit"] {
                    throw MenuError.message("Shutdown is unconfirmed. Refresh service status. Argus Prime won’t send another Stop automatically.")
                }
                throw MenuError.message("The service took too long. Refresh status and check whether the change went through before trying again.")
            }
            usleep(10_000)
        } while true
        process.waitUntilExit()
        try readAvailable(output.fileHandleForReading, &stdout, limit: outputLimit)
        try readAvailable(errors.fileHandleForReading, &stderr, limit: 16 * 1024)
        guard process.terminationStatus == 0 else {
            let detail = String(data: stderr, encoding: .utf8) ?? "No diagnostic details were returned."
            if desktop {
                if detail.contains("instance changed") || detail.contains("service changed")
                    || detail.contains("different instance") { throw DesktopError.changed }
                if detail.contains("Protocol negotiation timed out") { throw DesktopError.unavailable }
                if detail.contains("negotiation") || detail.contains("native_desktop_v1")
                    || detail.contains("protocol descriptor") { throw DesktopError.unsupported }
                throw DesktopError.unavailable
            }
            if arguments == ["resolve"], detail.hasPrefix("agentpane: This folder contains an earlier database at ") {
                throw MenuError.message("Argus Prime can’t migrate the earlier database in this folder. Reopen Argus Prime with --data-dir and a new folder to keep your existing data intact.")
            }
            if detail.contains("The selected instance changed.")
                || detail.contains("Desktop response belongs to a different instance") {
                throw WorkspaceProblem.changed
            }
            if detail.contains("Protocol negotiation refused")
                || detail.contains("incompatible protocol descriptor")
                || detail.contains("requires native_companion_v1 negotiation") {
                throw WorkspaceProblem.protocolRefused
            }
            if workspace {
                if detail.contains("Workspace exceeds the 8 MiB limit") { throw WorkspaceProblem.tooLarge }
                if detail.contains("does not support the native workspace") { throw WorkspaceProblem.incompatible }
            }
            if workspace { throw WorkspaceProblem.failed }
            if arguments.first == "install" || arguments.first == "start" {
                let failure = InstallationFailure(detail)
                if arguments.first == "install" || failure.incompatibleVersion != nil { throw failure }
                if let message = ServiceStatus.startRecoveryMessage(detail) {
                    throw MenuError.message(message, loginRecovery: true)
                }
            }
            throw MenuError.message("The service couldn’t finish this request. Refresh status and check the diagnostics folder.")
        }
        guard written == (input?.count ?? 0) else { throw DesktopError.unavailable }
        return stdout
    }
}

@MainActor
private final class MenuController: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuDelegate,
                                    NSMenuItemValidation, UNUserNotificationCenterDelegate {
    private let workspace = WorkspaceModel()
    private let desktop = DesktopModel()
    private var window: NSWindow?
    private var control: BackgroundControl?
    private var selectionGeneration = UUID()
    private var installation: BackgroundInstallation?
    private var installationRequest: UUID?
    private var forceInstallation = true
    private var reading = false
    private var readGeneration = UUID()
    private var forceWorkspace = false
    private var desktopSources: WorkspaceModel.AttentionSources?
    private var generation = 0
    private var item: NSStatusItem!
    private var menuRows: [MenuRow] = []
    private var openedStatus: ServiceStatus?
    private var menuObservation: AnyCancellable?
    private var appearanceObservation: AnyCancellable?
    private var appearance = StudioPreferences.shared.appearance
    private var artworkWarning: String?
    private var menuSymbol: (brand: StudioBrand, stopping: Bool, attention: Bool)?
    private var menuLabel: String?
    private var runner: CommandRunner?
    private var identity: InstanceIdentity?
    private var selectedRoot = ""
    private var checkedFolderRecovery = false
    private var unresolvedFolder: (InstanceIdentity, FolderCommand)?
    private var recoveryContext: (source: InstanceIdentity, command: FolderCommand)?
    private var status: ServiceStatus? { workspace.status }
    private var busy: Bool { workspace.busy }
    private var shuttingDown: Bool { workspace.shutdown != nil }
    private var timer: Timer?
    private var failures = 0
    private var attentionCount = 0
    private var attentionLabel = "Can’t check for alerts"
    private var notice = "" { didSet { if oldValue != notice { rebuildMenu() } } }
    private var readNotice = ""
    private var attention = BackgroundAttention()
    private var ledgerReady = false
    private var authorization: Bool?
    private var needsAuthorizationBaseline = true
    private var settingsRequest = UUID()
    private var pollSettings: UUID?
    private var authorizationRequest: UUID?
    private var reconciliationRequest = UUID()
    private var pendingActivations: [[String: String]] = []
    private var waitingActivation: DesktopActivation?
    private let center = UNUserNotificationCenter.current()

    func applicationDidFinishLaunching(_ notification: Notification) {
        item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        appearanceObservation = StudioPreferences.shared.$appearance.removeDuplicates().sink { [weak self] choice in
            guard let self else { return }
            self.appearance = choice
            self.artworkWarning = AppIcon.apply(choice)
            self.rebuildMenu()
        }
        menuObservation = desktop.$busy.combineLatest(desktop.$confirmation, desktop.$terminalOwner, desktop.$state)
            .sink { [weak self] _ in
                DispatchQueue.main.async { [weak self] in self?.rebuildMenu() }
            }
        center.delegate = self
        for name in [NSWorkspace.screensDidSleepNotification, NSWorkspace.willSleepNotification,
                     NSWorkspace.sessionDidResignActiveNotification] {
            NSWorkspace.shared.notificationCenter.addObserver(
                self, selector: #selector(displayWillSleep(_:)), name: name, object: nil
            )
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(wokeFromSleep(_:)), name: NSWorkspace.didWakeNotification, object: nil
        )
        installMainMenu()
        do {
            runner = try CommandRunner()
            let arguments = CommandLine.arguments
            for (index, argument) in arguments.enumerated() where argument == "--data-dir" || argument.hasPrefix("--data-dir=") {
                let folder = argument == "--data-dir"
                    ? (arguments.dropFirst(index + 1).first ?? "")
                    : String(argument.dropFirst("--data-dir=".count))
                guard !workspace.explicitFolder, folder.hasPrefix("/") else {
                    throw MenuError.message("Open Argus Prime with one absolute data folder path.")
                }
                selectedRoot = folder
                workspace.explicitFolder = true
            }
        } catch {
            runner = nil
            workspace.clear(.configuration(error.localizedDescription))
            notice = error.localizedDescription
        }
        rebuildMenu()
        showWorkspace()
    }

    private func installMainMenu() {
        let main = NSMenu()
        func submenu(_ title: String) -> NSMenu {
            let menu = NSMenu(title: title)
            let item = main.addItem(withTitle: title, action: nil, keyEquivalent: "")
            item.submenu = menu
            return menu
        }
        let app = submenu("Argus Prime")
        app.addItem(withTitle: "About Argus Prime", action: #selector(showAbout), keyEquivalent: "").target = self
        app.addItem(.separator())
        app.addItem(withTitle: "Hide Argus Prime", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
            .keyEquivalentModifierMask = [.command, .option]
        app.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        app.addItem(.separator())
        app.addItem(withTitle: "Quit Argus Prime", action: #selector(quit), keyEquivalent: "q").target = self
        submenu("File").addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        let edit = submenu("Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Find", action: #selector(find), keyEquivalent: "f").target = self
        submenu("View").addItem(withTitle: "Refresh", action: #selector(refresh), keyEquivalent: "r").target = self
        let windows = submenu("Window")
        windows.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windows.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        windows.addItem(.separator())
        windows.addItem(withTitle: "Show workspace", action: #selector(showWorkspace), keyEquivalent: "1").target = self
        windows.addItem(withTitle: "Bring All to Front", action: #selector(NSApplication.arrangeInFront(_:)), keyEquivalent: "")
        NSApp.mainMenu = main
        NSApp.windowsMenu = windows
    }

    @objc private func showAbout() {
        NSApp.orderFrontStandardAboutPanel(options: [.applicationName: "Argus Prime"])
    }

    @objc private func showWorkspace() {
        guard !shuttingDown else { return }
        presentWorkspace()
        refresh()
    }

    private func presentWorkspace() {
        if window == nil {
            let root = DesktopShell(model: desktop, workspace: workspace) { [weak self] in self?.send($0) }
            let window = NSWindow(contentViewController: NSHostingController(rootView: root))
            window.title = "Argus Prime"
            window.identifier = NSUserInterfaceItemIdentifier("AgentPaneWorkspace")
            window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            window.titleVisibility = .hidden
            window.contentMinSize = NSSize(width: 968, height: 540)
            window.setContentSize(NSSize(width: 1330, height: 808))
            window.isReleasedWhenClosed = false
            window.isRestorable = false
            window.tabbingMode = .disallowed
            window.delegate = self
            window.center()
            self.window = window
        }
        NSApp.activate(ignoringOtherApps: true)
        if window?.isMiniaturized == true { window?.deminiaturize(nil) }
        window?.makeKeyAndOrderFront(nil)
    }

    private var workspaceVisible: Bool {
        window?.isVisible == true && window?.isMiniaturized == false && !NSApp.isHidden
    }

    private var findTarget: DesktopFindField.Anchor? {
        guard let active = NSApp.keyWindow else { return nil }
        if active === window, busy || shuttingDown || desktop.busy || desktop.readOnly || desktop.confirmation != nil ||
            !desktop.terminalOwner.isEmpty { return nil }
        return DesktopFindField.target(in: active)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(find) { return findTarget != nil }
        if menuItem.action == #selector(refresh) { return runner != nil && !busy && !shuttingDown }
        return !shuttingDown
    }

    @objc private func find() {
        guard let field = findTarget else { return }
        field.scrollToVisible(field.bounds)
        field.focus?()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        showWorkspace()
        return false
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    func applicationWillTerminate(_ notification: Notification) { cancelReads() }
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard sender === window else { return true }
        guard desktop.terminalOwner.isEmpty else {
            desktop.showError("Choose Finish typing before closing.")
            return false
        }
        guard !desktop.busy, !busy, !shuttingDown, workspace.folderReview == nil, workspace.pendingDeletionReview == nil else {
            notice = "Wait for the current action to finish before closing."
            return false
        }
        return desktop.flushForms()
    }
    func windowWillClose(_ notification: Notification) { dismissWorkspace() }
    func windowDidMiniaturize(_ notification: Notification) { dismissWorkspace() }
    func windowDidDeminiaturize(_ notification: Notification) { refresh() }
    func windowDidResignKey(_ notification: Notification) { desktop.chatKeyboard?.handBack() }
    @objc private func displayWillSleep(_ notification: Notification) {
        desktop.chatKeyboard?.handBack()
        desktop.noteLeavingWorkspace()
        interruptPolling()
    }
    @objc private func wokeFromSleep(_ notification: Notification) {
        desktop.chatKeyboard?.handBack()
        interruptPolling()
        refresh()
    }
    private func interruptPolling() {
        attention.interrupt()
        desktopSources = nil
        guard !busy, !shuttingDown else { return }
        cancelReads()
        desktop.pollInterrupted()
        schedulePoll()
    }
    func applicationDidResignActive(_ notification: Notification) {
        desktop.chatKeyboard?.handBack()
        desktop.noteLeavingWorkspace()
    }
    func applicationDidBecomeActive(_ notification: Notification) { checkNotificationAccess() }
    func applicationDidHide(_ notification: Notification) { dismissWorkspace() }
    func applicationDidUnhide(_ notification: Notification) { if workspaceVisible { refresh() } }

    // Folder changes and service stops also suspend, but only the person's dismissal withdraws a tapped alert.
    private func dismissWorkspace() {
        pendingActivations.removeAll()
        waitingActivation = nil
        desktop.dismissWorkspace()
        suspendWorkspace()
    }

    private func suspendWorkspace() {
        desktop.chatKeyboard?.handBack()
        desktop.noteLeavingWorkspace()
        guard desktop.terminalOwner.isEmpty, ChangesWindow.editing == nil,
              workspace.folderReview == nil, workspace.pendingDeletionReview == nil else { return }
        generation += 1
        declineActivation()
        desktop.suspend()
        forceWorkspace = false
        if case .usualFolderChanged? = workspace.problem { return }
        if identity != nil { workspace.clear() }
    }

    private var preferenceKey: String? { identity.map { "notifications.\($0.instance_key)" } }
    private var notificationsEnabled: Bool { preferenceKey.map { UserDefaults.standard.bool(forKey: $0) } ?? false }

    private func send(_ action: WorkspaceAction) {
        guard !shuttingDown else { return }
        switch action {
        case .refresh: refresh()
        case .stop: stop()
        case .diagnostics: showDiagnostics()
        case .notifications: toggleNotifications()
        case .notificationSettings: notificationSettings()
        case .folders, .install, .setupAndStart, .start, .login: begin(action)
        }
    }

    private var folderSelection: FolderSelection { workspace.explicitFolder ? .explicit : .usual }

    private func prepareFolders(_ entry: FolderEntry, status: ServiceStatus) {
        guard workspaceVisible, workspace.folderReview == nil, runner != nil,
              status.data_dir == selectedRoot, identity?.instance_key == status.instance_key,
              !desktop.hasOlderJournal || !status.online,
              desktop.workspaceSwitchBlock == nil,
              desktop.identity == nil || (desktop.identity?.instanceKey == status.instance_key
                                          && desktop.identity?.incarnation == status.incarnation) else {
            notice = desktop.workspaceSwitchBlock ?? "Check the connection and review this data folder again."
            finishAction()
            return
        }
        let session = FolderReviewSession(entry: entry, status: status, pending: desktop.pending,
                                          hasOlderJournal: desktop.hasOlderJournal, selection: folderSelection,
                                          canOpenSession: !desktop.readOnly && !desktop.state.isNull,
                                          run: { [weak self] in self?.runFolderCommand($0) },
                                          close: { [weak self] in self?.closeFolders(openSessions: $0) })
        workspace.folderReview = session
        rebuildMenu()
        runFolderCommand(entry == .recovery ? recoveryContext?.command ?? session.lastCommand : session.lastCommand)
    }

    private func runFolderCommand(_ command: FolderCommand) {
        guard let session = workspace.folderReview, let runner, let identity else { return }
        let before = session.status
        guard before == status, identity.instance_key == before.instance_key, selectedRoot == before.data_dir,
              session.selection == folderSelection, !shuttingDown,
              session.changed || (desktop.workspaceSwitchBlock == nil && session.pending == desktop.pending &&
                                  session.hasOlderJournal == desktop.hasOlderJournal) else {
            session.page = .failed("The workspace changed. Close this review and check the connection.")
            return
        }
        if command.changesState {
            guard workspaceVisible else {
                session.page = .failed("Open the workspace and review the folders again.")
                return
            }
            if !session.changed {
                workspace.slack.invalidate()
                desktop.noteLeavingWorkspace()
                desktop.suspend()
            }
            session.changed = true
            session.selectedRoot = nil
        }
        session.lastCommand = command
        session.page = .working(command.progress)
        let source = session.entry == .recovery ? recoveryContext?.source ?? identity : identity
        // Incompatible journals stay opaque. The helper still verifies both exact file digests.
        let checkRequest = !session.hasOlderJournal && command.action != .recover && command.operationID == nil
        runner.folders(command, source: source, selection: session.selection, journal: desktop.journal,
                       pending: session.pending, checkRequest: checkRequest) {
            [weak self, weak session] result in
            guard let self, let session, session === self.workspace.folderReview else { return }
            guard self.identity?.instance_key == identity.instance_key, self.status == before else {
                session.uncertain = command.changesState || session.uncertain
                session.page = .failed("The service changed. Close this review to check the selected folder.")
                return
            }
            switch result {
            case .success(let report):
                let receipt = report.receipt
                if !command.changesState && command.action != .recover && receipt.phase == .preview {
                    let inventory = receipt.source_inventory
                    if session.hasOlderJournal && inventory.database.state != .incompatible {
                        session.page = .failed(DesktopError.olderJournal.localizedDescription)
                        return
                    }
                    guard inventory.login_enabled == before.login_enabled,
                          inventory.generation == nil || before.generation == nil || inventory.generation == before.generation,
                          inventory.service_state != .offline || !before.online else {
                        session.page = .failed("The service or Start at login setting changed. Close this review and refresh.")
                        return
                    }
                }
                session.selectedRoot = receipt.selected_root
                if receipt.selected_root != before.data_dir { session.changed = true }
                self.recordFolderRecovery(report, source: source)
                if receipt.phase == .deleteReview, command.action == .reviewDelete {
                    // A second sheet gets fresh keyboard focus only after the first has closed.
                    self.workspace.pendingDeletionReview = (session, report)
                    self.workspace.folderReview = nil
                } else {
                    session.page = .ready(report)
                }
            case .failure(let error):
                if case .usualFolderChanged? = error as? WorkspaceProblem {
                    // Nothing was dispatched. Closing the review must not adopt the new default.
                    session.changed = false
                    self.invalidateObservation(.usualFolderChanged)
                    session.page = .failed(error.localizedDescription)
                } else if command.changesState {
                    // A missing reply may follow publication. Only observe the recorded outcome.
                    session.uncertain = true
                    self.runFolderCommand(command.observe())
                } else {
                    session.page = .failed(error.localizedDescription)
                }
            }
        }
    }

    private func closeFolders(openSessions: Bool) {
        guard let session = workspace.folderReview else { return }
        if case .working = session.page { return }
        workspace.folderReview = nil
        workspace.busy = false
        if openSessions && session.changed { workspace.openSessionsAfterRefresh = session.status.instance_key }
        if !session.changed {
            if openSessions && session.canOpenSession {
                desktop.openOverview(.sessions, revision: desktop.state["revision"].text, project: "")
            }
            rebuildMenu()
            poll()
            return
        }
        suspendWorkspace()
        let source = session.entry == .recovery ? recoveryContext?.source ?? identity : identity
        cancelReads()
        control = nil
        selectionGeneration = UUID()
        installation = nil
        workspace.slack.connect(nil)
        identity = nil
        desktop.managedDataDirectory = nil
        workspace.path = ""
        workspace.status = nil
        workspace.live = nil
        workspace.installationIssue = nil
        let navigation = desktop.navigationID
        if waitingActivation?.navigation == navigation ||
            pendingActivations.contains(where: { $0["navigation"] == navigation.uuidString }) { desktop.declineAlert() }
        pendingActivations.removeAll()
        waitingActivation = nil
        authorizationRequest = nil
        authorization = nil
        needsAuthorizationBaseline = true
        workspace.installFailure = nil
        workspace.startFailure = nil
        workspace.justInstalled = false
        workspace.notificationsDenied = false
        workspace.notificationsEnabled = false
        attention = BackgroundAttention()
        ledgerReady = false
        readNotice = ""
        failures = 0
        attentionCount = 0
        attentionLabel = "Can’t check for alerts"
        if workspace.explicitFolder {
            if let root = session.selectedRoot {
                selectedRoot = root
            } else if let source {
                unresolvedFolder = (source, session.lastCommand.observe())
            }
        } else {
            selectedRoot = ""
        }
        if let root = session.selectedRoot, root != session.status.data_dir { workspace.stopUnconfirmed = false }
        resolveInstance(afterSwitch: session.selectedRoot ?? "")
    }

    private func recordFolderRecovery(_ report: FolderReport, source: InstanceIdentity) {
        if report.receipt.unfinished {
            workspace.folderRecovery = "A data folder change needs your attention."
            if report.command.changesState || report.command.action == .recover,
               let observe = report.followUp(.recover) {
                recoveryContext = (source, observe)
            }
        } else if report.command.action == .recover || report.command.changesState {
            recoveryContext = nil
            workspace.folderRecovery = ""
        }
    }

    private func observeFolderSelection(_ source: InstanceIdentity, command: FolderCommand) {
        guard let runner else { return }
        workspace.busy = true
        rebuildMenu()
        runner.folders(command, source: source, selection: folderSelection, journal: desktop.journal,
                       pending: nil, checkRequest: false) { [weak self] result in
            guard let self else { return }
            self.workspace.busy = false
            switch result {
            case .success(let report):
                self.unresolvedFolder = nil
                self.recordFolderRecovery(report, source: source)
                let selected = report.receipt.selected_root
                if selected != source.data_dir {
                    self.selectedRoot = self.workspace.explicitFolder ? selected : ""
                    self.resolveInstance(afterSwitch: selected)
                } else {
                    self.connectFolder(source)
                }
            case .failure:
                if self.unresolvedFolder != nil {
                    self.notice = "Couldn’t verify the selected folder. Check the connection again. No action was repeated."
                    self.workspace.clear(.configuration(self.notice))
                    self.rebuildMenu()
                } else {
                    self.workspace.folderRecovery = "Couldn’t check for an interrupted folder change."
                    self.connectFolder(source)
                }
            }
        }
    }

    private func connectFolder(_ identity: InstanceIdentity) {
        guard let runner else { return }
        cancelReads()
        self.identity = identity
        selectionGeneration = UUID()
        control = runner.backgroundControl(identity)
        installation = runner.backgroundInstallation(identity)
        workspace.slack.connect(identity.instance_key)
        desktop.managedDataDirectory = identity.data_dir
        selectedRoot = identity.data_dir
        workspace.path = identity.data_dir
        workspace.clear()
        UserDefaults.standard.set(identity.data_dir, forKey: "root.\(identity.instance_key)")
        loadLedger()
        reconcileNotifications()
        checkNotificationAccess()
        rebuildMenu()
        poll()
    }

    private func resolveInstance(afterSwitch: String? = nil) {
        guard let runner, !busy else { return }
        timer?.invalidate()
        if let (source, command) = unresolvedFolder {
            observeFolderSelection(source, command: command)
            return
        }
        workspace.busy = true
        rebuildMenu()
        runner.resolve(root: selectedRoot, expectedInstanceKey: identity?.instance_key) { [weak self] result in
            guard let self else { return }
            self.workspace.busy = false
            do {
                let identity = try result.get()
                guard identity.data_dir.hasPrefix("/"), identity.instance_key == desktopDigest(identity.data_dir),
                      identity.diagnostics == URL(fileURLWithPath: identity.data_dir).appendingPathComponent("logs").path else {
                    throw MenuError.message("The service reported a different workspace. Check the selected data folder.")
                }
                guard identity.bundledSHA256?.utf8.count == 64,
                      identity.bundledSHA256?.range(of: #"^[a-f0-9]{64}$"#, options: .regularExpression) != nil else {
                    throw MenuError.message("Argus Prime couldn’t verify its bundled service. Reinstall the app.")
                }
                if self.workspace.explicitFolder && identity.data_dir != self.selectedRoot {
                    throw WorkspaceProblem.changed
                }
                if !self.checkedFolderRecovery {
                    self.checkedFolderRecovery = true
                    self.observeFolderSelection(identity, command: FolderEntry.recovery.command)
                    return
                }
                if let afterSwitch, identity.data_dir != afterSwitch {
                    self.notice = "The selection differs from the last response. Check the active folder. No action was repeated."
                    self.recoveryContext = nil
                } else { self.notice = "" }
                self.connectFolder(identity)
            } catch {
                self.notice = error.localizedDescription
                self.workspace.clear(.configuration(self.notice))
                self.failures = min(self.failures + 1, 4)
                self.rebuildMenu()
                self.schedulePoll()
            }
        }
    }

    private func handleReadFailure(_ problem: WorkspaceProblem) {
        if case .failed = problem, !desktop.state.isNull {
            desktop.pollInterrupted()
            return
        }
        if desktop.hasOpenWork {
            switch problem {
            case .failed: desktop.readFailed(); return
            case .invalid: desktop.readFailed(.invalid); return
            case .changed, .usualFolderChanged: desktop.readFailed(.changed); return
            default: break
            }
        }
        desktop.disconnect()
    }

    private func cancelInstallation() {
        installationRequest = nil
        installation?.cancel()
        forceInstallation = true
    }

    private func cancelReads() {
        timer?.invalidate()
        readGeneration = UUID()
        reading = false
        control?.cancel()
        cancelInstallation()
    }

    private func schedulePoll() {
        timer?.invalidate()
        let delay = min(60.0, 5.0 * pow(2.0, Double(failures)))
        let request = readGeneration
        timer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            DispatchQueue.main.async { [weak self] in
                guard let self, request == self.readGeneration else { return }
                self.poll()
            }
        }
    }

    private func poll() {
        guard !shuttingDown, !busy, !reading else { return }
        guard identity != nil else { resolveInstance(); return }
        timer?.invalidate()
        readGeneration = UUID()
        reading = true
        pollSettings = authorization == nil ? nil : settingsRequest
        let request = readGeneration
        while waitingActivation == nil && !pendingActivations.isEmpty {
            openActivation(pendingActivations.removeFirst())
        }
        guard readGeneration == request else { return }
        read(.status) { [weak self] reply in self?.observeEndpoint(reply, first: true) }
    }

    private func finishPoll(failed: Bool = false) {
        reading = false
        failures = failed ? min(failures + 1, 4) : 0
        if !failed { readNotice = "" }
        rebuildMenu()
        if !pendingActivations.isEmpty || (notificationsEnabled && authorization != nil && pollSettings != settingsRequest) {
            poll()
        } else { schedulePoll() }
    }

    private func read(_ request: BackgroundControl.Request,
                      then receive: @escaping @MainActor @Sendable (BackgroundControl.Reply) -> Void) {
        guard let control, let identity else { return }
        let token = readGeneration
        let explicit = workspace.explicitFolder
        control.read(request) { [weak self] reply in
            guard let self, self.readGeneration == token, self.reading else { return }
            if explicit { receive(reply); return }
            DispatchQueue.global(qos: .utility).async {
                let selected = (try? identity.checkUsualFolder()) != nil
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.readGeneration == token, self.reading else { return }
                    guard selected else {
                        self.invalidateObservation(.usualFolderChanged)
                        self.finishPoll(failed: true)
                        return
                    }
                    if case .usualFolderChanged? = self.workspace.problem {
                        self.workspace.clear()
                        self.readNotice = ""
                    }
                    receive(reply)
                }
            }
        }
    }

    private func resetAttention(afterWorkspaceFailure failure: BackgroundControl.Failure? = nil,
                                interrupted: Bool = false) {
        if failure == nil || workspace.live == nil {
            attentionCount = 0
            attentionLabel = "Can’t check for alerts"
        }
        if interrupted && failure == nil {
            attention.interrupt()
            desktopSources = nil
        } else if attention.gap(afterWorkspaceFailure: failure) { persistLedger() }
    }

    private func invalidateObservation(_ problem: WorkspaceProblem, interrupted: Bool = false,
                                       workspaceFailure: BackgroundControl.Failure? = nil) {
        control?.cancel()
        workspace.slack.missedRead()
        if problem.invalidatesStatus {
            cancelInstallation()
            workspace.live = nil
            workspace.installationIssue = nil
            handleReadFailure(interrupted ? .failed : problem)
            declineActivation()
        }
        resetAttention(afterWorkspaceFailure: workspaceFailure, interrupted: interrupted)
        workspace.clear(problem)
        readNotice = problem.localizedDescription
    }

    private func readFailed(_ failure: BackgroundControl.Failure, afterCompleteAttention: Bool = false) {
        let interrupted = failure == .timedOut || failure == .disconnected || failure == .failed ||
            failure == .tooLarge || failure == .workspaceTooLarge
        invalidateObservation(failure.problem, interrupted: interrupted,
                              workspaceFailure: afterCompleteAttention ? failure : nil)
        finishPoll(failed: true)
    }

    private func observeEndpoint(_ reply: BackgroundControl.Reply, first: Bool) {
        let live: BackgroundControl.Status?
        switch reply {
        case .missing, .refused: live = nil
        case .status(let value): live = value
        case .failure(let failure): readFailed(failure); return
        default: readFailed(.invalid); return
        }
        let changed = workspace.live != live
        if changed {
            desktopSources = nil
            cancelInstallation()
            if let previous = workspace.live, let live, previous.incarnation != live.incarnation {
                workspace.slack.invalidate()
            }
            workspace.live = live
            workspace.status = nil
            workspace.clear()
        }
        if let live, !live.draining {
            if attention.observe(boot: live.incarnation) { persistLedger() }
            if changed {
                attentionCount = 0
                attentionLabel = "Can’t check for alerts"
                if let previous = desktop.identity, previous.incarnation != live.incarnation, !desktop.draftDetached {
                    desktop.suspend(changed: true)
                }
            }
            if let activation = waitingActivation, activation.identity.incarnation != live.incarnation {
                declineActivation()
            }
        } else {
            if changed || forceInstallation {
                workspace.slack.missedRead()
                resetAttention(interrupted: live == nil)
                if live != nil { desktop.suspend() }
                else { desktop.pollInterrupted() }
            }
            declineActivation()
            workspace.openSessionsAfterRefresh = nil
        }
        checkInstallation(live)
        guard let live else { return } // Offline also needs the local startup observation.
        if live.draining || !first {
            finishPoll()
        } else {
            read(.attention(incarnation: live.incarnation)) { [weak self] reply in
                guard let self else { return }
                if case .attention(let snapshot) = reply { self.consume(snapshot) }
                else { self.observeEndpoint(reply, first: false) }
            }
        }
    }

    private func holdInstallation(_ message: String) {
        if workspace.status != nil { workspace.status = nil }
        if workspace.installationIssue != message { workspace.installationIssue = message }
        rebuildMenu()
    }

    private func checkInstallation(_ live: BackgroundControl.Status?) {
        guard installationRequest == nil, let installation, let identity else { return }
        let token = UUID()
        installationRequest = token
        let previous = status
        let force = forceInstallation
        forceInstallation = false
        if previous == nil { holdInstallation("Checking installation…") }
        installation.read(missingEndpoint: live == nil, force: force, verifying: { [weak self] in
            guard let self, self.installationRequest == token else { return }
            self.holdInstallation("Checking installation…")
        }) { [weak self] result in
            guard let self, self.installationRequest == token, self.workspace.live == live else { return }
            self.installationRequest = nil
            switch result {
            case .success(let facts):
                let next = facts.status(live: live, bundledSHA256: identity.bundledSHA256)
                self.applyStatus(next, previous: previous)
                if live == nil { self.finishPoll() }
                else { self.rebuildMenu() }
            case .failure:
                self.holdInstallation("Couldn’t verify the installation. Refresh status or check the diagnostics folder.")
                if live == nil { self.finishPoll(failed: true) }
            }
        }
    }

    private func applyStatus(_ next: ServiceStatus, previous: ServiceStatus?) {
        if workspace.installationIssue != nil { workspace.installationIssue = nil }
        if workspace.justInstalled && next.online { workspace.justInstalled = false }
        if let failure = workspace.startFailure, next.online || next.generation != failure.generation {
            workspace.startFailure = nil
        }
        if workspace.installFailure != nil,
           next.online || (!workspace.installationHeld && previous != nil && next != previous) {
            workspace.installFailure = nil
        }
        if !next.online {
            if previous != next || workspace.problem != nil {
                if next.desired_running && next.startup_state == .starting {
                    desktop.pollInterrupted()
                } else if !desktop.draftDetached {
                    desktop.suspend()
                }
                workspace.clear()
            }
            if previous != next || forceWorkspace || (!desktop.storageAvailable && !desktop.hasOlderJournal) {
                desktop.loadOfflineRequest(for: next.instance_key)
            }
            forceWorkspace = false
        }
        if status != next { workspace.status = next }
    }

    private var serviceNotice: String {
        guard let status else { return "" }
        if status.pending_installation && !workspace.installationHeld && !workspace.stopUnconfirmed {
            return "Installation was interrupted. Choose Install service to finish."
        }
        if let pending = status.login_pending {
            return "Login startup is currently \(status.login_enabled ? "enabled" : "disabled"). Finish the interrupted \(pending.rawValue) operation."
        }
        return ""
    }

    private func consume(_ snapshot: BackgroundControl.Attention) {
        let enabled: Bool? = ledgerReady && notificationsEnabled ? (pollSettings == settingsRequest ? authorization : nil) : false
        let decision = attention.consume(snapshot, enabled: enabled)
        switch decision {
        case .stale: finishPoll(failed: true); return
        case .save, .truncated, .unavailable: persistLedger()
        case .unchanged: break
        case .deliver(let delivery):
            if persistLedger() { deliver(delivery) }
            else { attention.interrupt() }
        }
        let degraded = decision == .unavailable
        attentionCount = degraded ? 0 : snapshot.count
        attentionLabel = degraded ? "Can’t check for alerts"
            : "\(snapshot.count) need attention" + (decision == .truncated ? " (truncated)" : "")
        let boot = snapshot.incarnation
        let sources = WorkspaceModel.AttentionSources(snapshot)
        let slack = workspace.slack.wantsSnapshot(boot: boot, revision: snapshot.revision, sources: sources.ids)
        let visible = workspaceVisible
        let force = visible && (forceWorkspace || degraded || decision == .truncated)
        if visible || desktop.preparation != nil {
            guard let identity, let runner else { readFailed(.changed); return }
            let target = DesktopIdentity(instanceKey: identity.instance_key, incarnation: boot)
            let client = runner.desktopClient(root: identity.data_dir, identity: target)
            let observation = visible ? TargetObservation(digest: snapshot.target_observation) : nil
            desktop.connect(client, revision: snapshot.revision, force: force || (visible && desktopSources != sources),
                            targetObservation: observation,
                            displayStamp: visible && snapshot.state == "complete" ? snapshot.display_stamp : nil)
            if visible { desktopSources = snapshot.state == "complete" ? sources : nil }
            if let activation = waitingActivation, activation.identity == target && visible {
                waitingActivation = nil
                desktop.activate(activation)
            } else { declineActivation() }
        }
        let display = visible && (force || workspace.displayedSources != sources
                                  || workspace.snapshot?.revision != snapshot.revision
                                  || workspace.snapshot?.incarnation != boot)
        guard display || slack else { finishPoll(failed: degraded); return }
        rebuildMenu()
        let request = generation
        let slackRead = workspace.slack.readToken
        let complete = snapshot.state == "complete"
        read(.workspace(incarnation: boot)) { [weak self] reply in
            guard let self else { return }
            if case .failure(let failure) = reply {
                // The missing overview will retry without forcing another desktop refresh.
                if display, request == self.generation, !failure.problem.invalidatesStatus {
                    self.forceWorkspace = false
                }
                self.readFailed(failure, afterCompleteAttention: complete)
                return
            }
            guard case .workspace(let value) = reply else {
                self.observeEndpoint(reply, first: false)
                return
            }
            guard self.attention.accept(boot: boot, revision: value.revision) else {
                self.finishPoll(failed: true)
                return
            }
            self.workspace.slack.observe(value, token: slackRead)
            if display, request == self.generation, self.workspaceVisible {
                self.forceWorkspace = false
                self.workspace.apply(value, sources: sources)
            }
            self.finishPoll(failed: degraded)
        }
    }

    private struct MenuRow: Equatable {
        let title: String?
        let action: Selector?
        let enabled: Bool

        static let separator = MenuRow(title: nil, action: nil, enabled: false)
    }

    private func rebuildMenu() {
        guard item != nil else { return }
        let messages = [notice, readNotice, serviceNotice, artworkWarning ?? ""].filter { !$0.isEmpty }
        let message = messages.joined(separator: "\n")
        if workspace.notice != message { workspace.notice = message }
        if workspace.notificationsEnabled != notificationsEnabled { workspace.notificationsEnabled = notificationsEnabled }
        var rows: [MenuRow] = []
        func row(_ title: String, _ action: Selector? = nil, enabled: Bool = true, needsRunner: Bool = false) {
            let available = !busy && !workspace.settingUp && !desktop.busy && desktop.confirmation == nil
            rows.append(MenuRow(title: String(title.prefix(160)), action: action,
                                enabled: enabled && !shuttingDown && (!needsRunner || available)))
        }
        row("Show workspace", #selector(showWorkspace))
        if desktop.state["chat"].showsChat {
            row("Chat · \(desktop.state["chat"].chatActiveCount) open or closing", #selector(showChats),
                enabled: desktop.terminalOwner.isEmpty, needsRunner: true)
        }
        rows.append(.separator)
        row(identity?.data_dir ?? selectedRoot, nil, enabled: false)
        row(workspace.serviceLabel, nil, enabled: false)
        if status?.needsUpdate == true, status?.online == true {
            row("Stop the service when work is idle, then choose Update service.", nil, enabled: false)
        }
        if workspace.observed == .running { row(attentionLabel, nil, enabled: false) }
        if let failure = workspace.installFailure { row(failure.title, nil, enabled: false) }
        if workspace.startFailure != nil {
            row(workspace.loginRecovery ?? "Open Argus Prime to review the startup problem.", nil, enabled: false)
        }
        for message in messages { row(message, nil, enabled: false) }
        rows.append(.separator)
        if let warning = status?.startWarning, workspace.canStart || workspace.canSetUpAndStart {
            row(warning, nil, enabled: false)
        }
        if workspace.canSetUpAndStart {
            row("Set up and start", #selector(setupAndStart), needsRunner: true)
        }
        if !workspace.incompatibleDatabase {
            row(workspace.installationHeld ? "Retry installation after recovery" : (status?.installTitle ?? "Install service"),
                #selector(install), enabled: workspace.canInstall, needsRunner: true)
            if !workspace.canStop {
                row("Start service", #selector(start), enabled: workspace.canStart, needsRunner: true)
            }
        }
        if workspace.canStop {
            row(workspace.stopTitle, #selector(stop), needsRunner: true)
        }
        row(status?.loginActionTitle ?? "Enable start at login", #selector(toggleLogin), enabled: workspace.canChangeLogin, needsRunner: true)
        row(notificationsEnabled ? "Disable notifications" : "Enable notifications…", #selector(toggleNotifications),
            enabled: identity != nil && !busy)
        if workspace.notificationsDenied { row("Notification settings…", #selector(notificationSettings)) }
        row("Show diagnostics folder", #selector(showDiagnostics), enabled: identity != nil)
        row("Refresh status", #selector(refresh), enabled: runner != nil && !busy)
        row("Quit Argus Prime and stop service", #selector(quit), needsRunner: true)
        updateMenuIcon()
        guard rows != menuRows else { return }
        menuRows = rows
        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        for row in rows {
            guard let title = row.title else { menu.addItem(.separator()); continue }
            let entry = NSMenuItem(title: title, action: row.action, keyEquivalent: "")
            entry.target = self
            entry.isEnabled = row.enabled
            menu.addItem(entry)
        }
        item.menu = menu
    }

    private func updateMenuIcon() {
        let stopping = workspace.observed == .draining || workspace.shutdown == .stopping
        let running = workspace.observed == .running && !stopping
        let label = "Argus Prime · " + (stopping ? "Stopping" : running ? attentionLabel : workspace.serviceLabel)
        let needsAttention = running && attentionCount > 0
        let symbolChanged = menuSymbol?.brand != appearance.brand || menuSymbol?.stopping != stopping ||
            menuSymbol?.attention != needsAttention
        guard symbolChanged || menuLabel != label else { return }
        if symbolChanged {
            menuSymbol = (appearance.brand, stopping, needsAttention)
            item.button?.image = AppIcon.menuSymbol(appearance, stopping: stopping, needsAttention: needsAttention)
        }
        menuLabel = label
        item.button?.title = item.button?.image == nil ? label : ""
        item.button?.toolTip = label
        item.button?.setAccessibilityLabel(label)
    }

    func menuWillOpen(_ menu: NSMenu) { openedStatus = status }

    private func menuAction(_ action: WorkspaceAction) {
        guard let openedStatus, openedStatus == status else {
            notice = "The service status changed. Open the menu again to review it."
            return
        }
        send(action)
    }

    @objc private func setupAndStart() { menuAction(.setupAndStart) }
    @objc private func install() { menuAction(.install) }
    @objc private func start() { menuAction(.start) }
    @objc private func toggleLogin() { menuAction(.login) }

    private func allowed(_ action: WorkspaceAction) -> Bool {
        switch action {
        case .setupAndStart: return workspace.canSetUpAndStart
        case .install: return workspace.canInstall
        case .start: return workspace.canStart
        case .login: return workspace.canChangeLogin
        case .folders: return workspaceVisible && workspace.folderReview == nil && desktop.workspaceSwitchBlock == nil
        default: return false
        }
    }

    private func begin(_ action: WorkspaceAction) {
        guard !busy, !workspace.settingUp, !shuttingDown, !desktop.busy, desktop.confirmation == nil,
              let identity, let shown = status, shown.instance_key == identity.instance_key,
              shown.data_dir == selectedRoot, allowed(action), desktop.flushForms() else { return }
        cancelReads()
        workspace.busy = true
        if action == .setupAndStart { workspace.settingUp = true }
        rebuildMenu()
        if action == .install && shown.login_enabled {
            let alert = NSAlert()
            alert.messageText = "Replace the service and turn off start at login?"
            alert.informativeText = "Your data will stay in this folder. To restore automatic startup, choose Start the service at login in the Argus Prime menu after installation."
            alert.addButton(withTitle: "Cancel")
            alert.addButton(withTitle: shown.installTitle)
            guard alert.runModal() == .alertSecondButtonReturn else { finishAction(); return }
        }
        recheck(action, shown: shown)
    }

    private func recheck(_ action: WorkspaceAction, shown: ServiceStatus) {
        guard let runner, let identity else { finishAction(); return }
        runner.recheck(identity, selection: folderSelection) { [weak self] result in
            guard let self else { return }
            do {
                let current = try result.get()
                if current.incarnation != shown.incarnation || current.observed != shown.observed {
                    throw WorkspaceProblem.changed
                }
                guard current == shown, self.status == shown, self.identity?.instance_key == shown.instance_key,
                      !self.shuttingDown, !self.desktop.busy, self.desktop.confirmation == nil,
                      self.allowed(action), self.desktop.flushForms() else {
                    throw MenuError.message("The workspace changed. Review the service status and try again.")
                }
                switch action {
                case .folders(let entry): self.prepareFolders(entry, status: current)
                case .login: self.perform(["login", current.nextLoginOperation.rawValue], current)
                case .install, .setupAndStart: self.perform(["install"], current)
                case .start:
                    guard let arguments = current.startArguments,
                          !self.workspace.settingUp || (!current.login_enabled && current.login_pending == nil) else {
                        throw WorkspaceProblem.changed
                    }
                    self.perform(arguments, current)
                default: self.finishAction()
                }
            } catch WorkspaceProblem.usualFolderChanged {
                self.invalidateObservation(.usualFolderChanged)
                self.finishAction()
            } catch {
                if let problem = error as? WorkspaceProblem, case .changed = problem {
                    self.workspace.live = nil
                    self.workspace.clear(.changed)
                    self.handleReadFailure(.changed)
                    self.declineActivation()
                    self.resetAttention()
                }
                self.notice = error.localizedDescription
                self.finishAction(invalidate: true)
            }
        }
    }

    private func perform(_ arguments: [String], _ previous: ServiceStatus) {
        guard let runner, let identity else { finishAction(); return }
        let install = arguments.first == "install"
        let start = arguments.first == "start"
        if install || start {
            desktop.suspend()
            workspace.startFailure = nil
            workspace.justInstalled = false
            notice = ""
        }
        workspace.installing = install
        workspace.starting = start
        if start { workspace.installFailure = nil }
        rebuildMenu()
        runner.run(identity, selection: folderSelection, arguments: arguments,
                   decode: { try identity.decodeStatus($0) }) { [weak self] result in
            guard let self else { return }
            do {
                let updated = try result.get()
                guard self.identity?.instance_key == updated.instance_key, self.selectedRoot == updated.data_dir else {
                    throw WorkspaceProblem.changed
                }
                if install {
                    self.workspace.installFailure = nil
                    self.workspace.installing = false
                    self.workspace.justInstalled = true
                    if self.workspace.settingUp {
                        guard updated.canContinueSetup(from: previous), !self.workspace.stopUnconfirmed,
                              !self.shuttingDown else {
                            self.notice = "The workspace changed during setup. Review the service status before starting manually."
                            self.finishAction(invalidate: true)
                            return
                        }
                        self.workspace.status = updated
                        self.recheck(.start, shown: updated)
                        return
                    }
                } else if start {
                    guard updated.generation == previous.generation,
                          updated.installed_executable_sha256 == previous.installed_executable_sha256,
                          updated.observed == .running, updated.desired_running, !updated.pending_installation else {
                        throw MenuError.message("Argus Prime couldn’t confirm that this service started. Refresh status before retrying.")
                    }
                } else {
                    guard updated.login_pending == nil, updated.login_enabled == (previous.nextLoginOperation == .enable) else {
                        throw MenuError.message("Check the Start at login setting before trying again.")
                    }
                    if self.workspace.loginRecovery != nil { self.workspace.startFailure = nil }
                    self.notice = "Login preference saved. Current work is unchanged."
                }
            } catch MenuError.message(let message, true) {
                self.workspace.startFailure = (previous.generation, message, true)
            } catch WorkspaceProblem.usualFolderChanged {
                self.invalidateObservation(.usualFolderChanged)
                self.finishAction()
                return
            } catch {
                if install || error is InstallationFailure {
                    self.workspace.installFailure = error as? InstallationFailure ?? InstallationFailure(error.localizedDescription)
                    self.notice = ""
                } else if start {
                    self.workspace.startFailure = (previous.generation, error.localizedDescription, false)
                } else {
                    self.notice = error.localizedDescription
                }
            }
            self.finishAction(invalidate: true)
        }
    }

    private func finishAction(invalidate: Bool = false) {
        workspace.starting = false
        workspace.installing = false
        workspace.settingUp = false
        workspace.busy = false
        if invalidate { holdInstallation("Checking installation…") }
        rebuildMenu()
        poll()
    }

    @objc private func stop() {
        if let editing = ChangesWindow.editing { editing.makeKeyAndOrderFront(nil); return }
        guard workspace.canStop, !busy, !workspace.settingUp, !shuttingDown, !desktop.busy,
              desktop.confirmation == nil, desktop.flushForms(),
              let runner, let identity, identity.data_dir == selectedRoot else { return }
        requestShutdown(runner, identity, terminating: nil)
    }

    @objc private func refresh() {
        guard !shuttingDown else { return }
        generation += 1
        forceWorkspace = workspaceVisible
        guard !busy else { return }
        cancelReads()
        if identity != nil { notice = "" }
        checkNotificationAccess()
        poll()
    }
    @objc private func showDiagnostics() {
        guard let identity else { return }
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: identity.diagnostics)])
    }
    @objc private func showChats() {
        guard !shuttingDown, !busy, !desktop.busy, desktop.confirmation == nil, desktop.terminalOwner.isEmpty else { return }
        presentWorkspace()
        if desktop.page != .chat { desktop.showChats(project: "") }
    }

    @objc private func quit() {
        NSApplication.shared.terminate(nil)
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !shuttingDown, window?.attachedSheet == nil else { return .terminateCancel }
        if let editing = ChangesWindow.editing {
            editing.makeKeyAndOrderFront(nil)
            return .terminateCancel
        }
        guard !desktop.busy, !workspace.busy, !workspace.settingUp else {
            presentWorkspace()
            notice = "Wait for the current action to finish, then quit again."
            return .terminateCancel
        }
        guard desktop.flushForms() else { presentWorkspace(); return .terminateCancel }
        guard let runner, let identity else {
            return confirmAppOnlyQuit("Argus Prime couldn’t identify the selected service") ? .terminateNow : .terminateCancel
        }
        requestShutdown(runner, identity, terminating: sender)
        return .terminateLater
    }

    private func confirmAppOnlyQuit(_ title: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = "Quitting this app leaves any running service and chat CLIs alone. It won’t change the data folder selection." +
            (desktop.hasDraft ? " You’ll lose unsaved changes." : "")
        alert.addButton(withTitle: "Keep open")
        alert.addButton(withTitle: "Quit app only")
        return alert.runModal() == .alertSecondButtonReturn
    }

    private func requestShutdown(_ runner: CommandRunner, _ identity: InstanceIdentity, terminating sender: NSApplication?) {
        desktop.chatKeyboard?.handBack()
        cancelReads()
        workspace.slack.invalidate(reset: false)
        workspace.shutdown = .checking
        rebuildMenu()
        runner.previewStop(identity, selection: folderSelection) { [weak self] result in
            guard let self else { sender?.reply(toApplicationShouldTerminate: false); return }
            guard self.identity?.instance_key == identity.instance_key,
                  !self.desktop.busy, self.desktop.confirmation == nil else {
                self.resumeAfterShutdown()
                sender?.reply(toApplicationShouldTerminate: false)
                return
            }
            if case .failure(let error) = result, case .usualFolderChanged? = error as? WorkspaceProblem {
                self.refuseShutdownForSelection(sender)
                return
            }
            let preview = try? result.get()
            if let sender, self.workspace.incompatibleDatabase, !self.workspace.stopUnconfirmed,
               preview?.status.offlineWithoutStartRequest == true {
                let quit = self.confirmAppOnlyQuit("This version can’t verify shutdown for the old data folder")
                if !quit { self.resumeAfterShutdown() }
                sender.reply(toApplicationShouldTerminate: quit)
                return
            }
            guard self.confirmShutdown(preview?.impact ?? .unknown, chats: preview?.chats, quitting: sender != nil) else {
                self.resumeAfterShutdown()
                sender?.reply(toApplicationShouldTerminate: false)
                return
            }
            self.stopService(runner, identity, terminating: sender)
        }
    }

    private func confirmShutdown(_ impact: StopImpact, chats: Int?, quitting: Bool) -> Bool {
        var details: [String] = []
        if let chats {
            if chats > 0 {
                details.append("Open or unverified chats · \(chats). Stopping ends their CLIs. Unsent input can be lost. Saved recordings stay on this Mac. No chat will restart automatically.")
            }
        } else {
            details.append("Argus Prime couldn’t verify the open chat count. Stopping can end live chats and lose unsent input.")
        }
        var affected = ""
        let verifying = !quitting && workspace.needsStopVerification
        if verifying {
            details.append("This checks that the service has exited. If it restarted, this will stop it and may interrupt agents and checks.")
        }
        switch impact {
        case .active(let names):
            details.append("Stopping can interrupt agents and checks for the items below.")
            affected = names
        case .unknown:
            details.append("Argus Prime couldn’t check for active work. Stopping the service can interrupt agents and checks.")
        case .idle: break
        }
        let discard = quitting && desktop.hasDraft
        if discard { details.append("Unsaved edits will be lost. Locally saved drafts stay on this Mac.") }
        if !quitting && desktop.hasDraft {
            details.append("Open edits become read-only when the service stops. Save or copy them first.")
        }
        if desktop.pending != nil {
            details.append("A saved request has an unknown outcome. Stopping cannot undo it. Check the workspace before repeating it.")
        }
        guard !details.isEmpty else { return true }
        if quitting { details.append("Closing the window instead leaves the service running.") }
        let alert = NSAlert()
        alert.messageText = verifying ? "Verify that the service stopped?" : (quitting ? "Stop the service and quit?" : "Stop the service?")
        alert.informativeText = details.joined(separator: "\n\n")
        if !affected.isEmpty {
            let list = NSScrollView(frame: NSRect(x: 0, y: 0, width: 420, height: 144))
            list.hasVerticalScroller = true
            let tickets = NSTextView(frame: list.contentView.bounds)
            tickets.string = affected
            tickets.isEditable = false
            tickets.isVerticallyResizable = true
            tickets.autoresizingMask = [.width]
            tickets.textContainer?.widthTracksTextView = true
            tickets.setAccessibilityLabel("Affected tickets and background work")
            list.documentView = tickets
            alert.accessoryView = list
        }
        alert.addButton(withTitle: discard ? "Keep editing" : (verifying ? "Cancel" : "Keep running"))
        let stop = verifying ? "Verify stop" : (quitting ? "Stop work and quit" : "Stop service")
        let discardAndStop = quitting ? "Discard, stop service and quit" : "Discard and stop service"
        alert.addButton(withTitle: discard ? discardAndStop : stop).hasDestructiveAction = true
        return alert.runModal() == .alertSecondButtonReturn
    }

    private func resumeAfterShutdown() {
        workspace.shutdown = nil
        rebuildMenu()
        poll()
    }

    private func refuseShutdownForSelection(_ sender: NSApplication?) {
        invalidateObservation(.usualFolderChanged)
        if let sender {
            let quit = confirmAppOnlyQuit("Argus Prime couldn’t verify the usual data folder. No Stop request was sent.")
            if !quit { resumeAfterShutdown() }
            sender.reply(toApplicationShouldTerminate: quit)
        } else {
            let alert = NSAlert()
            alert.messageText = "Argus Prime didn’t send a Stop request"
            alert.informativeText = WorkspaceProblem.usualFolderChanged.localizedDescription
            alert.runModal()
            resumeAfterShutdown()
        }
    }

    private func stopService(_ runner: CommandRunner, _ identity: InstanceIdentity, terminating sender: NSApplication?) {
        workspace.shutdown = .stopping
        notice = ""
        rebuildMenu()
        // The CLI's quit waits for the service to exit. Only AppKit's reply
        // closes the desktop app, so the menu's Stop action can stay open.
        runner.run(identity, selection: folderSelection, arguments: ["quit"], decode: { data in
            struct Receipt: Decodable { let instance_key: String; let stopped: Bool }
            let receipt = try JSONDecoder().decode(Receipt.self, from: data)
            guard receipt.instance_key == identity.instance_key, receipt.stopped else { throw WorkspaceProblem.changed }
        }) { [self] result in
            guard self.identity?.instance_key == identity.instance_key, self.identity?.data_dir == identity.data_dir else {
                resumeAfterShutdown()
                sender?.reply(toApplicationShouldTerminate: false)
                return
            }
            switch result {
            case .success:
                if let sender { sender.reply(toApplicationShouldTerminate: true); return }
                suspendWorkspace()
                workspace.status = nil
                workspace.startFailure = nil
                workspace.stopUnconfirmed = false
                resetAttention()
                workspace.live = nil
                workspace.installationIssue = nil
            case .failure(let error):
                if case .usualFolderChanged? = error as? WorkspaceProblem {
                    refuseShutdownForSelection(sender)
                    return
                }
                let alert = NSAlert()
                alert.messageText = "Couldn’t confirm that the service stopped"
                alert.informativeText = error.localizedDescription + (sender == nil
                    ? "\n\nCheck the service status before trying again."
                    : "\n\nIf you quit the app now, the service and chat CLIs may keep running.")
                alert.addButton(withTitle: "Keep open")
                if sender != nil { alert.addButton(withTitle: "Quit app only") }
                if alert.runModal() == .alertSecondButtonReturn {
                    sender?.reply(toApplicationShouldTerminate: true)
                    return
                }
                workspace.stopUnconfirmed = true
                workspace.status = nil
                workspace.live = nil
                desktop.pollInterrupted()
                notice = "Checking service status. Shutdown is unconfirmed."
            }
            resumeAfterShutdown()
            sender?.reply(toApplicationShouldTerminate: false)
        }
    }

    private func checkNotificationAccess() {
        guard let key = preferenceKey, authorizationRequest == nil else { return }
        let selection = selectionGeneration
        let request = UUID()
        settingsRequest = request
        authorization = nil
        center.getNotificationSettings { [weak self] settings in
            let denied = settings.authorizationStatus == .denied
            let allowed = settings.authorizationStatus == .authorized || settings.authorizationStatus == .provisional
            DispatchQueue.main.async { [weak self] in
                guard let self, self.selectionGeneration == selection, self.preferenceKey == key,
                      self.settingsRequest == request, !self.shuttingDown else { return }
                if !allowed || self.needsAuthorizationBaseline {
                    if self.attention.gap() { self.persistLedger() }
                }
                self.needsAuthorizationBaseline = !allowed
                self.authorization = allowed
                self.workspace.notificationsDenied = denied
                self.rebuildMenu()
                if self.notificationsEnabled { self.poll() }
            }
        }
    }

    @objc private func notificationSettings() {
        guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.notifications"),
              NSWorkspace.shared.open(url) else {
            notice = "Open Notifications in System Settings or System Preferences and allow alerts for Argus Prime."
            return
        }
    }

    @objc private func toggleNotifications() {
        guard let key = preferenceKey, !busy, !shuttingDown, authorizationRequest == nil else { return }
        let selection = selectionGeneration
        let request = UUID()
        settingsRequest = request
        authorization = nil
        needsAuthorizationBaseline = true
        if attention.gap() { persistLedger() }
        if notificationsEnabled {
            UserDefaults.standard.set(false, forKey: key); rebuildMenu(); return
        }
        authorizationRequest = request
        center.requestAuthorization(options: [.alert, .sound]) { [weak self] allowed, error in
            let failed = error != nil
            DispatchQueue.main.async { [weak self] in
                guard let self, self.selectionGeneration == selection, self.preferenceKey == key,
                      self.authorizationRequest == request else { return }
                self.authorizationRequest = nil
                guard !self.shuttingDown else { return }
                UserDefaults.standard.set(allowed && !failed, forKey: key)
                self.attention.gap()
                self.persistLedger()
                self.workspace.notificationsDenied = !allowed && !failed
                self.notice = allowed ? "Notifications enabled for new items." : ""
                if failed { self.notice = "macOS could not finish the notification request." }
                self.rebuildMenu()
                self.checkNotificationAccess()
            }
        }
    }

    private func ledgerURL() throws -> URL {
        guard let identity else { throw MenuError.message("Choose a workspace first.") }
        let home = FileManager.default.homeDirectoryForCurrentUser
        var directory = home
        for component in ["Library", "Application Support"] {
            directory.appendPathComponent(component, isDirectory: true)
            if !FileManager.default.fileExists(atPath: directory.path) {
                try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            }
            let attrs = try FileManager.default.attributesOfItem(atPath: directory.path)
            guard attrs[.type] as? FileAttributeType == .typeDirectory,
                  (attrs[.ownerAccountID] as? NSNumber)?.uint32Value == getuid() else {
                throw MenuError.message("Notification storage has unexpected ownership or is a link.")
            }
        }
        let folder = try DesktopJournal(root: directory).menuDirectory(for: identity.instance_key)
        return folder.appendingPathComponent("ledger.json")
    }

    private func loadLedger() {
        do {
            let url = try ledgerURL()
            if FileManager.default.fileExists(atPath: url.path) {
                let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
                guard attrs[.type] as? FileAttributeType == .typeRegular,
                      (attrs[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
                      ((attrs[.size] as? NSNumber)?.intValue ?? Int.max) <= 1024 * 1024 else {
                    throw MenuError.message("Notification history cannot be safely read. Delivery is disabled for this launch.")
                }
                let ledger = try JSONDecoder().decode(BackgroundAttention.Ledger.self, from: Data(contentsOf: url))
                guard ledger.entries.count <= 512 else { throw MenuError.message("Notification history exceeds its bound.") }
                attention = BackgroundAttention(ledger: ledger)
            }
            ledgerReady = true
        } catch { ledgerReady = false; notice = error.localizedDescription }
    }

    @discardableResult private func persistLedger() -> Bool {
        guard ledgerReady else { return false }
        do {
            let url = try ledgerURL()
            try JSONEncoder().encode(attention.ledger).write(to: url, options: [.atomic])
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
            let file = try FileHandle(forWritingTo: url)
            try file.synchronize(); try file.close()
            let fd = Darwin.open(url.deletingLastPathComponent().path, O_RDONLY)
            guard fd >= 0 else { throw MenuError.message("Notification history directory cannot be synced.") }
            defer { Darwin.close(fd) }
            guard fsync(fd) == 0 else { throw MenuError.message("Notification history could not be saved durably.") }
            return true
        } catch { ledgerReady = false; notice = "Couldn’t save notification history. Alerts are off until you reopen Argus Prime."; return false }
    }

    private func reconcileNotifications() {
        let selection = selectionGeneration
        let request = UUID()
        reconciliationRequest = request
        center.getPendingNotificationRequests { [weak self] pending in
            let pendingIDs = pending.map(\.identifier)
            UNUserNotificationCenter.current().getDeliveredNotifications { [weak self] delivered in
                let ids = Set(pendingIDs + delivered.map { $0.request.identifier })
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.selectionGeneration == selection,
                          self.reconciliationRequest == request, !self.shuttingDown else { return }
                    self.attention.reconcile(ids)
                    self.persistLedger()
                }
            }
        }
    }

    private func deliver(_ delivery: BackgroundAttention.Delivery) {
        guard let identity, notificationsEnabled, authorization == true,
              workspace.live?.incarnation == delivery.incarnation else {
            if attention.complete(delivery, accepted: false) { persistLedger() }
            return
        }
        let selection = selectionGeneration
        let content = UNMutableNotificationContent()
        content.title = "Argus Prime needs your attention"
        content.body = "Open Argus Prime to review the current item. No action has been approved."
        content.sound = .default
        content.userInfo = ["instance_key": identity.instance_key, "attention_id": delivery.attention,
                            "episode_key": delivery.episode]
        center.add(UNNotificationRequest(identifier: delivery.requestID, content: content, trigger: nil)) { [weak self] error in
            let accepted = error == nil
            DispatchQueue.main.async { [weak self] in
                guard let self, self.selectionGeneration == selection,
                      self.attention.complete(delivery, accepted: accepted) else { return }
                self.persistLedger()
            }
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler completionHandler: @escaping () -> Void) {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else { completionHandler(); return }
        let request = response.notification.request
        let info = request.content.userInfo
        let activation: [String: String] = ["instance_key", "attention_id", "episode_key"].reduce(into: ["request": request.identifier]) {
            values, key in values[key] = info[key] as? String
        }
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.shuttingDown else { return }
            self.desktop.beginAlert()
            // The next poll may come after the person has moved on.
            var activation = activation
            activation["navigation"] = self.desktop.navigationID.uuidString
            self.pendingActivations.append(activation)
            if self.identity != nil { self.poll() }
        }
        completionHandler()
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification, withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .sound])
    }

    private func declineActivation() {
        guard let activation = waitingActivation else { return }
        waitingActivation = nil
        if activation.navigation == desktop.navigationID { desktop.declineAlert() }
    }

    private func openActivation(_ activation: [String: String]) {
        // The person has moved on since this tap, so it can't take the window or their newer click.
        guard activation["navigation"] == desktop.navigationID.uuidString else { return }
        desktop.beginAlert()
        forceWorkspace = true
        defer { presentWorkspace() }
        guard let identity, ledgerReady, activation["instance_key"] == identity.instance_key,
              let attention = activation["attention_id"], !attention.isEmpty, attention.utf8.count <= 512,
              let episode = activation["episode_key"], episode.range(of: "^v1:[a-f0-9]{64}$", options: .regularExpression) != nil,
              let record = self.attention.ledger.entries[episode], record.attention == attention, record.episode == episode,
              record.state != .baseline, record.state != .failed,
              record.requestID == activation["request"],
              record.requestID == BackgroundAttention.requestID(instanceKey: identity.instance_key, episode: episode),
              let boot = record.incarnation, !boot.isEmpty, let hash = record.targetHash else {
            desktop.declineAlert()
            rebuildMenu()
            return
        }
        waitingActivation = DesktopActivation(identity: DesktopIdentity(instanceKey: identity.instance_key, incarnation: boot),
                                              attentionID: attention, episode: episode, targetHash: hash,
                                              navigation: desktop.navigationID)
    }
}

#if !AGENTPANE_SLACK_FIXTURE
@main
private struct MenuMain {
    @MainActor static func main() {
        let application = NSApplication.shared
        let controller = MenuController()
        application.delegate = controller
        application.setActivationPolicy(.regular)
        withExtendedLifetime(controller) { application.run() }
    }
}
#endif
