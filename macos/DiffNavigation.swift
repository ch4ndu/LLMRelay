import SwiftUI

struct DiffMove: Equatable {
    let id = UUID()
    let delta: Int
}

// Command-F stays with the app's Find menu and its active DesktopFindField.
// A window-wide keyboardShortcut would also fire while editing other text.
struct DiffNavigation: NSViewRepresentable {
    enum Action {
        case file(Int), change(Int), escape
    }

    let handle: (Action) -> Bool

    final class Anchor: NSView {
        var monitor: Any?
        var handle: ((Action) -> Bool)?
        private var menus = Set<ObjectIdentifier>()

        @objc func tracking(_ notification: Notification) {
            guard let menu = notification.object as? NSMenu else { return }
            if notification.name == NSMenu.didBeginTrackingNotification {
                menus.insert(ObjectIdentifier(menu))
            } else {
                menus.remove(ObjectIdentifier(menu))
            }
        }

        func route(_ event: NSEvent) -> Bool {
            guard let window, window.isKeyWindow, event.window === window, window.attachedSheet == nil,
                  window.childWindows?.contains(where: { $0.isVisible }) != true,
                  NSApp.modalWindow == nil, menus.isEmpty, RunLoop.current.currentMode != .eventTracking,
                  !isHiddenOrHasHiddenAncestor, !visibleRect.isEmpty, let handle,
                  !(window.firstResponder is NSText), !(window.firstResponder is NSTextInputClient),
                  !(window.firstResponder is NSControl) else { return false }
            let flags = event.modifierFlags.intersection([.command, .control, .shift, .option, .function])
            let key = event.charactersIgnoringModifiers?.lowercased()
            if key == "g", flags == .command || flags == [.command, .shift] {
                return handle(.change(flags.contains(.shift) ? -1 : 1))
            }
            guard flags.isEmpty else { return false }
            if event.keyCode == 53 { return !event.isARepeat && handle(.escape) }
            switch key {
            case "j": return handle(.file(1))
            case "k": return handle(.file(-1))
            case "n": return handle(.change(1))
            case "p": return handle(.change(-1))
            default: return false
            }
        }
    }

    func makeNSView(context: Context) -> Anchor {
        let anchor = Anchor()
        for name in [NSMenu.didBeginTrackingNotification, NSMenu.didEndTrackingNotification] {
            NotificationCenter.default.addObserver(anchor, selector: #selector(Anchor.tracking(_:)), name: name, object: nil)
        }
        anchor.monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak anchor] event in
            anchor?.route(event) == true ? nil : event
        }
        return anchor
    }

    func updateNSView(_ anchor: Anchor, context: Context) {
        anchor.handle = context.environment.isEnabled ? handle : nil
    }

    static func dismantleNSView(_ anchor: Anchor, coordinator: ()) {
        if let monitor = anchor.monitor { NSEvent.removeMonitor(monitor) }
        NotificationCenter.default.removeObserver(anchor)
        anchor.monitor = nil
        anchor.handle = nil
    }
}
