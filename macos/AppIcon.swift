import SwiftUI

enum AppIcon: String, CaseIterable {
    case flare = "Flare"
    case ember = "Ember"
    case tide = "Tide"
    case grove = "Grove"
    case iris = "Iris"
    case porcelain = "Porcelain"

    @MainActor private static var images: [String: NSImage] = [:]

    @MainActor static func image(_ name: String, fileExtension: String) -> NSImage? {
        let key = name + "." + fileExtension
        if let image = images[key] { return image }
        guard let url = Bundle.main.url(forResource: name, withExtension: fileExtension),
              let image = NSImage(contentsOf: url), image.isValid else { return nil }
        image.isTemplate = false
        images[key] = image
        return image
    }

    @MainActor static func apply(_ choice: StudioAppearance) -> String? {
        let icon = image(choice.dockResource, fileExtension: "icns")
        NSApp.applicationIconImage = choice.brand == .jade ? nil : icon
        guard icon != nil, Artwork.scope.image(for: choice) != nil, Artwork.lookout.image(for: choice) != nil else {
            return "Some Argus Prime artwork is unavailable. Reinstall the app to restore the icons."
        }
        return nil
    }

    @MainActor static func menuSymbol(_ choice: StudioAppearance, stopping: Bool, needsAttention: Bool) -> NSImage? {
        guard let scope = Artwork.scope.image(for: choice) else { return nil }
        let size = NSSize(width: stopping || needsAttention ? 30 : 18, height: 18)
        let image = NSImage(size: size, flipped: false) { _ in
            scope.draw(in: NSRect(x: 0, y: 0, width: 18, height: 18))
            guard stopping || needsAttention else { return true }
            // Keep the badge separate from Scope so the shape survives a monochrome menu bar.
            let badge = NSRect(x: 21, y: 6, width: 7, height: 7)
            let path = stopping ? NSBezierPath(rect: badge) : NSBezierPath(ovalIn: badge)
            NSColor.white.setStroke()
            path.lineWidth = stopping ? 2 : 3.5
            path.stroke()
            NSColor.black.set()
            if stopping { path.fill() }
            else {
                path.lineWidth = 1.5
                path.stroke()
            }
            return true
        }
        image.isTemplate = false
        return image
    }

    enum Artwork: String {
        case scope = "ScopeDouble"
        case lookout = "Lookout"

        @MainActor func image(for choice: StudioAppearance) -> NSImage? {
            AppIcon.image(rawValue + choice.artwork.rawValue, fileExtension: "png")
        }
    }
}

@MainActor
struct StudioArtwork: View {
    @Environment(\.studio) private var studio
    let artwork: AppIcon.Artwork
    let size: CGFloat

    var body: some View {
        if let image = artwork.image(for: studio.appearance) {
            Image(nsImage: image).renderingMode(.original).resizable()
                .frame(width: size, height: size).accessibilityHidden(true)
        }
    }
}

@MainActor
struct AppIconPicker: View {
    @Binding var selection: AppIcon

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("App icon").font(.headline)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 76), spacing: 6)], spacing: 10) {
                ForEach(AppIcon.allCases, id: \.self) { icon in
                    Button { selection = icon } label: {
                        VStack(spacing: 3) {
                            if let image = AppIcon.image(icon.rawValue, fileExtension: "icns") {
                                Image(nsImage: image).renderingMode(.original).resizable().frame(width: 46, height: 46)
                            } else {
                                Text("Unavailable").font(.caption)
                            }
                            Text(icon.rawValue).font(.callout)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 4)
                        .overlay(RoundedRectangle(cornerRadius: 12)
                            .strokeBorder(selection == icon ? Color.accentColor : .clear, lineWidth: 2))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(icon.rawValue)
                    .accessibilityAddTraits(selection == icon ? .isSelected : [])
                }
            }
        }
    }
}
