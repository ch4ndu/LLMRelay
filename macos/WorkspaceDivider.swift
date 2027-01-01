import SwiftUI

struct WorkspaceSidebarWidth {
    let limits: ClosedRange<CGFloat>
    let displayed: CGFloat

    init(available: CGFloat, divider: CGFloat, minimumDetail: CGFloat, fraction: CGFloat,
         bounds: ClosedRange<CGFloat>, saved: Double?) {
        let room = max(0, available - divider)
        let maximum = room - min(minimumDetail, room * 0.66)
        let minimum = min(bounds.lowerBound, maximum)
        limits = minimum...maximum
        let automatic = min(bounds.upperBound, max(bounds.lowerBound, (available * fraction).rounded()))
        let manual = saved.flatMap { $0.isFinite && $0 > 0 ? CGFloat($0) : nil }
        displayed = min(maximum, max(minimum, manual ?? automatic))
    }

    func adjusted(by amount: CGFloat) -> CGFloat {
        min(limits.upperBound, max(limits.lowerBound, displayed + amount))
    }
}

struct WorkspaceSplit<Sidebar: View, Detail: View>: View {
    @Environment(\.studio) private var studio
    @GestureState private var translation: CGFloat = 0
    @FocusState private var resizing: Bool
    let name: String
    let fraction: CGFloat
    let bounds: ClosedRange<CGFloat>
    let minimumDetail: CGFloat
    @Binding var savedWidth: Double?
    @Binding var hidden: Bool
    let controlsDisabled: Bool
    // Gives the same mounted sidebar the whole width when there is no detail to show.
    var sidebarOnly = false
    @ViewBuilder let sidebar: () -> Sidebar
    @ViewBuilder let detail: () -> Detail

    private var step: CGFloat { 16 }

    var body: some View {
        GeometryReader { geometry in
            let size = WorkspaceSidebarWidth(available: geometry.size.width, divider: studio.row,
                                             minimumDetail: minimumDetail, fraction: fraction,
                                             bounds: bounds, saved: savedWidth)
            let width = sidebarOnly ? geometry.size.width : size.adjusted(by: translation)
            let collapsed = hidden && !sidebarOnly
            HStack(spacing: 0) {
                // Keep the scroll view mounted at its real width while the sidebar is hidden.
                sidebar()
                    .frame(width: width)
                    .frame(width: collapsed ? 0 : width, alignment: .leading)
                    .clipped().opacity(collapsed ? 0 : 1)
                    .disabled(collapsed || controlsDisabled).accessibilityHidden(collapsed)
                    .allowsHitTesting(!collapsed)
                if !sidebarOnly {
                    divider(size)
                        .frame(width: studio.row)
                        .disabled(controlsDisabled)
                    detail()
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                }
            }
        }
    }

    private func divider(_ size: WorkspaceSidebarWidth) -> some View {
        VStack(spacing: 0) {
            Button { hidden.toggle() } label: {
                Image(systemName: "sidebar.left")
                    .frame(width: studio.row, height: studio.row).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .desktopIcon((hidden ? "Show " : "Hide ") + name)
            if !hidden {
                Menu {
                    Button("Widen " + name) { adjust(size, by: step) }
                        .disabled(size.displayed >= size.limits.upperBound)
                    Button("Narrow " + name) { adjust(size, by: -step) }
                        .disabled(size.displayed <= size.limits.lowerBound)
                    Divider()
                    Button("Restore automatic width") { savedWidth = nil }
                } label: {
                    Image(systemName: "arrow.left.and.right")
                }
                .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
                .desktopIcon("Adjust " + name + " width")
                .frame(height: studio.row)
                handle(size)
            } else {
                Spacer(minLength: 0)
            }
        }
        .foregroundColor(studio.colors.accent)
        .background(studio.colors.canvas)
        .overlay(alignment: .trailing) { studio.border.frame(width: 1) }
    }

    private func handle(_ size: WorkspaceSidebarWidth) -> some View {
        let width = size.adjusted(by: translation)
        return Capsule().fill(resizing ? Color(nsColor: .keyboardFocusIndicatorColor) : studio.muted)
            .frame(width: resizing ? 5 : 3, height: studio.row)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 2, coordinateSpace: .global)
                .updating($translation) { drag, value, _ in value = drag.translation.width }
                .onEnded { adjust(size, by: $0.translation.width) })
            .focusable().focused($resizing)
            .onMoveCommand { direction in
                guard resizing else { return }
                if direction == .left { adjust(size, by: -step) }
                if direction == .right { adjust(size, by: step) }
            }
            .accessibilityElement()
            .accessibilityLabel(Text(name + " width"))
            .accessibilityValue(Text("\(Int(width.rounded())) points"))
            .accessibilityAdjustableAction { direction in
                switch direction {
                case .increment: adjust(size, by: step)
                case .decrement: adjust(size, by: -step)
                @unknown default: break
                }
            }
            .accessibilityAction(named: Text("Restore automatic width")) { savedWidth = nil }
            .help("Drag or use the left and right arrow keys to resize " + name)
    }

    private func adjust(_ size: WorkspaceSidebarWidth, by amount: CGFloat) {
        guard !hidden, !controlsDisabled else { return }
        let width = size.adjusted(by: amount)
        if width != size.displayed { savedWidth = Double(width) }
    }
}
