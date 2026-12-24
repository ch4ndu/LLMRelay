import SwiftUI

enum AppIcon: String, CaseIterable {
    case flare = "Flare"
    case ember = "Ember"
    case tide = "Tide"
    case grove = "Grove"
    case iris = "Iris"
    case porcelain = "Porcelain"

    var image: NSImage? { NSImage(named: NSImage.Name(rawValue + ".icns")) }

    static func menuSymbol(stopping: Bool, needsAttention: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 18), flipped: false) { _ in
            NSColor.black.set()
            let fold = NSBezierPath()
            fold.move(to: NSPoint(x: 1, y: 17))
            fold.line(to: NSPoint(x: 11, y: 9))
            fold.line(to: NSPoint(x: 1, y: 1))
            fold.line(to: NSPoint(x: 4, y: 9))
            fold.close()
            fold.fill()
            NSBezierPath(roundedRect: NSRect(x: 10, y: 2, width: 9, height: 2.5),
                         xRadius: 1, yRadius: 1).fill()
            let badge = NSRect(x: 13, y: 11, width: 6, height: 6)
            if stopping { NSBezierPath(roundedRect: badge, xRadius: 1, yRadius: 1).fill() }
            else if needsAttention { NSBezierPath(ovalIn: badge).fill() }
            return true
        }
        image.isTemplate = true
        return image
    }

    @MainActor func apply() {
        NSApp.applicationIconImage = self == .flare ? nil : image
    }
}

struct AppIconPicker: View {
    @Binding var selection: AppIcon

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("App icon").font(.headline)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 76), spacing: 6)], spacing: 10) {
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
                                Text(icon.rawValue).font(.callout)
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
            Text("Changes the Dock icon. Finder always shows Flare.")
                .font(.caption).foregroundColor(.secondary)
        }
    }
}
