import Foundation

@main
struct CheckTerminalScreen {
    static func main() {
        var screen = TerminalScreen()
        func display() -> String {
            var result = ""
            screen.render(cursor: false) { text, _ in result += text }
            return result
        }
        func send(_ value: String) { screen.feed(Data(value.utf8)) }

        send("waiting\rready\u{1b}[K")
        precondition(display() == "ready")
        for byte in " · café".utf8 { screen.feed(Data([byte])) }
        precondition(display() == "ready · café")
        send("\u{1b}[?1049h\u{1b}[?2004h\u{1b}[?1h")
        send("first\r\nsecond\u{1b}[1;1HX")
        precondition(display() == "Xirst\nsecond" && screen.bracketedPaste && screen.applicationCursor)
        send("\u{1b}[?1049l\u{1b}[?2004l\u{1b}[?1l")
        precondition(display() == "ready · café" && !screen.bracketedPaste && !screen.applicationCursor)
        send("\u{1b}]52;c;ignored\u{7}\u{1b}]8;;ignored\u{1b}\\")
        precondition(display() == "ready · café")
        screen.resize(columns: 10, rows: 2)
        send("\u{1b}[2J\u{1b}[Habc\r\ndef\r\nghi")
        precondition(display() == "abc\ndef\nghi")
        send("\u{1b}[34m!")
        var blue = ""
        screen.render(cursor: false) { text, style in
            if style.foreground == 4 { blue += text }
        }
        precondition(blue == "!")
        screen.gap()
        precondition(screen.hasGap && display().isEmpty && screen.columns == 10 && screen.rows == 2)
        print("Watch screen, UTF-8, cursor, paste modes, scrollback and escape handling passed.")
    }
}
