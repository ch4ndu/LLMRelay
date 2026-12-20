import Foundation

// Output from an agent is untrusted. Only display operations are interpreted.
// In particular, OSC clipboard, links, file transfers and device queries never
// trigger actions or generate input on the user's behalf.
struct TerminalScreen {
    struct Style: Equatable {
        var bold = false
        var inverse = false
        var foreground: Int?
        var background: Int?
    }

    private struct Cell {
        var text: String = " "
        var style = Style()
    }

    private struct Buffer {
        var lines: [[Cell]]
        var x = 0
        var y = 0
        var saved = (0, 0)
        init(rows: Int) { lines = Array(repeating: [], count: rows) }
    }

    private enum Escape { case normal, escape, csi, ignoreOne, string, stringEscape }
    private var escape = Escape.normal
    private var parameters = ""
    private var utf8 = [UInt8]()
    private var style = Style()
    private var history: [String] = []
    private var primary: Buffer?
    private var grid = Buffer(rows: 32)
    private var top = 0
    private var bottom = 31
    private var wrap = true
    private var visibleCursor = true
    private(set) var columns = 120
    private(set) var rows = 32
    private(set) var bracketedPaste = false
    private(set) var applicationCursor = false
    private(set) var hasGap = false

    mutating func resize(columns: Int, rows: Int) {
        let width = min(360, max(10, columns)), height = min(120, max(2, rows))
        if width == self.columns && height == self.rows { return }
        self.columns = width
        self.rows = height
        top = 0
        bottom = height - 1
        func adjusted(_ buffer: Buffer) -> Buffer {
            var next = buffer
            let shift = max(0, next.y - height + 1)
            next.lines = next.lines.dropFirst(shift).prefix(height).map { Array($0.prefix(width)) }
            next.lines += Array(repeating: [], count: height - next.lines.count)
            next.y -= shift
            next.x = min(next.x, width - 1)
            return next
        }
        if primary == nil, grid.y >= height {
            for line in grid.lines.prefix(grid.y - height + 1) { remember(line) }
        }
        grid = adjusted(grid)
        primary = primary.map(adjusted)
    }

    mutating func gap() {
        let size = (columns, rows)
        self = TerminalScreen()
        resize(columns: size.0, rows: size.1)
        hasGap = true
    }

    mutating func feed(_ data: Data) {
        for byte in data {
            if let first = utf8.first {
                if (128...191).contains(byte) {
                    utf8.append(byte)
                    if utf8.count == (first < 224 ? 2 : first < 240 ? 3 : 4) {
                        consume(String(bytes: utf8, encoding: .utf8)?.unicodeScalars.first ?? "\u{fffd}")
                        utf8.removeAll(keepingCapacity: true)
                    }
                    continue
                }
                consume("\u{fffd}")
                utf8.removeAll(keepingCapacity: true)
            }
            if (194...244).contains(byte) { utf8.append(byte) }
            else { consume(Unicode.Scalar(byte)) }
        }
    }

    private mutating func consume(_ ch: Unicode.Scalar) {
        if ch.value == 27 {
            escape = escape == .string || escape == .stringEscape ? .stringEscape : .escape
            return
        }
        switch escape {
        case .string, .stringEscape:
            if ch.value == 7 || ch.value == 156 || (escape == .stringEscape && ch == "\\") { escape = .normal }
            else { escape = .string }
        case .ignoreOne: escape = .normal
        case .escape:
            escape = .normal
            switch ch {
            case "[": escape = .csi; parameters = ""
            case "]", "P", "X", "^", "_": escape = .string
            case "(", ")", "*", "+", "#", "%": escape = .ignoreOne
            case "7": grid.saved = (grid.x, grid.y)
            case "8": restoreCursor()
            case "D": lineFeed()
            case "E": grid.x = 0; lineFeed()
            case "M":
                if grid.y == top { scrollDown(from: top, count: 1) }
                else { grid.y = max(0, grid.y - 1) }
            case "c":
                let size = (columns, rows)
                self = TerminalScreen()
                resize(columns: size.0, rows: size.1)
            default: break
            }
        case .csi:
            if (64...126).contains(ch.value) {
                escape = .normal
                if parameters.utf8.count <= 128 { control(ch) }
            } else if parameters.utf8.count <= 128 { parameters.unicodeScalars.append(ch) }
        case .normal:
            switch ch.value {
            case 8: grid.x = max(0, grid.x - 1)
            case 9: grid.x = min(columns - 1, (grid.x / 8 + 1) * 8)
            case 10...12: lineFeed()
            case 13: grid.x = 0
            case 155: escape = .csi; parameters = ""
            case 144, 152, 157...159: escape = .string
            case 32...126, 160...: write(ch)
            default: break
            }
        }
    }

