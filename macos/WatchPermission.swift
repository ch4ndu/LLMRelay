import AppKit
import SwiftUI

extension WatchTerminal {
    func offers(_ request: J, in snapshot: J) -> Bool {
        guard currentRun, let owner = snapshot.permissionOwner(request), owner.id == run.sessionID,
              owner.session["transcript_epoch"].text == run.epoch,
              let coverage = PermissionCoverage(session: owner.session, in: snapshot) else { return false }
        return coverage.outstanding != .unknown
    }
}

// Names the one rendered terminal a choice was made under. It never leaves this Mac.
struct PermissionPane {
    private weak var terminal: WatchTerminal?
    private weak var window: NSWindow?
    private let attachment: WatchOutput.View

    @MainActor init?(_ terminal: WatchTerminal) {
        guard let attachment = terminal.visibleAttachment, let window = terminal.display?.window else { return nil }
        self.terminal = terminal
        self.window = window
        self.attachment = attachment
    }

    @MainActor var current: Bool {
        guard let terminal, let window, window.attachedSheet == nil else { return false }
        return terminal.currentRun && terminal.visibleAttachment == attachment && terminal.display?.window === window
    }

    @MainActor func admits(_ request: J, in snapshot: J) -> Bool {
        current && terminal?.offers(request, in: snapshot) == true
    }

    @MainActor func belongs(to terminal: WatchTerminal) -> Bool { self.terminal === terminal }

    // A Return carried over from the terminal, or a held key, must never choose or confirm.
    @MainActor static var deliberateActivation: Bool {
        guard let event = NSApp?.currentEvent, event.type == .keyDown || event.type == .keyUp else { return true }
        return event.keyCode != 36 && event.keyCode != 76 && !(event.type == .keyDown && event.isARepeat)
    }
}

struct PermissionSelection {
    var requestID: String?
    var expanded = false

    // Later arrivals never move the selection or reopen a collapsed panel.
    mutating func follow(_ ids: [String], previous: [String]) -> Bool {
        guard previous.isEmpty, let first = ids.first else { return false }
        if requestID == nil || !expanded { requestID = first }
        expanded = true
        return true
    }

    func shows(_ ids: [String]) -> Bool { !ids.isEmpty || (expanded && requestID != nil) }
}

@MainActor
struct WatchPermissionPanel: View {
    @Environment(\.studio) private var studio
    @ObservedObject var model: DesktopModel
    @ObservedObject var terminal: WatchTerminal
    let requests: [J]
    let hiddenDeliveries: Int64
    @Binding var selection: PermissionSelection
    let reveal: () -> Void
    let inspect: (J) -> Void

