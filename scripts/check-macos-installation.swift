import Foundation

private actor InstallationSecrets: SlackSecretStore {
    func read(_ instance: String, interactive: Bool) async throws -> URL {
        preconditionFailure("Installation checks must not read Slack secrets")
    }

    func save(_ url: URL, instance: String) async throws {
        preconditionFailure("Installation checks must not save Slack secrets")
    }

    func remove(_ instance: String) async throws {
        preconditionFailure("Installation checks must not remove Slack secrets")
    }
}

@MainActor
func verifyBackgroundInstallation() async throws {
    verifyAppearanceRestoration()
    let files = FileManager.default
    let base = "/private/tmp/agentpane-install-\(UUID().uuidString)"
    try files.createDirectory(atPath: base, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    defer { try? files.removeItem(atPath: base) }

    let root = base + "/data"
    let key = desktopDigest(root)
    let database = root + "/state/agentpane.sqlite3"
    let service = base + "/Library/Application Support/AgentPane/Services/" + key
    let login = base + "/Library/LaunchAgents"
    let loginFile = login + "/com.agentpane.service.\(key).plist"
    let generation = UUID().uuidString
    let directory = service + "/" + generation
    let manifest = service + "/current.json"
    let executable = directory + "/agentpane"
    let plist = directory + "/start.plist"
    try files.createDirectory(atPath: root + "/state", withIntermediateDirectories: true)
    try files.createDirectory(atPath: directory, withIntermediateDirectories: true)
    for path in [database, manifest, executable, plist] {
        try Data("fixture".utf8).write(to: URL(fileURLWithPath: path))
    }

    let digest = desktopDigest("fixture")
    var reply: J = [
        "instance_key": .string(key), "data_dir": .string(root), "installed": true,
        "has_workspace_data": true, "login_enabled": false, "login_pending": .null,
        "desired_running": false, "pending_installation": false, "generation": .string(generation),
        "installed_executable_sha256": .string(digest),
        "paths": [
            "database": .string(database),
            "directories": [.string(service), .string(login), .string(directory)],
            "files": [.string(manifest), .string(service + "/pending.json"),
                      .string(loginFile), .string(executable), .string(plist)]
        ]
    ]
    let valid = try JSONEncoder().encode(reply)
    var withLogin = reply
    withLogin["login_enabled"] = true
    var recoveryReply = withLogin
    recoveryReply["desired_running"] = true
    recoveryReply["startup_state"] = "exited"
    let exited = try JSONEncoder().encode(recoveryReply)
    recoveryReply["startup_state"] = "not_loaded"
    let notLoaded = try JSONEncoder().encode(recoveryReply)
    recoveryReply["startup_state"] = "unavailable"
    let unavailable = try JSONEncoder().encode(recoveryReply)
    var pendingReply = withLogin
    pendingReply["login_pending"] = "disable"
    let pendingLogin = try JSONEncoder().encode(pendingReply)
    var installReply = withLogin
    installReply["pending_installation"] = true
    let pendingInstall = try JSONEncoder().encode(installReply)
    reply["installed_executable_sha256"] = .null
    let incomplete = try JSONEncoder().encode(reply)
    let online = ["installation"]
    let offline = online + ["--missing-endpoint"]
    let responses = [
        (online, valid), (online, valid), (online, valid),
        (online, incomplete), (online, valid), (offline, valid), (offline, try JSONEncoder().encode(withLogin)),
        (offline, exited), (offline, exited), (offline, notLoaded), (offline, notLoaded),
        (offline, unavailable), (offline, notLoaded),
        (offline, pendingLogin), (offline, pendingLogin), (offline, incomplete),
        (offline, pendingLogin), (offline, pendingLogin), (offline, pendingInstall), (offline, pendingInstall)
    ]
    let loads = Progress(totalUnitCount: Int64(responses.count))
    let holds = Progress(totalUnitCount: loads.totalUnitCount)
    let expectedHolds = Progress(totalUnitCount: loads.totalUnitCount)
    let elapsed = Progress(totalUnitCount: 120)
    let origin = DispatchTime.now()
    let policy = BackgroundInstallation(root: root, instanceKey: key, now: {
        origin + .seconds(Int(elapsed.completedUnitCount))
    }) { arguments, cancellation in
        dispatchPrecondition(condition: .notOnQueue(.main))
        let index = Int(loads.completedUnitCount)
        loads.completedUnitCount += 1
        precondition(!cancellation.isCancelled && holds.completedUnitCount == expectedHolds.completedUnitCount)
        precondition(responses.indices.contains(index) && responses[index].0 == arguments)
        return responses[index].1
    }
    defer { policy.cancel() }

    let suite = "agentpane.installation." + UUID().uuidString
    guard let defaults = UserDefaults(suiteName: suite) else {
        throw DesktopError.storage
    }
    defer { defaults.removePersistentDomain(forName: suite) }

    let slack = SlackAlerts(
        defaults: defaults,
        store: InstallationSecrets(),
        post: { _, _ in
            preconditionFailure("Installation checks must not post to Slack")
        },
        now: { Date(timeIntervalSince1970: 1_000) }
    )
    let workspace = WorkspaceModel(slack: slack)
    workspace.path = root
    let live = BackgroundControl.Status(instanceKey: key, dataDir: root, incarnation: UUID().uuidString, draining: false)
    workspace.live = live

    @MainActor @discardableResult
    func read(loads expected: Int64, holds required: Int64? = nil, force: Bool = false) async throws -> ServiceStatus {
        let endpoint = workspace.live
        let previous = workspace.status
        let priorHolds = holds.completedUnitCount
        expectedHolds.completedUnitCount = required ?? expected
        let result: Result<BackgroundInstallation.Facts, Error> = await withCheckedContinuation { continuation in
            policy.read(missingEndpoint: endpoint == nil, force: force, verifying: {
                holds.completedUnitCount += 1
                workspace.status = nil
                precondition(!workspace.canSetUpAndStart && !workspace.canInstall && !workspace.canStart
                             && !workspace.canChangeLogin)
                if endpoint != nil { precondition(workspace.observed == .running && workspace.canStop) }
            }) { continuation.resume(returning: $0) }
        }
        precondition(loads.completedUnitCount == expected && holds.completedUnitCount == expectedHolds.completedUnitCount)
        if previous?.canStop == true && holds.completedUnitCount == priorHolds {
            precondition(workspace.status == previous && workspace.canStop)
        }
        let status = try result.get().status(live: endpoint, bundledSHA256: digest.uppercased())
        workspace.status = status
        return status
    }

    let cold = try await read(loads: 1)
    precondition(cold.observed == .running && cold.incarnation == live.incarnation && workspace.canChangeLogin)
    for failure in [BackgroundControl.Failure.workspaceTooLarge, .incompatible] {
        workspace.clear(failure.problem)
        precondition(workspace.status == cold && workspace.live == live && workspace.canStop)
        guard let message = workspace.problem?.errorDescription else { preconditionFailure() }
        precondition(!message.isEmpty && message == failure.problem.errorDescription)
    }
    workspace.clear()
    try await read(loads: 1)
    let writer = try FileHandle(forWritingTo: URL(fileURLWithPath: database))
    try writer.write(contentsOf: Data("database changed in place".utf8))
    try writer.close()
    try Data().write(to: URL(fileURLWithPath: database + "-wal"))
    try files.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1)], ofItemAtPath: root)
    elapsed.completedUnitCount = 59
    try await read(loads: 1)
    elapsed.completedUnitCount = 60
    try await read(loads: 2)
    try Data("fixture".utf8).write(to: URL(fileURLWithPath: executable), options: .atomic)
    try await read(loads: 3)

    do {
        try await read(loads: 4, force: true)
        preconditionFailure("Accepted an installed generation without its digest")
    } catch WorkspaceProblem.invalid {
        precondition(workspace.status == nil && workspace.observed == .running && workspace.canStop)
    }
    try await read(loads: 5)
    workspace.live = nil
    var original = ServiceStatus(instance_key: key, data_dir: root, incarnation: nil, generation: nil,
                                 installed: false, login_enabled: false, login_pending: nil, desired_running: false,
                                 pending_installation: false, observed: .offline, startup_state: nil,
                                 installed_executable_sha256: nil, bundledSHA256: digest, has_workspace_data: false)
    precondition(original.canSetUpAndStart && original.startWarning == nil)
    var stopped = try await read(loads: 6)
    let start = ["start", "--expected-generation", generation, "--expected-sha256", digest]
    precondition(stopped.canStart && stopped.startWarning != nil)
    precondition(stopped.startArguments == start + ["--expected-login", "disabled", "--expected-workspace", "present"])
    precondition(!stopped.canContinueSetup(from: original), "Setup continued after workspace data appeared")

    var empty = stopped
    empty.has_workspace_data = false
    precondition(empty.canContinueSetup(from: original))
    precondition(empty.startArguments == start + ["--expected-login", "disabled", "--expected-workspace", "absent"])
    original.has_workspace_data = true
    precondition(original.startWarning != nil && stopped.canContinueSetup(from: original))
    precondition(!empty.canContinueSetup(from: original))
    empty.has_workspace_data = nil
    precondition(empty.startArguments == nil && !empty.canStart)

    stopped.bundledSHA256 = desktopDigest("changed bundle")
    precondition(stopped.needsUpdate && !stopped.canStart && stopped.startArguments == nil)
    try await read(loads: 6)

    try files.createDirectory(atPath: login, withIntermediateDirectories: false)
    try Data("fixture".utf8).write(to: URL(fileURLWithPath: loginFile))
    let manual = try await read(loads: 7)
    precondition(manual.canStart && !manual.canContinueSetup(from: original))
    precondition(manual.startArguments == start + ["--expected-login", "enabled", "--expected-workspace", "present"])

    try Data("start requested".utf8).write(to: URL(fileURLWithPath: manifest), options: .atomic)
    let firstExit = try await read(loads: 8)
    precondition(firstExit.startup_state == .exited && workspace.canStop)
    workspace.startFailure = (generation, "Fixture startup error", false)
    workspace.startupErrorExpanded = true
    let repeated = try await read(loads: 9, holds: 8)
    precondition(repeated == firstExit && workspace.canStop && workspace.startupErrorExpanded)
    let changedJob = try await read(loads: 10, holds: 8)
    precondition(changedJob.startup_state == .notLoaded && workspace.canStop)
    try await read(loads: 11, holds: 9, force: true)
    workspace.startFailure = (generation, "Fixture startup error", false)
    elapsed.completedUnitCount = 120
    let uncertain = try await read(loads: 12, holds: 10)
    precondition(uncertain.startup_state == .unavailable)
    try await read(loads: 13, holds: 11)
    precondition(workspace.startupErrorExpanded)
    workspace.startFailure = (generation, "Different error", false)
    precondition(!workspace.startupErrorExpanded)
    workspace.startupErrorExpanded = true
    workspace.startFailure = nil
    precondition(!workspace.startupErrorExpanded)

    try Data("login pending".utf8).write(to: URL(fileURLWithPath: manifest), options: .atomic)
    let loginChange = try await read(loads: 14, holds: 12)
    let stillPending = try await read(loads: 15, holds: 12)
    precondition(loginChange.login_pending == .disable && loginChange == stillPending)
    do {
        try await read(loads: 16, holds: 12)
        preconditionFailure("Reused pending evidence after a failed verification")
    } catch WorkspaceProblem.invalid {
        workspace.status = nil
    }
    try await read(loads: 17, holds: 13)
    policy.cancel()
    try await read(loads: 18, holds: 14)

    try Data("pending".utf8).write(to: URL(fileURLWithPath: service + "/pending.json"))
    let interrupted = try await read(loads: 19, holds: 15)
    let rechecked = try await read(loads: 20, holds: 15)
    precondition(interrupted.pending_installation && interrupted == rechecked && !rechecked.canStart)

    workspace.startFailure = (generation, "Fixture startup error", false)
    workspace.startupErrorExpanded = true
    workspace.path = base + "/another-folder"
    precondition(!workspace.startupErrorExpanded)

    let diagnostic = "agentpane: Login publication is unfinished. Finish the login change before starting.\n"
    guard let recovery = ServiceStatus.startRecoveryMessage(diagnostic) else { preconditionFailure() }
    precondition(recovery.lowercased().contains("login") && !recovery.contains("agentpane:")
                 && !recovery.contains("Login publication is unfinished."))
    precondition(ServiceStatus.startRecoveryMessage("agentpane: Could not verify login settings.\n") == nil)
    let extended = ServiceStatus.startRecoveryMessage(diagnostic + "fixture-only detail\n")
    precondition(extended == nil || extended == recovery)
}

