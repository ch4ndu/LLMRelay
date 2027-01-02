import SwiftUI

enum StudioBrand: String, CaseIterable {
    case jade = "Jade"
    case vermilion = "Vermilion"
    case periwinkle = "Periwinkle"
    case classic = "Classic"
}

struct StudioAppearance: Equatable {
    private(set) var brand: StudioBrand
    let palette: StudioPalette
    let icon: AppIcon

    init(_ domain: [String: Any]) {
        let savedPalette = (domain["workspacePalette"] as? String).flatMap(StudioPalette.init(rawValue:))
        let savedIcon = (domain["workspaceIcon"] as? String).flatMap(AppIcon.init(rawValue:))
        let savedBrand = (domain["workspaceBrand"] as? String).flatMap(StudioBrand.init(rawValue:))
        brand = savedBrand ?? (savedPalette != nil || savedIcon != nil ? .classic : .jade)
        palette = savedPalette ?? .honey
        icon = savedIcon ?? .flare
    }

    var artwork: StudioBrand { brand == .classic ? .jade : brand }
    var dockResource: String { brand == .classic ? icon.rawValue : "Switchboard" + brand.rawValue }

    func preview(_ brand: StudioBrand) -> StudioAppearance {
        var choice = self
        choice.brand = brand
        return choice
    }

    func colors(dark: Bool) -> StudioColors {
        let accent: Int
        switch brand {
        case .jade: accent = dark ? 0x36dcc1 : 0x006153
        case .vermilion: accent = dark ? 0xff9269 : 0x9e3510
        case .periwinkle: accent = dark ? 0xa5acff : 0x444aa0
        case .classic: return palette.colors(dark: dark)
        }
        return StudioColors(dark, decision: dark ? 0x493919 : 0xffe8af, accent: accent,
                            running: dark ? 0x84c4e4 : 0x316989, canvas: dark ? 0x191e25 : 0xf4f5f7)
    }
}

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
}

extension StudioColors {
    static let folio: StudioColors = {
        let canvas = rgb(0x000000), fill = rgb(0x100f0e), warm = rgb(0x251a14)
        let accent = rgb(0xefad83), green = rgb(0x9cccb3), yellow = rgb(0xefc47c)
        return StudioColors(canvas: canvas, text: rgb(0xe8e6e3), muted: rgb(0xafaaa6), paper: fill, stroke: rgb(0x302a26),
                            accent: accent, ink: canvas, soft: warm,
                            good: green, goodFill: green.opacity(0.09), warning: yellow, warningFill: warm, bad: rgb(0xff9d92),
                            decision: warm, running: green, selection: accent, decisionDot: nil)
    }()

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

enum StudioDensity: String, CaseIterable {
    case comfortable, trim, compact, dense

    init(preference: String?) {
        self = preference.flatMap(StudioDensity.init(rawValue:)) ?? .compact
    }

