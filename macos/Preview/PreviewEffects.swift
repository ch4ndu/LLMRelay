@MainActor
final class PreviewEffects {
    nonisolated static let makeWatchConnection: WatchConnectionFactory = { nil }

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
