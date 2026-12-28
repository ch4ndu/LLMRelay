import SwiftUI

struct DiffVisibleRows: PreferenceKey {
    static var defaultValue: ClosedRange<Int>? { nil }

    static func reduce(value: inout ClosedRange<Int>?, nextValue: () -> ClosedRange<Int>?) {
        guard let next = nextValue() else { return }
        if let current = value {
            value = min(current.lowerBound, next.lowerBound)...max(current.upperBound, next.upperBound)
        } else {
            value = next
        }
    }

    static func intersection(_ row: CGRect, viewport: CGSize, position: Int) -> ClosedRange<Int>? {
        let overlap = row.intersection(CGRect(origin: .zero, size: viewport))
        return overlap.isEmpty ? nil : position...position
    }
}

struct DiffOverview: View {
    @Environment(\.studio) private var studio
    @FocusState private var navigating: Bool
    let layout: DiffLayout
    let visible: ClosedRange<Int>?
    let addition: Color
    let removal: Color
    let move: (Int) -> Void
    let jump: (Int) -> Void

    var body: some View {
        GeometryReader { geometry in
            let size = geometry.size
            let step = size.height / CGFloat(max(1, layout.visible.count))
            Canvas { context, size in
                let width = size.width / 3
                func marks(_ positions: IndexSet, lane: CGFloat, color: Color) {
                    for range in positions.rangeView {
                        let y = CGFloat(range.lowerBound) * step
                        let rect = CGRect(x: lane * width, y: min(y, max(0, size.height - 2)),
                                          width: width, height: max(2, CGFloat(range.count) * step))
                        context.fill(Path(rect), with: .color(color))
                    }
                }
                marks(layout.deletions, lane: 0, color: removal)
                marks(layout.additions, lane: 1, color: addition)
                marks(layout.hits, lane: 2, color: studio.colors.accent)
            }
            if let visible {
                let height = min(size.height, max(4, CGFloat(visible.count) * step))
                Rectangle().strokeBorder(studio.colors.text, lineWidth: 1.5)
                    .frame(height: height)
                    .offset(y: min(size.height - height, CGFloat(visible.lowerBound) * step))
                    .allowsHitTesting(false)
            }
            Color.clear.contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 0).onEnded { drag in
                    guard step > 0, !layout.visible.isEmpty else { return }
                    let position = min(layout.visible.count - 1, max(0, Int(drag.location.y / step)))
                    let lane = drag.location.x * 3 / max(1, size.width)
                    let marks = lane < 1 ? layout.deletions : (lane < 2 ? layout.additions : layout.hits)
                    let neighbors = [marks.last(where: { $0 <= position }), marks.first(where: { $0 >= position })]
                    let nearest = neighbors.compactMap { $0 }.min { abs($0 - position) < abs($1 - position) }
                    let target = nearest.flatMap { CGFloat(abs($0 - position)) * step <= 4 ? $0 : nil } ?? position
                    jump(layout.visible[target])
                })
        }
        .frame(width: max(20, studio.row * 0.8)).background(studio.colors.soft)
        .focusable().focused($navigating)
        .overlay(Rectangle().stroke(navigating ? Color(nsColor: .keyboardFocusIndicatorColor) : .clear, lineWidth: 2)
            .allowsHitTesting(false))
        .onMoveCommand { direction in
            guard navigating else { return }
            if direction == .up { move(-1) }
            if direction == .down { move(1) }
        }
        .help("Jump to deletions on the left, additions in the middle or matches on the right.")
        .accessibilityElement()
        .accessibilityLabel("File overview")
        .accessibilityValue(Text("\(layout.changes.count) changes and \(layout.matches.count) matching rows"))
        .accessibilityAdjustableAction { direction in
            switch direction {
            case .increment: move(1)
            case .decrement: move(-1)
            @unknown default: break
            }
        }
    }
}