    var metrics: StudioMetrics {
        switch self {
        case .comfortable:
            return StudioMetrics(bodySize: 15, secondarySize: 13, titleSize: 26, codeSize: 14, codeLineHeight: 23,
                                 buttonHeight: 40, navigationHeight: 60, taskRowHeight: 62, terminalHeaderHeight: 42,
                                 inset: 20, gap: 14, radius: 10, queueSidebarFraction: 0.25, queueSidebarBounds: 290...372)
        case .trim:
            return StudioMetrics(bodySize: 14, secondarySize: 12.5, titleSize: 24, codeSize: 13, codeLineHeight: 21,
                                 buttonHeight: 35, navigationHeight: 52, taskRowHeight: 53, terminalHeaderHeight: 38,
                                 inset: 16, gap: 11, radius: 8, queueSidebarFraction: 0.23, queueSidebarBounds: 285...348)
        case .compact:
            return StudioMetrics(bodySize: 13, secondarySize: 12, titleSize: 22, codeSize: 12.5, codeLineHeight: 19,
                                 buttonHeight: 30, navigationHeight: 46, taskRowHeight: 46, terminalHeaderHeight: 34,
                                 inset: 12, gap: 8, radius: 8, queueSidebarFraction: 0.22, queueSidebarBounds: 268...334)
        case .dense:
            return StudioMetrics(bodySize: 12.5, secondarySize: 11.5, titleSize: 19, codeSize: 12, codeLineHeight: 17,
                                 buttonHeight: 26, navigationHeight: 39, taskRowHeight: 32, terminalHeaderHeight: 30,
                                 inset: 9, gap: 5, radius: 6, queueSidebarFraction: 0.20, queueSidebarBounds: 247...298)
        }
    }
}

struct StudioMetrics {
    let bodySize, secondarySize, titleSize, codeSize, codeLineHeight: CGFloat
    let buttonHeight, navigationHeight, taskRowHeight, terminalHeaderHeight: CGFloat
    let inset, gap, radius, queueSidebarFraction: CGFloat
    let queueSidebarBounds: ClosedRange<CGFloat>
}

extension ColorScheme {
    // Folio is always dark. A nil result follows the Mac.
    init?(mode: String?, reading: StudioReading?) {
        if reading != nil || mode == "dark" { self = .dark }
        else if mode == "light" { self = .light }
        else { return nil }
    }
}

// Raw values are saved preferences.
enum StudioReading: String {
    case folio13, folio15

    var textMetrics: StudioMetrics {
        switch self {
        case .folio13: return StudioDensity.compact.metrics
        case .folio15: return StudioDensity.comfortable.metrics
        }
    }
}

struct StudioStyle {
    let appearance: StudioAppearance
    let reading: StudioReading?
    let colors: StudioColors
    let density: StudioDensity
    let increased: Bool
    let textScale: CGFloat

    init(appearance: StudioAppearance, reading: StudioReading?, density: StudioDensity, dark: Bool,
         increased: Bool, textScale: CGFloat) {
        self.appearance = appearance
        self.reading = reading
        colors = reading == nil ? appearance.colors(dark: dark) : .folio
        self.density = density
        self.increased = increased
        self.textScale = textScale
    }

    var metrics: StudioMetrics { density.metrics }
    var textMetrics: StudioMetrics { reading?.textMetrics ?? metrics }
    var border: Color { increased ? colors.muted : colors.stroke }
    var muted: Color { increased ? colors.text : colors.muted }
    var row: CGFloat { metrics.buttonHeight }
    var gap: CGFloat { metrics.gap }
    var rowGap: CGFloat { gap / 2 }
    var inset: CGFloat { metrics.inset }
    var controlInset: CGFloat { (gap + inset) / 2 }
    var radius: CGFloat { metrics.radius }
    var bodySize: CGFloat { textMetrics.bodySize * textScale }
    var codeSize: CGFloat { textMetrics.codeSize * textScale }
    var codeLineHeight: CGFloat { textMetrics.codeLineHeight * textScale }
    var body: Font { .system(size: bodySize) }
    var secondary: Font { .system(size: textMetrics.secondarySize * textScale) }
    var title: Font {
        .system(size: textMetrics.titleSize * textScale, weight: .bold, design: reading == nil ? .default : .serif)
    }
    var code: Font { .system(size: codeSize, design: .monospaced) }

    func heading(_ ordinary: Font) -> Font {
        reading == nil ? ordinary : .system(size: bodySize * 1.2, weight: .semibold, design: .serif)
    }

