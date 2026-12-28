import SwiftUI

// An explicit jump is shared. Each viewport owns its filtering, folding and scroll position.
struct ComparisonSelection: Equatable {
    struct Anchor: Equatable {
        enum Side { case before, after }
        let side: Side
        let line: Int
    }

    let id = UUID()
    let index: Int64
    let path: Data
    let anchor: Anchor?
}

@MainActor
struct ComparisonWorkspace: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var comparison: SavedComparison
    let backLabel: String
    var showFiles = false
    let close: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            let revision = String(comparison.target.request["candidate_hash"].text.prefix(12))
            Text(verbatim: comparison.target.title + " · Revision " + revision)
                .font(studio.secondary.weight(.semibold)).lineLimit(2).truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, studio.gap)
                .accessibilityAddTraits(.isHeader)
            HStack {
                Button(action: close) {
                    Label(backLabel, systemImage: "chevron.left")
                }.desktopAction(.navigation)
                Spacer()
                Button("Open in separate window") {
                    guard comparison.target.isCurrent(model) else {
                        model.showError(DesktopError.stale.localizedDescription)
                        return
                    }
                    ChangesWindow.show(model: model, comparison: comparison)
                }.desktopAction(.secondary).disabled(!comparison.target.isCurrent(model))
            }.padding(studio.gap)
            Divider()
            ComparisonRange(model: model, original: comparison, closeWorkspace: close, showFiles: showFiles)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(studio.colors.paper)
    }
}
