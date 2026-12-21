import SwiftUI

enum StudioPalette: String, CaseIterable {
    case studio = "Studio", relay = "Relay", desk = "Desk"

    func colors(dark: Bool) -> StudioColors {
        switch (self, dark) {
        case (.studio, false):
            return StudioColors(canvas: 0xf7f6f2, text: 0x242522, muted: 0x67685f, paper: 0xffffff, stroke: 0xe3e2dc,
                accent: 0xbd3f15, ink: 0xffffff, soft: 0xfff0e6, nav: 0x222725, navText: 0xcbcfc9, active: 0x393e3c,
                heading: 0xffffff, good: 0x187552, goodFill: 0xe4f4ec, warning: 0x8f5712, warningFill: 0xfff3d9, bad: 0xad342a)
        case (.studio, true):
            return StudioColors(canvas: 0x1c1b1a, text: 0xf8f1e8, muted: 0xbdb4ac, paper: 0x282623, stroke: 0x443e39,
                accent: 0xff9b6e, ink: 0x341907, soft: 0x432f23, nav: 0x141917, navText: 0xc2ccc6, active: 0x313d38,
                heading: 0xf8f7ed, good: 0x88dfb5, goodFill: 0x213b31, warning: 0xfbd083, warningFill: 0x403423, bad: 0xff9c90)
        case (.relay, false):
            return StudioColors(canvas: 0xf1f6f7, text: 0x122c35, muted: 0x4d626e, paper: 0xffffff, stroke: 0xd3e2e6,
                accent: 0x006b58, ink: 0xffffff, soft: 0xd9f4ee, nav: 0x10212a, navText: 0xc1d3d9, active: 0x21433f,
                heading: 0x8cebd2, good: 0x146344, goodFill: 0xdbf3e9, warning: 0x845009, warningFill: 0xfff2d6, bad: 0xb52c3c)
        case (.relay, true):
            return StudioColors(canvas: 0x101519, text: 0xeef5f5, muted: 0xa0b0b7, paper: 0x1a2127, stroke: 0x303940,
                accent: 0x65e0bc, ink: 0x0a2720, soft: 0x1e3d39, nav: 0x0b1014, navText: 0xadbbc1, active: 0x203535,
                heading: 0x7fecd2, good: 0x77e3bb, goodFill: 0x1b3733, warning: 0xf1c779, warningFill: 0x3d3221, bad: 0xff9481)
        case (.desk, false):
            return StudioColors(canvas: 0xf7f3e9, text: 0x192f28, muted: 0x646961, paper: 0xfffdf6, stroke: 0xdedbcb,
                accent: 0x156449, ink: 0xffffff, soft: 0xe4eddf, nav: 0xf7f3e9, navText: 0x465f54, active: 0xe5ebdd,
                heading: 0x124631, good: 0x20623f, goodFill: 0xe4efdc, warning: 0x925411, warningFill: 0xf7eacf, bad: 0xa83727)
        case (.desk, true):
            return StudioColors(canvas: 0x16231e, text: 0xf5f2df, muted: 0xb6c3b6, paper: 0x1f3028, stroke: 0x3c5043,
                accent: 0xb1d7a4, ink: 0x152f21, soft: 0x2f483a, nav: 0x101c17, navText: 0xc1d3c5, active: 0x2a4033,
                heading: 0xecf4d5, good: 0x9bddbf, goodFill: 0x223f33, warning: 0xf2cf87, warningFill: 0x41351e, bad: 0xffa99b)
        }
    }
}

private func rgb(_ value: Int) -> Color {
    Color(red: Double(value >> 16) / 255, green: Double(value >> 8 & 255) / 255, blue: Double(value & 255) / 255)
}

struct StudioColors {
    let canvas, text, muted, paper, stroke, accent, ink, soft, nav, navText, active, heading: Color
    let good, goodFill, warning, warningFill, bad: Color

    init(canvas: Int, text: Int, muted: Int, paper: Int, stroke: Int, accent: Int, ink: Int, soft: Int,
         nav: Int, navText: Int, active: Int, heading: Int, good: Int, goodFill: Int, warning: Int, warningFill: Int, bad: Int) {
        self.canvas = rgb(canvas)
        self.text = rgb(text)
        self.muted = rgb(muted)
        self.paper = rgb(paper)
        self.stroke = rgb(stroke)
        self.accent = rgb(accent)
        self.ink = rgb(ink)
        self.soft = rgb(soft)
        self.nav = rgb(nav)
        self.navText = rgb(navText)
        self.active = rgb(active)
        self.heading = rgb(heading)
        self.good = rgb(good)
        self.goodFill = rgb(goodFill)
        self.warning = rgb(warning)
        self.warningFill = rgb(warningFill)
        self.bad = rgb(bad)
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
    static let defaultValue = StudioStyle(colors: StudioPalette.studio.colors(dark: false), compact: false, increased: false)
}

extension EnvironmentValues {
    var studio: StudioStyle {
        get { self[StudioKey.self] }
        set { self[StudioKey.self] = newValue }
    }
}

private struct StudioRoot: ViewModifier {
    @AppStorage("workspacePalette") private var palette: StudioPalette = .studio
    @AppStorage("workspaceSpacing") private var spacing = "comfortable"
    @AppStorage("workspaceAppearance") private var appearance = "system"
    @Environment(\.colorScheme) private var system
    @Environment(\.colorSchemeContrast) private var contrast

    func body(content: Content) -> some View {
        let scheme = appearance == "dark" ? ColorScheme.dark : appearance == "light" ? .light : system
        let colors = palette.colors(dark: scheme == .dark)
        let style = StudioStyle(colors: colors, compact: spacing == "compact", increased: contrast == .increased)
        content.environment(\.studio, style).environment(\.colorScheme, scheme)
            .accentColor(colors.accent).background(colors.canvas)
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
