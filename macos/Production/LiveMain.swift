import AppKit
import SwiftUI

typealias MacSettings = UserDefaults
typealias MacSetting<Value> = AppStorage<Value>

@MainActor
private enum LiveApplication {
    static let preferences = MacPreferences(store: .standard) { text, confirmation in
        NSPasteboard.general.clearContents()
        return NSPasteboard.general.setString(text, forType: .string) ? confirmation : nil
    }
}

// Detached windows have their own hosting controller and no inherited environment.
@MainActor
@propertyWrapper
struct WindowPreferences: DynamicProperty {
    @ObservedObject private var preferences = LiveApplication.preferences

    var wrappedValue: MacPreferences { preferences }
}

extension UserDefaults {
    var studioAppearance: StudioAppearance {
        // Registered defaults and launch arguments do not indicate an earlier installation.
        let domain = Bundle.main.bundleIdentifier.flatMap { persistentDomain(forName: $0) }
        return StudioAppearance(domain ?? [:])
    }
}

extension View {
    func settingsStore(_ store: MacSettings) -> some View {
        defaultAppStorage(store)
    }
}

#if !AGENTPANE_SLACK_FIXTURE
@main
private struct MenuMain {
    @MainActor static func main() {
        let application = NSApplication.shared
        let preferences = LiveApplication.preferences
        let journal = LiveJournal(home: FileManager.default.homeDirectoryForCurrentUser)
        let slack = SlackAlerts(defaults: preferences.store, store: SlackKeychain.shared,
                                post: SlackWebhook.send, now: Date.init)
        let source = MenuSource.service(slack: slack, alerts: LiveAlerts(journal: journal),
                                        makeRunner: { _ in try CommandRunner() })
        let controller = makeMenuDelegate(preferences: preferences, journal: journal,
                                          admission: { _, _ in }, makeWatchConnection: { TerminalSocket() },
                                          source: source)
        application.delegate = controller
        application.setActivationPolicy(.regular)
        withExtendedLifetime(controller) { application.run() }
    }
}
#endif
