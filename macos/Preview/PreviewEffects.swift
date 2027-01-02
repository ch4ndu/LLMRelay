import Foundation

// Replays fixed sample output. It opens no terminal and refuses everything except watching.
private final class PreviewWatchConnection: WatchConnection {
    func connect(_ identity: DesktopIdentity, complete: @escaping @MainActor @Sendable (Bool) -> Void) {
        Task { @MainActor in complete(true) }
    }

    func submit(_ commands: [J], complete: @escaping @MainActor @Sendable (Result<J, Error>) -> Void) {
        let result = Result { try Self.reply(commands) }
        Task { @MainActor in complete(result) }
    }

    func close() {}

    private static func reply(_ commands: [J]) throws -> J {
        guard commands.count == 1, let command = commands.first else { throw DesktopError.unsupported }
        if command["kind"] == "attach", command["view_only"] == true {
            return ["mode": "watch", "control_available": false]
        }
        guard command["kind"] == "attachment_transcript", let sequence = command["after_sequence"].number
        else { throw DesktopError.unsupported }
        return try PreviewSnapshot.watchPage(epoch: command["after_epoch"], after: sequence)
    }
}

@MainActor
final class PreviewEffects {
    nonisolated static let makeWatchConnection: WatchConnectionFactory = { PreviewWatchConnection() }

    let preferences: MacPreferences
    let slack: SlackAlerts
    private let label: SessionLabel
    private let copied = PreviewCopy()
    private let snapshot: PreviewSnapshot
    private let exchange: PreviewExchange
    private var bound: BoundWorkspace?

    init(snapshot: PreviewSnapshot, settings: MacSettings, label: SessionLabel) throws {
        self.label = label
        self.snapshot = snapshot
        exchange = try PreviewExchange(snapshot: snapshot)
        preferences = MacPreferences(store: settings) { [copied] text, _ in
            copied.keep(text) ? "Kept in this Preview only" : nil
        }
        slack = SlackAlerts(settingsOnly: settings)
    }

    var source: MenuSource {
        .bound(slack: slack, label: label) { [self] model in
            try Task.checkCancellation()
            guard model.identity == nil, !model.hasOpenWork, bound == nil else { throw DesktopError.stale }
            let client = try exchange.client(for: model)
            let observation = try BoundWorkspace(owner: model, client: client, status: snapshot.status,
                                                 attention: snapshot.attention, workspace: snapshot.workspace)
            bound = observation
            // Watch binds sample runs to this path. Nothing exists there.
            model.managedDataDirectory = snapshot.status.data_dir
            return observation
        }
    }

    func admit(_ intent: DesktopIntent, for model: DesktopModel) throws {
        try exchange.admit(intent, for: model)
    }

    func retire() {
        copied.invalidate()
        bound?.invalidate()
        exchange.retire()
    }

    func invalidate() async {
        retire()
        await exchange.invalidate()
    }
}