    private mutating func write(_ scalar: Unicode.Scalar) {
        let width = wcwidth(wchar_t(scalar.value))
        if width == 0 {
            if grid.x > 0 && grid.x <= grid.lines[grid.y].count {
                let index = grid.x - (grid.x > 1 && grid.lines[grid.y][grid.x - 1].text.isEmpty ? 2 : 1)
                if grid.lines[grid.y][index].text.utf8.count < 48 {
                    grid.lines[grid.y][index].text.unicodeScalars.append(scalar)
                }
            }
            return
        }
        let wide = width == 2
        if grid.x >= columns || (wide && grid.x == columns - 1) {
            if wrap { grid.x = 0; lineFeed() }
            else { grid.x = columns - 1 }
        }
        let last = min(columns - 1, grid.x + (wide ? 1 : 0))
        while grid.lines[grid.y].count <= last { grid.lines[grid.y].append(Cell()) }
        grid.lines[grid.y][grid.x] = Cell(text: String(scalar), style: style)
        if last > grid.x { grid.lines[grid.y][last] = Cell(text: "", style: style) }
        grid.x = last + 1
    }

    private mutating func restoreCursor() {
        grid.x = min(grid.saved.0, columns - 1)
        grid.y = min(grid.saved.1, rows - 1)
    }

    private mutating func lineFeed() {
        if grid.y == bottom { scrollUp(from: top, count: 1) }
        else { grid.y = min(rows - 1, grid.y + 1) }
    }

    private mutating func remember(_ line: [Cell]) {
        history.append(line.map(\.text).joined())
        if history.count > 2_000 { history.removeFirst(100) }
    }

    private mutating func scrollUp(from: Int, count: Int) {
        guard from <= bottom else { return }
        for _ in 0..<min(count, bottom - from + 1) {
            let line = grid.lines.remove(at: from)
            if from == 0 && bottom == rows - 1 && primary == nil { remember(line) }
            grid.lines.insert([], at: bottom)
        }
    }

    private mutating func scrollDown(from: Int, count: Int) {
        guard from <= bottom else { return }
        for _ in 0..<min(count, bottom - from + 1) {
            grid.lines.remove(at: bottom)
            grid.lines.insert([], at: from)
        }
    }

    private mutating func eraseLine(_ mode: Int) {
        switch mode {
        case 0: grid.lines[grid.y] = Array(grid.lines[grid.y].prefix(grid.x))
        case 1:
            for i in 0..<min(grid.x + 1, grid.lines[grid.y].count) { grid.lines[grid.y][i] = Cell() }
        case 2: grid.lines[grid.y] = []
        default: break
        }
    }