private func verifyAppearanceRestoration() {
    let fresh = StudioAppearance([:])
    precondition(fresh.brand == .jade && fresh.dockResource == "SwitchboardJade")

    var saved = ["workspaceIcon": "Tide"]
    let iconOnly = StudioAppearance(saved)
    precondition(iconOnly.brand == .classic && iconOnly.palette == .honey && iconOnly.dockResource == "Tide")
    let paletteOnly = StudioAppearance(["workspacePalette": "Rose and plum"])
    precondition(paletteOnly.brand == .classic && paletteOnly.palette == .rose && paletteOnly.dockResource == "Flare")

    saved["workspacePalette"] = "Mist and ink"
    saved["workspaceBrand"] = "Vermilion"
    let branded = StudioAppearance(saved)
    precondition(branded.brand == .vermilion && branded.dockResource == "SwitchboardVermilion")
    saved["workspaceBrand"] = "Classic"
    let restored = StudioAppearance(saved)
    precondition(restored.palette == .mist && restored.dockResource == "Tide" && restored.artwork == .jade)

    saved["workspaceBrand"] = "Unknown"
    saved["workspacePalette"] = "Unknown"
    precondition(StudioAppearance(saved) == iconOnly)
    saved["workspaceIcon"] = "Unknown"
    precondition(StudioAppearance(saved) == fresh)
}