    private var index: Int? { requests.firstIndex { $0.id == selection.requestID } }
    private var request: J { model.state.row("permission_requests", selection.requestID ?? "") }
    private var review: DesktopConfirmation? {
        guard let review = model.confirmation, review.pane?.belongs(to: terminal) == true else { return nil }
        return review
    }
    private var count: String {
        guard !requests.isEmpty else { return "" }
        if selection.expanded, let index { return "Request \(index + 1) of \(requests.count)" }
        return "\(requests.count) waiting"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            strip
            if hiddenDeliveries > 0 {
                Text("Earlier replies with unconfirmed delivery · \(hiddenDeliveries). Don’t answer them again. Check saved output.")
                    .foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
            }
            if selection.expanded, selection.requestID != nil { details }
        }
        .padding(.horizontal, studio.controlInset).padding(.vertical, studio.rowGap)
        .frame(maxWidth: .infinity, alignment: .leading)
        .foregroundColor(studio.colors.text).accentColor(studio.colors.accent)
        .background(studio.colors.paper)
        .overlay(alignment: .top) { Rectangle().fill(studio.colors.accent).frame(height: 2).accessibilityHidden(true) }
        .onExitCommand(perform: collapse)
        .onChange(of: review?.id) { id in if id != nil { reveal() } }
        .onChange(of: selection.requestID) { _ in dismissReview() }
        .onDisappear(perform: dismissReview)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Argus Prime permission requests")
    }

    private var strip: some View {
        HStack(spacing: studio.rowGap) {
            Label("Argus Prime · Permission", systemImage: "lock.shield")
                .font(studio.body.weight(.semibold)).fixedSize()
                .focusable()
                .onMoveCommand { direction in
                    switch direction {
                    case .left, .up: step(-1)
                    case .right, .down: step(1)
                    default: break
                    }
                }
                .accessibilityAddTraits(.isHeader)
            Text(verbatim: count).font(studio.secondary).foregroundColor(studio.muted).lineLimit(1)
            Spacer(minLength: 0)
            if selection.expanded, requests.count > 1, index != nil {
                stepButton("Previous request", "chevron.left", -1)
                stepButton("Next request", "chevron.right", 1)
            }
            if !requests.isEmpty {
                Button(selection.expanded ? "Collapse" : "Review request") {
                    if selection.expanded { collapse() } else { expand() }
                }.desktopAction(.secondary)
            }
        }
    }

    private func stepButton(_ title: String, _ symbol: String, _ offset: Int) -> some View {
        Button { step(offset) } label: {
            Image(systemName: symbol).frame(width: studio.row, height: studio.row).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(Text(verbatim: title)).help(title)
        .disabled(!canStep(offset))
    }

    @ViewBuilder private var details: some View {
        let request = self.request
        if request.isNull {
            Text("This request is no longer in the latest list. Check saved output in Sessions before continuing.")
        } else {
            PermissionCard(scope: SessionScope(model), request: request, openedSession: nil, terminal: terminal)
                .id(request.id)
        }
        if let review {
            PanePermissionConfirmation(model: model, review: review, deadline: request["deadline_at"].timestampDate)
                .id(review.id)
        } else {
            progress
            HStack(spacing: studio.gap) {
                if index == nil {
                    if let next = requests.first {
                        Button("Next request") { selection.requestID = next.id }.desktopAction(.secondary)
                    } else {
                        Button("Done", action: collapse).desktopAction(.secondary)
                    }
                }
                if !request.isNull {
                    Button("Open in Needs you") { inspect(request) }.desktopAction(.navigation)
                }
                Button("Check again") { model.refresh() }.desktopAction(.navigation).disabled(model.refreshing)
            }
            .disabled(model.busy || !model.terminalOwner.isEmpty)
        }
    }

    @ViewBuilder private var progress: some View {
        if let saved = model.pending, saved.permissionInspection?.request == selection.requestID {
            if model.busy {
                Text("Saving your decision…")
            } else {
                Text("We couldn’t confirm whether this decision was saved. Don’t answer again.")
                    .foregroundColor(studio.colors.warning).fixedSize(horizontal: false, vertical: true)
                Button("Check status") { model.checkRequestStatus() }.desktopAction(.secondary)
                    .disabled(model.confirmation != nil)
            }
        } else if model.busy {
            Text("Argus Prime is checking a request…")
        }
    }

    private func canStep(_ offset: Int) -> Bool {
        guard let index, review == nil, !model.busy else { return false }
        return requests.indices.contains(index + offset)
    }

    private func step(_ offset: Int) {
        guard selection.expanded, canStep(offset), let index else { return }
        selection.requestID = requests[index + offset].id
    }

    private func expand() {
        if index == nil { selection.requestID = requests.first?.id }
        selection.expanded = true
        reveal()
    }

    private func collapse() {
        dismissReview()
        selection.expanded = false
    }

    private func dismissReview() {
        if review != nil { model.cancelConfirmation() }
    }
}

@MainActor
private struct PanePermissionConfirmation: View {
    @Environment(\.studio) private var studio
    let model: DesktopModel
    let review: DesktopConfirmation
    let deadline: Date?

    private var open: Bool { model.confirmation?.id == review.id }
    private var valid: Bool { review.pane?.current == true && deadline.map { Date() < $0 } == true }

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            Divider()
            Text(verbatim: review.title + "?").font(studio.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
            ScrollView {
                Text(verbatim: review.detail).font(studio.secondary).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
            }.frame(height: 5 * studio.codeLineHeight)
            // Back sits where the first choice was, so a double-click can’t confirm it.
            HStack {
                Button("Back") { if open { model.cancelConfirmation() } }.desktopAction(.secondary)
                Spacer()
                Button(review.title) {
                    guard open else { return }
                    if valid { model.confirm() } else { withdraw() }
                }.desktopAction(review.isDestructive ? .destructive : .primary)
            }
        }
        .task { await watchPane() }
    }

    // Hiding, minimizing or moving the window publishes no model change.
    private func watchPane() async {
        while !Task.isCancelled, open {
            guard valid else { withdraw(); return }
            try? await Task.sleep(nanoseconds: 250_000_000)
        }
    }

    private func withdraw() {
        model.cancelConfirmation()
        model.showError("The request expired or its terminal changed. Nothing was sent. Review it again.")
    }
}