    @MainActor func styleCodeView(_ view: NSTextView) {
        let padding = NSSize(width: inset, height: inset)
        if view.textContainerInset != padding { view.textContainerInset = padding }
        guard view.font?.pointSize != codeSize || view.defaultParagraphStyle?.minimumLineHeight != codeLineHeight else { return }
        view.font = .monospacedSystemFont(ofSize: codeSize, weight: .regular)
        let paragraph = NSMutableParagraphStyle()
        paragraph.minimumLineHeight = codeLineHeight
        view.defaultParagraphStyle = paragraph
        if let storage = view.textStorage {
            storage.addAttribute(.paragraphStyle, value: paragraph, range: NSRange(location: 0, length: storage.length))
        }
    }
}

private enum StudioKey: EnvironmentKey {
    static let defaultValue = StudioStyle(appearance: StudioAppearance([:]), reading: nil, density: .compact,
                                          dark: false, increased: false, textScale: 1)
}

extension EnvironmentValues {
    var studio: StudioStyle {
        get { self[StudioKey.self] }
        set { self[StudioKey.self] = newValue }
    }
}

private struct StudioRoot: ViewModifier {
    @WindowPreferences private var preferences: MacPreferences
    @MacSetting("workspaceSpacing") private var spacing: String?
    @MacSetting("workspaceAppearance") private var appearance = "system"
    @ScaledMetric(relativeTo: .body) private var textScale: CGFloat = 1
    @Environment(\.colorScheme) private var system
    @Environment(\.colorSchemeContrast) private var contrast

    func body(content: Content) -> some View {
        let reading = preferences.reading
        let scheme = ColorScheme(mode: appearance, reading: reading) ?? system
        let style = StudioStyle(appearance: preferences.appearance, reading: reading, density: StudioDensity(preference: spacing),
                                dark: scheme == .dark, increased: contrast == .increased, textScale: max(1, textScale))
        content.environment(\.studio, style).environment(\.colorScheme, scheme)
            .font(style.body).accentColor(style.colors.accent).background(style.colors.canvas)
    }
}

struct StudioSecondaryFont: ViewModifier {
    @Environment(\.studio) private var studio

    func body(content: Content) -> some View {
        content.font(studio.secondary)
    }
}

private struct StudioCard: ViewModifier {
    @Environment(\.studio) private var studio

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        content.padding(studio.inset).frame(maxWidth: .infinity, alignment: .leading)
            .background(studio.colors.paper, in: shape).overlay(shape.stroke(studio.border))
    }
}

// Keeps one view structure in both appearances, so switching never resets the controls inside.
private struct FolioPanel: ViewModifier {
    @Environment(\.studio) private var studio

    func body(content: Content) -> some View {
        let folio = studio.reading != nil
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        content.padding(folio ? studio.inset : 0).frame(maxWidth: folio ? .infinity : nil, alignment: .leading)
            .background(folio ? studio.colors.paper : .clear, in: shape)
            .overlay(shape.stroke(folio ? studio.border : .clear).allowsHitTesting(false))
    }
}

extension View {
    func studioRoot() -> some View { modifier(StudioRoot()) }
    func studioCard() -> some View { modifier(StudioCard()) }
    func folioPanel() -> some View { modifier(FolioPanel()) }
}

struct StudioAction: ButtonStyle {
    @Environment(\.studio) private var studio
    @Environment(\.isEnabled) private var enabled
    @Environment(\.isFocused) private var focused
    let style: DesktopActionStyle

    func makeBody(configuration: Configuration) -> some View {
        let colors = studio.colors
        let shape = RoundedRectangle(cornerRadius: studio.radius, style: .continuous)
        let link = style == .navigation
        let primary = style == .primary && enabled
        let foreground = style == .destructive ? colors.bad : link ? colors.accent : primary ? colors.ink : colors.text
        configuration.label.font(studio.body.weight(.semibold))
            .foregroundColor(enabled ? foreground : studio.muted)
            .padding(.horizontal, link ? 2 : studio.controlInset)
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
            .font(studio.secondary.weight(.semibold)).foregroundColor(color)
            .padding(.horizontal, studio.controlInset).padding(.vertical, studio.rowGap)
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
        VStack(alignment: .leading, spacing: studio.rowGap) {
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
