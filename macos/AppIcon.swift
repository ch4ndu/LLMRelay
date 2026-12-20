import SwiftUI

enum AppIcon: String, CaseIterable {
    case flare = "Flare"
    case ember = "Ember"
    case tide = "Tide"
    case grove = "Grove"
    case iris = "Iris"
    case porcelain = "Porcelain"

    var image: NSImage? { NSImage(named: NSImage.Name(rawValue + ".icns")) }

    @MainActor func apply() {
        NSApp.applicationIconImage = self == .flare ? nil : image
    }
}

struct AppIconPicker: View {
    @Binding var selection: AppIcon

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("App icon").font(.headline)
            HStack(spacing: 4) {
                ForEach(AppIcon.allCases, id: \.self) { icon in
                    if let image = icon.image {
                        Button { selection = icon } label: {
                            VStack(spacing: 3) {
                                Image(nsImage: image).resizable().frame(width: 46, height: 46)
                                    .overlay {
                                        if selection == icon {
                                            RoundedRectangle(cornerRadius: 12)
                                                .strokeBorder(Color.accentColor, lineWidth: 2)
                                        }
                                    }
                                Text(icon.rawValue).font(.caption).lineLimit(1)
                            }
                            .frame(maxWidth: .infinity)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(icon.rawValue)
                        .accessibilityAddTraits(selection == icon ? .isSelected : [])
                    }
                }
            }
            Text("Changes the Dock and sidebar icons. Finder always shows Flare.")
                .font(.caption).foregroundColor(.secondary)
        }
    }
}
