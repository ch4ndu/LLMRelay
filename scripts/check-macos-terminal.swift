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
        func split(_ value: String) {
            for byte in value.utf8 { screen.feed(Data([byte])) }
        }

        send("waiting\rready\u{1b}[K")
        precondition(display() == "ready")
        split(" · café")
        precondition(display() == "ready · café")
        send("\u{1b}[?1049h\u{1b}[?2004h\u{1b}[?1h")
        send("first\r\nsecond\u{1b}[1;1HX")
        precondition(display() == "Xirst\nsecond" && screen.bracketedPaste && screen.applicationCursor)
        send("\u{1b}[?1049l\u{1b}[?2004l\u{1b}[?1l")
        precondition(display() == "ready · café" && !screen.bracketedPaste && !screen.applicationCursor)
        send("\u{1b}]52;c;ignored\u{7}\u{1b}]8;;ignored\u{1b}\\")
        split("\u{1b}Pignored\u{7}still hidden\u{1b}\\")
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

        split("ab\u{1b}[sc\u{1b}[>1u\u{1b}[<u\u{1b}[=2u\u{1b}[?u\u{1b}[1uD")
        precondition(display() == "abcD")
        send("\u{1b}[uX")
        precondition(display() == "abXD")
        screen.gap()
        split("e\u{301}界😀")
        send("\u{1b}[8GX")
        precondition(display() == "e\u{301}界😀  X")
        screen.gap()
        split("e\u{301}界😀1234好")
        precondition(display() == "e\u{301}界😀1234\n好")
        send("\u{1b}[4G!")
        precondition(display() == "e\u{301}界😀1234\n好 !")

        for (input, expected) in [
            ("界Z\rA", "A Z"),
            ("界Z\u{1b}[2GA", " AZ"),
            ("界好Z\u{1b}[2G😀", " 😀 Z"),
            ("界Z\r\u{1b}[X", "  Z"),
            ("界Z\u{1b}[2G\u{1b}[X", "  Z"),
            ("界Z\r\u{1b}[1K", "  Z"),
            ("界Z\u{1b}[2G\u{1b}[K", " "),
            ("界Z\u{1b}[2G\u{1b}[P", " Z"),
            ("12345678界\r\u{1b}[@", " 12345678 "),
            ("12345678界\u{1b}[10GA", "12345678 A"),
            ("123456789Z\u{1b}[?7l\u{1b}[10G界", "123456789Z")
        ] {
            screen.gap()
            split(input)
            precondition(display() == expected, "Wide cell edit failed for \(input.debugDescription)")
        }
        screen.gap()
        screen.resize(columns: 11, rows: 2)
        send("123456789界")
        screen.resize(columns: 10, rows: 2)
        precondition(display() == "123456789 ")

        screen.gap()
        split("\u{1b}[1;38:2::1:2:3;48:5:12mA\u{1b}[>4;2mB\u{1b}[4:3mC")
        send("\u{1b}[38;2;0;0mD\u{1b}[48:5:256mE\u{1b}[58;2;0;0;0mF")
        split("\u{1b}[38;5;9;48;2;0;2;3mG\u{1b}[mH")
        var runs = [(String, TerminalScreen.Style)]()
        screen.render(cursor: false) { runs.append(($0, $1)) }
        precondition(runs.count == 3 && runs[0].0 == "ABCDEF")
        precondition(runs[0].1 == TerminalScreen.Style(bold: true, foreground: 256 + 0x010203, background: 12))
        precondition(runs[1].0 == "G" && runs[1].1 == TerminalScreen.Style(bold: true, foreground: 9, background: 256 + 0x0203))
        precondition(runs[2].0 == "H" && runs[2].1 == TerminalScreen.Style())
        print("Watch screen, UTF-8, cursor, paste modes, scrollback and escape handling passed.")
    }
}
