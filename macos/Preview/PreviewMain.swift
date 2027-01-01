import AppKit
import Combine
import CryptoKit
import Foundation

struct PreviewBuild {
    enum Problem: LocalizedError {
        case identity, metadata(String), routes

        var errorDescription: String? {
            switch self {
            case .identity: return "This is not a Preview bundle. Build Preview again."
            case .metadata(let key): return "The Preview build has a missing or invalid \(key) value. Build Preview again."
            case .routes: return "The Preview examples are missing or don’t match this build. Build Preview again."
            }
        }
    }

    let label: SessionLabel
    let routes: Data

    init(bundle: Bundle) throws {
        guard bundle.bundleIdentifier == "com.agentpane.preview" else { throw Problem.identity }
        guard let url = bundle.url(forResource: "routes", withExtension: "json"),
              let routes = try? Data(contentsOf: url) else { throw Problem.routes }
        try self.init(info: bundle.infoDictionary ?? [:], routes: routes)
    }

    init(info: [String: Any], routes: Data) throws {
        func digest(_ key: String, length: Int) throws -> String {
            guard let text = info[key] as? String, text.utf8.count == length,
                  text.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
                throw Problem.metadata(key)
            }
            return text
        }
        let revision = try digest("AgentPanePreviewRevision", length: 40)
        let expected = try digest("AgentPanePreviewRoutesSHA256", length: 64)
        let changesKey = "AgentPanePreviewLocalChanges"
        // Bridging would also accept the integers 0 and 1.
        guard let value = info[changesKey], CFGetTypeID(value as CFTypeRef) == CFBooleanGetTypeID(),
              let localChanges = value as? Bool else { throw Problem.metadata(changesKey) }
        guard SHA256.hash(data: routes).map({ String(format: "%02x", $0) }).joined() == expected else { throw Problem.routes }
        self.routes = routes
        label = SessionLabel(name: "Preview", status: "Preview · Simulated",
                             revision: String(revision.prefix(7)) + (localChanges ? " + local changes" : ""),
                             fullRevision: "Revision " + revision + (localChanges ? " · Includes local changes" : ""))
    }
}

@MainActor
final class PreviewSession: NSObject, NSMenuItemValidation {
    let controller: MenuController
    weak var application: PreviewApplication?
    private(set) var retired = false
    private let settings: PreviewSettings
    private let journal: PreviewJournal
    private let effects: PreviewEffects
    private var readingItems: [(item: NSMenuItem, reading: StudioReading?)] = []
    private var appearanceObservation: AnyCancellable?

    init(build: PreviewBuild) throws {
        let snapshot = try PreviewSnapshot(routes: build.routes, origin: Date(), incarnation: UUID())
        let settings = PreviewSettings()
        let effects = try PreviewEffects(snapshot: snapshot, settings: settings, label: build.label)
        let journal = PreviewJournal(identity: snapshot.identity)
        self.settings = settings
        self.effects = effects
        self.journal = journal
        controller = makeMenuDelegate(preferences: effects.preferences, journal: journal, admission: effects.admit(_:for:),
                                      makeWatchConnection: PreviewEffects.makeWatchConnection, source: effects.source)
        super.init()
    }

    func start() {
        controller.startMenuSession()
        guard let menu = NSApp.mainMenu?.items.first?.submenu else { return }
        let item = NSMenuItem(title: "Reset Preview", action: #selector(reset), keyEquivalent: "")
        item.target = self
        menu.insertItem(item, at: max(0, menu.numberOfItems - 1))
        let choices: [(title: String, reading: StudioReading?)] = [
            ("Ordinary Appearance", nil), ("Folio Dark, 13 pt Text", .folio13), ("Folio Dark, 15 pt Text", .folio15)
        ]
        for choice in choices {
            let readingItem = NSMenuItem(title: choice.title, action: #selector(chooseReading(_:)), keyEquivalent: "")
            readingItem.target = self
            menu.insertItem(readingItem, at: menu.index(of: item))
            readingItems.append((readingItem, choice.reading))
        }
        menu.insertItem(.separator(), at: menu.index(of: item))
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        let current = application?.canReset(self) == true
        guard menuItem.action == #selector(chooseReading(_:)) else { return current }
        let choice = readingItems.first { $0.item === menuItem }
        menuItem.state = choice.map { $0.reading == effects.preferences.reading } == true ? .on : .off
        return current && choice != nil
    }

    @objc private func reset() { application?.reset(self) }

    @objc private func chooseReading(_ sender: NSMenuItem) {
        guard application?.canReset(self) == true,
              let choice = readingItems.first(where: { $0.item === sender }) else { return }
        show(choice.reading)
    }

    private func show(_ reading: StudioReading?) {
        effects.preferences.reading = reading
        applyAppearance()
        // Changing Mode in Settings replaces the app appearance, so window chrome needs it restored.
        appearanceObservation = reading == nil ? nil : NSApp.publisher(for: \.effectiveAppearance)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.applyAppearance() }
    }

    private func applyAppearance() {
        let mode = effects.preferences.reading == nil ? settings.string(forKey: "workspaceAppearance") : "dark"
        let name: NSAppearance.Name? = mode == "dark" ? .darkAqua : mode == "light" ? .aqua : nil
        guard NSApp.appearance?.name != name else { return }
        NSApp.appearance = name.flatMap { NSAppearance(named: $0) }
    }

    func retire() {
        guard !retired else { return }
        retired = true
        controller.retire()
        effects.retire()
        journal.invalidate()
        settings.invalidate()
        if effects.preferences.reading != nil { show(nil) }
        Task { [effects] in await effects.invalidate() }
    }
}

@MainActor
final class PreviewApplication: NSObject, NSApplicationDelegate {
    private let build: PreviewBuild
    private(set) var session: PreviewSession
    private var replacing = false

    init(build: PreviewBuild) throws {
        self.build = build
        session = try PreviewSession(build: build)
        super.init()
        session.application = self
        // The session controller becomes the application delegate, so quitting is observed separately.
        NotificationCenter.default.addObserver(self, selector: #selector(willTerminate(_:)),
                                               name: NSApplication.willTerminateNotification, object: nil)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.dockTile.badgeLabel = build.label.name
        present()
    }

    @objc private func willTerminate(_ notification: Notification) { session.retire() }

    private func present() {
        NSApp.delegate = session.controller
        session.start()
    }

    func canReset(_ requested: PreviewSession) -> Bool {
        requested === session && !requested.retired && !replacing && NSApp.modalWindow == nil
    }

    func reset(_ requested: PreviewSession) {
        guard canReset(requested) else { return }
        replacing = true
        defer { replacing = false }
        do {
            // A failed seed must leave the current session usable.
            let next = try PreviewSession(build: build)
            next.application = self
            requested.retire()
            session = next
            present()
        } catch {
            requested.controller.report("Couldn’t reset this Preview. The current session is unchanged.")
        }
    }
}

#if !AGENTPANE_PREVIEW_FIXTURE
@main
private struct PreviewMain {
    @MainActor static func main() {
        do {
            let build = try PreviewBuild(bundle: .main)
            let application = NSApplication.shared
            let owner = try PreviewApplication(build: build)
            application.delegate = owner
            application.setActivationPolicy(.regular)
            withExtendedLifetime(owner) { application.run() }
        } catch {
            FileHandle.standardError.write(Data((error.localizedDescription + "\n").utf8))
            exit(EX_CONFIG)
        }
    }
}
#endif