    private mutating func control(_ command: Unicode.Scalar) {
        let modes = parameters.first == "?"
        let p = parameters.dropFirst(modes ? 1 : 0).split(separator: ";", omittingEmptySubsequences: false)
            .map { min(9_999, max(0, Int($0) ?? 0)) }
        let arg = p.first ?? 0, n = max(1, arg)
        if modes {
            guard command == "h" || command == "l" else { return }
            let on = command == "h"
            for value in p {
                switch value {
                case 1: applicationCursor = on
                case 7: wrap = on
                case 25: visibleCursor = on
                case 47, 1047, 1049:
                    if on && primary == nil { primary = grid; grid = Buffer(rows: rows) }
                    if !on, let saved = primary { grid = saved; primary = nil }
                    top = 0; bottom = rows - 1
                case 2004: bracketedPaste = on
                default: break
                }
            }
            return
        }
        switch command {
        case "m": attribute(p)
        case "A": grid.y = max(0, grid.y - n)
        case "B", "e": grid.y = min(rows - 1, grid.y + n)
        case "C", "a": grid.x = min(columns - 1, grid.x + n)
        case "D": grid.x = max(0, grid.x - n)
        case "E": grid.x = 0; grid.y = min(rows - 1, grid.y + n)
        case "F": grid.x = 0; grid.y = max(0, grid.y - n)
        case "G", "`": grid.x = min(columns - 1, n - 1)
        case "d": grid.y = min(rows - 1, n - 1)
        case "H", "f":
            grid.y = min(rows - 1, n - 1)
            grid.x = min(columns - 1, max(0, (p.count > 1 ? p[1] : 1) - 1))
        case "K": eraseLine(arg)
        case "J":
            if arg == 0 || arg == 1 { eraseLine(arg) }
            if arg <= 2 {
                for i in 0..<rows where arg == 2 || (arg == 0 ? i > grid.y : i < grid.y) { grid.lines[i] = [] }
            } else if arg == 3 { history = [] }
        case "L": scrollDown(from: grid.y, count: n)
        case "M": scrollUp(from: grid.y, count: n)
        case "S": scrollUp(from: top, count: n)
        case "T": scrollDown(from: top, count: n)
        case "@", "P", "X":
            let length = min(columns - grid.x, n)
            while grid.lines[grid.y].count < grid.x + length { grid.lines[grid.y].append(Cell()) }
            if command != "@" { grid.lines[grid.y].removeSubrange(grid.x..<(grid.x + length)) }
            if command != "P" {
                grid.lines[grid.y].insert(contentsOf: Array(repeating: Cell(), count: length), at: grid.x)
                if grid.lines[grid.y].count > columns { grid.lines[grid.y].removeSubrange(columns...) }
            }
        case "r":
            let end = p.count > 1 && p[1] > 0 ? min(rows, p[1]) : rows
            if n < end { top = n - 1; bottom = end - 1; grid.x = 0; grid.y = 0 }
        case "s": grid.saved = (grid.x, grid.y)
        case "u": restoreCursor()
        default: break
        }
    }

    private mutating func attribute(_ values: [Int]) {
        var i = 0
        while i < values.count {
            let a = values[i]
            switch a {
            case 0: style = Style()
            case 1: style.bold = true
            case 22: style.bold = false
            case 7: style.inverse = true
            case 27: style.inverse = false
            case 30...37: style.foreground = a - 30
            case 90...97: style.foreground = a - 90 + 8
            case 40...47: style.background = a - 40
            case 100...107: style.background = a - 100 + 8
            case 39: style.foreground = nil
            case 49: style.background = nil
            case 38, 48:
                if i + 2 < values.count && values[i + 1] == 5 {
                    i += 2
                    if a == 38 { style.foreground = values[i] } else { style.background = values[i] }
                } else if i + 4 < values.count && values[i + 1] == 2 {
                    let rgb = 256 + min(255, values[i+2]) * 65536 + min(255, values[i+3]) * 256 + min(255, values[i+4])
                    if a == 38 { style.foreground = rgb } else { style.background = rgb }
                    i += 4
                }
            default: break
            }
            i += 1
        }
    }

    func render(cursor: Bool, _ append: (String, Style) -> Void) {
        if primary == nil && !history.isEmpty { append(history.joined(separator: "\n") + "\n", Style()) }
        var style = Style()
        var run = ""
        let end = max(grid.y, grid.lines.lastIndex(where: { !$0.isEmpty }) ?? 0)
        for (y, line) in grid.lines.prefix(end + 1).enumerated() {
            let show = cursor && visibleCursor && grid.y == y
            let x = min(columns - 1, grid.x)
            for column in 0..<max(line.count, show ? x + 1 : 0) {
                var cell = column < line.count ? line[column] : Cell()
                if show && x == column { cell.style.inverse.toggle() }
                if cell.style != style {
                    if !run.isEmpty { append(run, style) }
                    style = cell.style; run = ""
                }
                run += cell.text
            }
            if y < end { run += "\n" }
        }
        append(run, style)
    }
}
