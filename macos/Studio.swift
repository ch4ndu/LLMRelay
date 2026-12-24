import SwiftUI

enum StudioPalette: String, CaseIterable {
    case honey = "Honey and slate"
    case clay = "Clay and sage"
    case forest = "Sand and forest"
    case mist = "Mist and ink"
    case rose = "Rose and plum"
    case paper = "Paper and amber"

    func colors(dark: Bool) -> StudioColors {
        switch (self, dark) {
        case (.honey, false): return StudioColors(dark, decision: 0xf2dfae, accent: 0x45618a, running: 0x5a9391, canvas: 0xf4f3ef)
        case (.honey, true): return StudioColors(dark, decision: 0x4e422a, accent: 0xaac9f7, running: 0x80c5c5, canvas: 0x191e25)
        case (.clay, false): return StudioColors(dark, decision: 0xedcdbb, accent: 0x4f6b58, running: 0x86a58d, canvas: 0xf6f1eb)
        case (.clay, true): return StudioColors(dark, decision: 0x56392d, accent: 0xacd9b8, running: 0x98c6a2, canvas: 0x221e1d)
        case (.forest, false): return StudioColors(dark, decision: 0xe8dcbf, accent: 0x2f5d50, running: 0x6c96b0, canvas: 0xf1f2ed)
        case (.forest, true): return StudioColors(dark, decision: 0x48412d, accent: 0x9ad5bb, running: 0x9abada, canvas: 0x17211e)
        case (.mist, false): return StudioColors(dark, decision: 0xd5e2ee, accent: 0x2b3b50, running: 0x76a58a, canvas: 0xf2f4f7)
        case (.mist, true): return StudioColors(dark, decision: 0x30455b, accent: 0xb2cee8, running: 0x97d1b0, canvas: 0x171f29)
        case (.rose, false): return StudioColors(dark, decision: 0xebd0d3, accent: 0x6a4a63, running: 0x6f9a9b, canvas: 0xf6f2f3)
        case (.rose, true): return StudioColors(dark, decision: 0x533743, accent: 0xe1b5d6, running: 0x91c1bf, canvas: 0x231c23)
        case (.paper, false): return StudioColors(dark, decision: 0xffffff, accent: 0x33363b, running: 0x5f9490, canvas: 0xf5f5f3, amber: true)
        case (.paper, true): return StudioColors(dark, decision: 0x282a30, accent: 0xdee1e8, running: 0x89c4bb, canvas: 0x191b1f, amber: true)
        }
    }
}

private func rgb(_ value: Int) -> Color {
    Color(.sRGB, red: Double(value >> 16) / 255, green: Double(value >> 8 & 255) / 255, blue: Double(value & 255) / 255)
}

struct StudioColors {
    let canvas, text, muted, paper, stroke, accent, ink, soft: Color
    let good, goodFill, warning, warningFill, bad: Color
    let decision, running, selection: Color
    let decisionDot: Color?
    var nav: Color { canvas }
    var navText: Color { muted }
    var active: Color { soft }
    var heading: Color { text }

    init(_ dark: Bool, decision: Int, accent: Int, running: Int, canvas: Int, amber: Bool = false) {
        self.decision = rgb(decision)
        self.running = rgb(running)
        self.canvas = rgb(canvas)
        self.accent = rgb(accent)
        decisionDot = amber ? rgb(0xc98a2b) : nil
        selection = rgb(dark ? 0xaac9f7 : 0x365b85)
        text = rgb(dark ? 0xf5f5f6 : 0x191c24)
        muted = rgb(dark ? 0xc6cbd5 : 0x464951)
        ink = rgb(dark ? 0x101521 : 0xffffff)
        paper = rgb(dark ? 0x15181e : 0xffffff)
        stroke = rgb(dark ? 0x474c55 : 0xd8dae0)
        soft = rgb(dark ? 0x292e37 : 0xedeff3)
        good = rgb(dark ? 0x96daba : 0x196245)
        goodFill = rgb(dark ? 0x213b31 : 0xe4f4ec)
        warning = rgb(dark ? 0xf6b899 : 0x873e24)
        warningFill = rgb(dark ? 0x3c2b29 : 0xf9ede9)
        bad = rgb(dark ? 0xffa5ac : 0xa52d39)
    }
}

struct StudioStyle {
    let colors: StudioColors
    let compact: Bool
    let increased: Bool
    var border: Color { increased ? colors.muted : colors.stroke }
    var muted: Color { increased ? colors.text : colors.muted }
    var row: CGFloat { compact ? 32 : 40 }
    var gap: CGFloat { compact ? 8 : 14 }
    var inset: CGFloat { compact ? 12 : 20 }
    var title: Font { .system(size: compact ? 22 : 26, weight: .bold) }
}

