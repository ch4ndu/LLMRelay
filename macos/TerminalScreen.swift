import Darwin
import Foundation

// Shared only for read-only width queries. Never install it as the process locale.
private final class TerminalLocale: @unchecked Sendable {
    static let shared = TerminalLocale()
    private let locale: locale_t? = newlocale(Int32(LC_CTYPE_MASK), "en_US.UTF-8", nil)
        ?? newlocale(Int32(LC_CTYPE_MASK), "UTF-8", nil)

    deinit {
        if let locale { freelocale(locale) }
    }

    func width(_ scalar: Unicode.Scalar) -> Int32 {
        if scalar.value < 128 { return 1 }
        guard let locale, let previous = uselocale(locale) else { return wcwidth(wchar_t(scalar.value)) }
        defer { _ = uselocale(previous) }
        return wcwidth(wchar_t(scalar.value))
    }
}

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

    // An empty cell continues the glyph immediately to its left. An edit
    // cutting between them must leave a blank in either surviving column.
    private static func clearSplitGlyph(in line: inout [Cell], at boundary: Int) {
        guard boundary > 0, boundary < line.count, line[boundary].text.isEmpty else { return }
        line[boundary - 1] = Cell()
        line[boundary] = Cell()
    }

    private static func truncate(_ line: inout [Cell], to width: Int) {
        guard line.count > width else { return }
        clearSplitGlyph(in: &line, at: width)
        line.removeSubrange(width...)
    }

    private struct Buffer {
        var lines: [[Cell]]
        var x = 0
        var y = 0
        var saved = (0, 0)
        init(rows: Int) { lines = Array(repeating: [], count: rows) }
    }

    private enum Escape { case normal, escape, csi, ignoreOne, string, stringEscape }
    private var osc = false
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
    private(set) var discardedRows = 0

    var hasCompleteDisplay: Bool {
        utf8.isEmpty && escape == .normal && grid.lines.contains { line in
            line.contains { !$0.text.isEmpty && !$0.text.allSatisfy(\.isWhitespace) }
        }
    }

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
            next.lines = next.lines.dropFirst(shift).prefix(height).map { line in
                var clipped = line
                Self.truncate(&clipped, to: width)
                return clipped
            }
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
            if (osc && ch.value == 7) || ch.value == 156 || (escape == .stringEscape && ch == "\\") { escape = .normal }
            else { escape = .string }
        case .ignoreOne: escape = .normal
        case .escape:
            escape = .normal
            switch ch {
            case "[": escape = .csi; parameters = ""
            case "]", "P", "X", "^", "_": osc = ch == "]"; escape = .string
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
            case 144, 152, 157...159: osc = ch.value == 157; escape = .string
            case 32...126, 160...: write(ch)
            default: break
            }
        }
    }

    private mutating func write(_ scalar: Unicode.Scalar) {
        let width = TerminalLocale.shared.width(scalar)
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
            else if wide { return }
            else { grid.x = columns - 1 }
        }
        let last = grid.x + (wide ? 1 : 0)
        Self.clearSplitGlyph(in: &grid.lines[grid.y], at: grid.x)
        Self.clearSplitGlyph(in: &grid.lines[grid.y], at: last + 1)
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
        if history.count > 2_000 {
            history.removeFirst(100)
            discardedRows += 100
        }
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
        case 0: Self.truncate(&grid.lines[grid.y], to: grid.x)
        case 1:
            Self.clearSplitGlyph(in: &grid.lines[grid.y], at: grid.x + 1)
            for i in 0..<min(grid.x + 1, grid.lines[grid.y].count) { grid.lines[grid.y][i] = Cell() }
        case 2: grid.lines[grid.y] = []
        default: break
        }
    }

    private mutating func control(_ command: Unicode.Scalar) {
        let modes = parameters.first == "?"
        let body = parameters.dropFirst(modes ? 1 : 0)
        guard body.utf8.allSatisfy({ (48...57).contains($0) || $0 == 59 || $0 == 58 }) else { return }
        if command == "m" && !modes {
            attribute(body.split(separator: ";", omittingEmptySubsequences: false))
            return
        }
        guard !body.contains(":") else { return }
        var p = [Int]()
        for field in body.split(separator: ";", omittingEmptySubsequences: false) {
            guard let value = field.isEmpty ? 0 : Int(field) else { return }
            p.append(min(9_999, value))
        }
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
            Self.clearSplitGlyph(in: &grid.lines[grid.y], at: grid.x)
            while grid.lines[grid.y].count < grid.x + length { grid.lines[grid.y].append(Cell()) }
            if command != "@" {
                Self.clearSplitGlyph(in: &grid.lines[grid.y], at: grid.x + length)
                grid.lines[grid.y].removeSubrange(grid.x..<(grid.x + length))
            }
            if command != "P" {
                grid.lines[grid.y].insert(contentsOf: Array(repeating: Cell(), count: length), at: grid.x)
                Self.truncate(&grid.lines[grid.y], to: columns)
            }
        case "r":
            let end = p.count > 1 && p[1] > 0 ? min(rows, p[1]) : rows
            if n < end { top = n - 1; bottom = end - 1; grid.x = 0; grid.y = 0 }
        case "s" where parameters.isEmpty: grid.saved = (grid.x, grid.y)
        case "u" where parameters.isEmpty: restoreCursor()
        default: break
        }
    }

    private mutating func attribute(_ fields: [Substring]) {
        var style = self.style
        var i = 0
        while i < fields.count {
            var parts = fields[i].split(separator: ":", omittingEmptySubsequences: false)
            i += 1
            guard let code = parts.first, let a = code.isEmpty ? 0 : Int(code) else { return }
            if parts.count > 1 && a != 38 && a != 48 && a != 58 { continue }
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
            case 38, 48, 58:
                // Consume underline colour too, so its components cannot become attributes.
                if parts.count == 1 {
                    guard i < fields.count, let mode = Int(fields[i]), mode == 2 || mode == 5 else { return }
                    let end = i + (mode == 2 ? 4 : 2)
                    guard end <= fields.count else { return }
                    parts.append(contentsOf: fields[i..<end])
                    i = end
                }
                let color: Int
                if parts[1] == "5", parts.count == 3, let index = UInt8(parts[2]) {
                    color = Int(index)
                } else if parts[1] == "2", parts.count == 5 ||
                            (parts.count == 6 && (parts[2].isEmpty || parts[2] == "0")) {
                    let rgb = parts.suffix(3).compactMap { UInt8($0) }
                    guard rgb.count == 3 else { return }
                    color = 256 + Int(rgb[0]) * 65536 + Int(rgb[1]) * 256 + Int(rgb[2])
                } else { return }
                if a == 38 { style.foreground = color }
                if a == 48 { style.background = color }
            default: break
            }
        }
        self.style = style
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
