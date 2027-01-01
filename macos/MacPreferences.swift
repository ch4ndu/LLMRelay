import SwiftUI

@MainActor
final class MacPreferences: ObservableObject {
    let store: MacSettings
    private let copyText: @MainActor (_ text: String, _ confirmation: String) -> String?
    @Published private(set) var appearance: StudioAppearance
    // Never saved, so every new session starts with the ordinary appearance.
    @Published var reading: StudioReading?

    init(store: MacSettings, copyText: @escaping @MainActor (_ text: String, _ confirmation: String) -> String?) {
        self.store = store
        self.copyText = copyText
        appearance = store.studioAppearance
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