private enum StudioKey: EnvironmentKey {
    static let defaultValue = StudioStyle(colors: StudioPalette.honey.colors(dark: false), compact: false, increased: false)
}

extension EnvironmentValues {
    var studio: StudioStyle {
        get { self[StudioKey.self] }
        set { self[StudioKey.self] = newValue }
    }
}

private struct StudioRoot: ViewModifier {
    @AppStorage("workspacePalette") private var palette = StudioPalette.honey.rawValue
    @AppStorage("workspaceSpacing") private var spacing = "comfortable"
    @AppStorage("workspaceAppearance") private var appearance = "system"
    @Environment(\.colorScheme) private var system
    @Environment(\.colorSchemeContrast) private var contrast

    func body(content: Content) -> some View {
        let scheme = appearance == "dark" ? ColorScheme.dark : appearance == "light" ? .light : system
        let colors = (StudioPalette(rawValue: palette) ?? .honey).colors(dark: scheme == .dark)
        let style = StudioStyle(colors: colors, compact: spacing == "compact", increased: contrast == .increased)
        content.environment(\.studio, style).environment(\.colorScheme, scheme)
            .accentColor(colors.accent).background(colors.canvas)
            .onAppear {
                if StudioPalette(rawValue: palette) == nil { palette = StudioPalette.honey.rawValue }
            }
    }
}

private struct StudioCard: ViewModifier {
    @Environment(\.studio) private var studio

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 15, style: .continuous)
        content.padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
            .background(studio.colors.paper, in: shape).overlay(shape.stroke(studio.border))
    }
}

extension View {
    func studioRoot() -> some View { modifier(StudioRoot()) }
    func studioCard() -> some View { modifier(StudioCard()) }
}

struct StudioAction: ButtonStyle {
    @Environment(\.studio) private var studio
    @Environment(\.isEnabled) private var enabled
    @Environment(\.isFocused) private var focused
    let style: DesktopActionStyle

    func makeBody(configuration: Configuration) -> some View {
        let colors = studio.colors
        let shape = RoundedRectangle(cornerRadius: 9, style: .continuous)
        let link = style == .navigation
        let primary = style == .primary && enabled
        let foreground = style == .destructive ? colors.bad : link ? colors.accent : primary ? colors.ink : colors.text
        configuration.label.font(.body.weight(.semibold))
            .foregroundColor(enabled ? foreground : studio.muted)
            .padding(.horizontal, link ? 2 : studio.compact ? 10 : 14)
            .frame(minHeight: studio.row)
            .background(link ? Color.clear : primary ? colors.accent : enabled ? colors.paper : colors.canvas, in: shape)
            .overlay(shape.stroke(link || primary ? .clear : studio.border))
            .overlay(shape.stroke(focused ? Color(nsColor: .keyboardFocusIndicatorColor) : .clear, lineWidth: 3))
            .contentShape(Rectangle()).opacity(configuration.isPressed ? 0.7 : 1)
    }
}

struct StudioBadge: View {
    enum Tone { case neutral, success, pending, error }
    @Environment(\.studio) private var studio
    let title: String
    let tone: Tone

    init(_ title: String, _ tone: Tone = .neutral) {
        self.title = title
        self.tone = tone
    }

    var body: some View {
        let c = studio.colors
        let color = tone == .success ? c.good : tone == .pending ? c.warning : tone == .error ? c.bad : c.accent
        Label(title, systemImage: tone == .success ? "checkmark.circle" : tone == .pending ? "clock" :
                tone == .error ? "exclamationmark.triangle" : "info.circle")
            .font(.callout.weight(.semibold)).foregroundColor(color)
            .padding(.horizontal, 10).padding(.vertical, 6)
            .background(tone == .success ? c.goodFill : tone == .pending ? c.warningFill :
                        tone == .error ? c.bad.opacity(0.09) : c.soft, in: Capsule())
    }
}

struct StudioDisclosure<Content: View>: View {
    @Environment(\.studio) private var studio
    @State private var expanded = false
    private let selection: Binding<Bool>?
    private let title: String
    private let content: () -> Content

    init(_ title: String, isExpanded: Binding<Bool>? = nil, @ViewBuilder content: @escaping () -> Content) {
        self.title = title
        selection = isExpanded
        self.content = content
    }

    var body: some View {
        let open = selection ?? $expanded
        VStack(alignment: .leading, spacing: 4) {
            Button { open.wrappedValue.toggle() } label: {
                HStack {
                    Text(verbatim: title).fontWeight(.semibold).multilineTextAlignment(.leading)
                    Spacer()
                    Image(systemName: open.wrappedValue ? "chevron.down" : "chevron.right").foregroundColor(studio.muted)
                }.frame(minHeight: studio.row).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityValue(open.wrappedValue ? "Expanded" : "Collapsed")
            if open.wrappedValue { content() }
        }
    }
}
