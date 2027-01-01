import SwiftUI

@MainActor
final class MacPreferences: ObservableObject {
    let store: MacSettings
    private let copyText: @MainActor (_ text: String, _ confirmation: String) -> String?
    @Published private(set) var appearance: StudioAppearance
    // Nil is the ordinary appearance, including for a missing or unknown saved value.
    @Published private(set) var reading: StudioReading?
    private static let readingKey = "workspaceReading"

    init(store: MacSettings, copyText: @escaping @MainActor (_ text: String, _ confirmation: String) -> String?) {
        self.store = store
        self.copyText = copyText
        appearance = store.studioAppearance
        reading = Self.savedReading(in: store)
    }

    private static func savedReading(in store: MacSettings) -> StudioReading? {
        store.string(forKey: readingKey).flatMap(StudioReading.init(rawValue:))
    }

    func select(reading: StudioReading?) {
        if let reading { store.set(reading.rawValue, forKey: Self.readingKey) }
        else { store.removeObject(forKey: Self.readingKey) }
        reload()
    }

    func reload() {
        appearance = store.studioAppearance
        reading = Self.savedReading(in: store)
    }

    // Window chrome and sheets follow the app appearance, not the SwiftUI color scheme.
    func applyMode() {
        let scheme = ColorScheme(mode: store.string(forKey: "workspaceAppearance"), reading: reading)
        let name: NSAppearance.Name? = scheme.map { $0 == .dark ? .darkAqua : .aqua }
        guard NSApp.appearance?.name != name else { return }
        NSApp.appearance = name.flatMap { NSAppearance(named: $0) }
    }

    func select(brand: StudioBrand) { save(brand.rawValue, key: "workspaceBrand") }
    func select(palette: StudioPalette) { save(palette.rawValue, key: "workspacePalette") }
    func select(icon: AppIcon) { save(icon.rawValue, key: "workspaceIcon") }

    // The variant names where the text went. A nil result means nothing was copied.
    @discardableResult
    func copy(_ text: String, confirmation: String = "Copied") -> String? { copyText(text, confirmation) }

    private func save(_ value: String, key: String) {
        store.set(value, forKey: key)
        appearance = store.studioAppearance
    }
}

extension View {
    @MainActor func sessionPreferences(_ preferences: MacPreferences) -> some View {
        environmentObject(preferences).settingsStore(preferences.store)
    }
}
