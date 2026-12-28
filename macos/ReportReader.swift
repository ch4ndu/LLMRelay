import AppKit
import SwiftUI
import UniformTypeIdentifiers
import WebKit

@MainActor struct ReportReader: View {
    @ObservedObject var model: DesktopModel
    let report: TaskReport
    var closeWindow: (() -> Void)?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        ReportLayout {
            if report.isCurrent(model, pinned: closeWindow != nil) {
                DeliveryStatus(model: model, task: model.state.row("tasks", report.sourceKey.scope.taskID),
                               attemptID: report.sourceKey.attemptID)
                ReportContent(report: report, current: { report.isCurrent(model, pinned: closeWindow != nil) },
                              detach: self.detachAction, close: { self.close() })
                    .id(report.id)
            } else {
                StudioBadge("Report unavailable", .error)
                Text("Reopen this report from Reports or History.")
                Button("Close", action: close).desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }
        }
        .frame(minWidth: 760, idealWidth: 940, maxWidth: .infinity,
               minHeight: 440, idealHeight: 640, maxHeight: .infinity)
        .desktopDialog()
    }

    private var detachAction: (() -> Void)? {
        guard closeWindow == nil else { return nil }
        return { self.detach() }
    }

    private func close() {
        if let closeWindow { closeWindow() } else { dismiss() }
    }

    @MainActor private func detach() {
        guard report.isCurrent(model) else { return }
        dismiss()
        let window = ReportWindow(contentRect: .zero, styleMask: [.titled, .closable, .resizable, .miniaturizable],
                              backing: .buffered, defer: false)
        window.title = "Report — \(report.title) — \(report.taskTitle)"
        window.isReleasedWhenClosed = false
        let reader = ReportReader(model: model, report: report, closeWindow: { [weak window] in window?.close() })
        window.contentViewController = NSHostingController(rootView: reader)
        window.contentMinSize = NSSize(width: 760, height: 440)
        window.setContentSize(NSSize(width: 940, height: 640))
        window.center()
        window.present()
    }
}

// A detached window gets its studio environment inside desktopDialog.
private struct ReportLayout<Content: View>: View {
    @Environment(\.studio) private var studio
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(spacing: studio.gap, content: content).padding(studio.inset)
    }
}

private final class ReportWindow: NSWindow {
    private static var active: [ObjectIdentifier: ReportWindow] = [:]

    func present() {
        Self.active[ObjectIdentifier(self)] = self
        makeKeyAndOrderFront(nil)
    }

    override func close() {
        super.close()
        Self.active[ObjectIdentifier(self)] = nil
    }
}

@MainActor private struct ReportContent: View {
    @Environment(\.studio) private var studio
    let report: TaskReport
    let current: @MainActor () -> Bool
    let detach: (() -> Void)?
    let close: () -> Void
    @StateObject private var search = ReportSearch()
    @State private var source = false
    @State private var query = ""
    @State private var failure: String?
    @State private var export: ReportExport?
    @State private var message: String?
    @State private var details = false

    var body: some View {
        VStack(alignment: .leading, spacing: studio.rowGap) {
            HStack(spacing: studio.gap) {
                Image(systemName: "doc.richtext").font(.title2).foregroundColor(studio.colors.accent)
                    .frame(width: studio.row, height: studio.row)
                    .background(studio.colors.soft, in: RoundedRectangle(cornerRadius: studio.radius))
                VStack(alignment: .leading, spacing: studio.rowGap) {
                    Text(verbatim: report.taskTitle).font(studio.secondary).foregroundColor(studio.muted)
                        .help(Text(verbatim: report.taskTitle))
                    Text(verbatim: report.title).font(studio.title).help(Text(verbatim: report.title))
                }.lineLimit(1).truncationMode(.middle)
                Spacer()
                if let detach {
                    Button(action: detach) {
                        Label("Open in new window", systemImage: "macwindow.on.rectangle")
                    }.desktopAction(.secondary).fixedSize()
                }
                Button("Close", action: close).desktopAction(.secondary).keyboardShortcut(.cancelAction)
            }
            HStack {
                Text(verbatim: provenance).font(studio.secondary.weight(.semibold)).lineLimit(2)
                    .help(Text(verbatim: provenance))
                Spacer()
                Button { details.toggle() } label: {
                    Label("Report details", systemImage: "info.circle")
                }.desktopAction(.navigation).fixedSize()
                    .popover(isPresented: $details) {
                        VStack(alignment: .leading, spacing: studio.gap) {
                            Text("Report details").font(.headline)
                            ScrollView { metadata }.frame(maxHeight: 250)
                            Button("Close") { details = false }.desktopAction(.secondary).keyboardShortcut(.cancelAction)
                        }.padding(studio.inset).frame(width: 520).desktopDialog()
                    }
            }
            searchBar
            if let failure {
                Text(verbatim: failure).foregroundColor(studio.colors.warning)
            } else if !source {
                Text("Choose Original text to copy text or open a web link.")
                    .font(studio.secondary).foregroundColor(studio.muted)
            }
            Group {
                if source {
                    ReportText(text: report.text, search: search)
                } else {
                    ReportPreview(report: report, search: search) {
                        failure = "Couldn’t preview this report safely. Read the original text here or reopen the report."
                        source = true
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipShape(RoundedRectangle(cornerRadius: studio.radius))
            .overlay(RoundedRectangle(cornerRadius: studio.radius).stroke(studio.border).allowsHitTesting(false))
            if let message { Text(verbatim: message).foregroundColor(studio.colors.warning) }
            exportBar
            if let export {
                Text(verbatim: "Saved copy  \(export.url.path)").lineLimit(1).truncationMode(.middle)
                    .font(studio.code).help(Text(verbatim: export.url.path))
            }
        }.foregroundColor(studio.colors.text)
    }

    private var metadata: some View {
        VStack(alignment: .leading) {
            Text(verbatim: report.taskTitle)
            Text(verbatim: report.title)
            Text(verbatim: provenance)
            if let entry = report.entry {
                Text(verbatim: "Original path  \(entry.path)")
                Text(verbatim: "Result  \(entry.resultID)")
            }
            Text(verbatim: "Task  \(report.sourceKey.scope.taskID) · Run  \(report.sourceKey.attemptID)")
            Text(verbatim: "Source  \(report.source) · Version  \(report.revision.isEmpty ? "Unpublished" : report.revision)")
            Text(verbatim: "SHA-256  \(report.sha256)")
        }.font(studio.code).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
    }

    private var searchBar: some View {
        HStack(spacing: studio.rowGap) {
            Picker("View", selection: $source) {
                Text("Preview").tag(false)
                Text("Original text").tag(true)
            }.labelsHidden().pickerStyle(.segmented).fixedSize().disabled(failure != nil)
            TextField("Find in report", text: $query).desktopFind(priority: 10)
                .onSubmit { search.find(query) }
                .onChange(of: query) { search.find($0) }
            if search.missing { Text("No matches").font(studio.secondary).foregroundColor(studio.muted) }
            Button("Previous") { search.find(query, backwards: true) }.desktopAction(.navigation).disabled(query.isEmpty)
            Button("Next") { search.find(query) }.desktopAction(.navigation).disabled(query.isEmpty)
            if source { Button("Open selected link…", action: openLink).desktopAction(.navigation) }
        }.padding(.horizontal, studio.gap).background(studio.colors.paper, in: RoundedRectangle(cornerRadius: studio.radius))
    }

    private var exportBar: some View {
        HStack {
            Button("Save a copy…") { save(report.text, html: report.format == .html) }.desktopAction(.primary)
            if report.entry == nil { Button("Save HTML…") { save(report.html, html: true) }.desktopAction(.secondary) }
            Spacer()
            if let export {
                Button("Copy path") {
                    use(export, failure: "Couldn’t copy the path.") { url in
                        NSPasteboard.general.clearContents()
                        return NSPasteboard.general.setString(url.path, forType: .string)
                    }
                }.desktopAction(.navigation)
                Button("Show in Finder") {
                    use(export, failure: "Couldn’t show the copy in Finder.") {
                        NSWorkspace.shared.selectFile($0.path, inFileViewerRootedAtPath: "")
                    }
                }.desktopAction(.navigation)
                Button("Open copy in another app", action: { open(export) }).desktopAction(.secondary)
            } else {
                Text("Save a copy to use its path or open it in another app.").foregroundColor(studio.muted)
            }
        }
    }

    private var provenance: String {
        guard let entry = report.entry else { return report.status }
        return "\(report.status) · \(entry.provider) · \(entry.role) · \(J.string(entry.createdAt).localTime)"
    }

    @MainActor private func save(_ content: String, html: Bool) {
        let panel = NSSavePanel()
        let suffixes = html ? ["html", "htm"] : ["md", "markdown"]
        panel.allowedContentTypes = suffixes.compactMap { UTType(filenameExtension: $0) }
        panel.nameFieldStringValue = "Report-\(report.sha256.prefix(12)).\(suffixes[0])"
        panel.message = "Choose a new filename. Argus Prime won’t replace existing files."
        panel.isExtensionHidden = false
        guard panel.runModal() == .OK, let url = panel.url, current() else { return }
        let copy = ReportExport(url: url, data: Data(content.utf8), html: html)
        do {
            guard url.isFileURL, suffixes.contains(url.pathExtension.lowercased()) else {
                message = "Choose a filename ending in .\(suffixes.joined(separator: " or ."))."
                return
            }
            try copy.data.write(to: url, options: .withoutOverwriting)
            export = copy
            message = nil
        } catch let error as CocoaError where error.code == .fileWriteFileExists {
            message = "A file with this name already exists. Choose a different name."
        } catch {
            message = "Argus Prime could not save this copy. Choose a new filename in a writable folder."
        }
    }

    @MainActor private func openLink() {
        guard let view = search.source else { return }
        let selection = (view.string as NSString).substring(with: view.selectedRange())
        guard let url = URL(string: selection), ["https", "http"].contains(url.scheme?.lowercased() ?? ""),
              let host = url.host, !host.isEmpty, url.user == nil, url.password == nil,
              !selection.contains("\\"), selection.rangeOfCharacter(from: .whitespacesAndNewlines) == nil else {
            message = "Select a full web address starting with http:// or https:// in Original text."
            return
        }
        let alert = NSAlert()
        alert.messageText = "Open this link in your browser?"
        alert.informativeText = url.absoluteString
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Open link")
        guard alert.runModal() == .alertSecondButtonReturn, current() else { return }
        message = NSWorkspace.shared.open(url) ? nil : "The browser could not open the selected link. Check the address."
    }

    @MainActor private func use(_ copy: ReportExport, failure: String, action: (URL) -> Bool) {
        guard current(), copy.matches else {
            export = nil
            message = "Argus Prime cannot verify the saved copy. Save a new copy."
            return
        }
        message = action(copy.url) ? nil : failure + " Check the saved copy in Finder."
    }

    @MainActor private func open(_ copy: ReportExport) {
        if copy.html {
            let alert = NSAlert()
            alert.messageText = "Open this HTML copy outside Argus Prime?"
            alert.informativeText = "The browser may run scripts and load external content. Open only files you trust.\n\n" + copy.url.path
            alert.addButton(withTitle: "Cancel")
            alert.addButton(withTitle: "Open copy")
            guard alert.runModal() == .alertSecondButtonReturn else { return }
        }
        use(copy, failure: "Couldn’t open the copy.") { NSWorkspace.shared.open($0) }
    }
}

private struct ReportExport {
    let url: URL
    let data: Data
    let html: Bool

    var matches: Bool {
        let descriptor = Darwin.open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
        guard descriptor >= 0 else { return false }
        let file = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        var info = stat()
        guard fstat(descriptor, &info) == 0, info.st_mode & Darwin.S_IFMT == Darwin.S_IFREG,
              info.st_nlink == 1, info.st_size == data.count else { return false }
        do {
            return (try file.read(upToCount: data.count + 1) ?? Data()) == data
        } catch {
            return false
        }
    }
}

@MainActor private final class ReportSearch: ObservableObject {
    @Published private(set) var missing = false
    weak var preview: WKWebView?
    weak var source: NSTextView?
    private var query = ""
    private var request = 0

    func attach(_ view: NSView) {
        preview = view as? WKWebView
        source = view as? NSTextView
        find(query)
    }

    func find(_ value: String, backwards: Bool = false) {
        request += 1
        let token = request
        let changed = query != value
        query = value
        missing = false
        if let preview {
            let options = WKFindConfiguration()
            options.backwards = backwards
            options.wraps = true
            options.caseSensitive = false
            preview.find(value, configuration: options) { [weak self] result in
                guard let self, self.request == token else { return }
                self.missing = !value.isEmpty && !result.matchFound
            }
        } else if let source {
            let text = source.string as NSString
            let selection = source.selectedRange()
            let start = backwards ? 0 : NSMaxRange(selection)
            let end = backwards ? selection.location : text.length
            let options: NSString.CompareOptions = backwards ? [.caseInsensitive, .backwards] : [.caseInsensitive]
            var match = NSRange(location: NSNotFound, length: 0)
            if !changed && !value.isEmpty {
                match = text.range(of: value, options: options, range: NSRange(location: start, length: end - start))
            }
            if match.location == NSNotFound && !value.isEmpty { match = text.range(of: value, options: options) }
            if match.location == NSNotFound {
                missing = !value.isEmpty
                source.setSelectedRange(NSRange(location: 0, length: 0))
            } else {
                source.setSelectedRange(match)
                source.scrollRangeToVisible(match)
            }
        }
    }
}

private struct ReportText: NSViewRepresentable {
    @Environment(\.studio) private var studio
    let text: String
    let search: ReportSearch

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        if let view = scroll.documentView as? NSTextView {
            view.isEditable = false
            view.isRichText = false
            view.string = text
            DispatchQueue.main.async { [weak view] in
                if let view, view.window != nil { search.attach(view) }
            }
        }
        return scroll
    }

    func updateNSView(_ view: NSScrollView, context: Context) {
        guard let textView = view.documentView as? NSTextView else { return }
        studio.styleCodeView(textView)
        let paper = NSColor(studio.colors.paper)
        let ink = NSColor(studio.colors.text)
        if textView.backgroundColor != paper { textView.backgroundColor = paper }
        if textView.textColor != ink { textView.textColor = ink }
    }
}

// Let WebKit scroll, but keep report controls, links and drag sources out of hit testing.
private final class PassivePreview: WKWebView {
    override var acceptsFirstResponder: Bool { false }
    override func hitTest(_ point: NSPoint) -> NSView? {
        NSApp.currentEvent?.type == .scrollWheel ? super.hitTest(point) : nil
    }
    override func menu(for event: NSEvent) -> NSMenu? { nil }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { [] }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool { false }
}

private let previewBodySize: CGFloat = 15

private struct ReportPreview: NSViewRepresentable {
    @Environment(\.studio) private var studio
    let report: TaskReport
    let search: ReportSearch
    let failed: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(search: search, failed: failed) }

    func makeNSView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.defaultWebpagePreferences.allowsContentJavaScript = false
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        config.mediaTypesRequiringUserActionForPlayback = .all
        let view = PassivePreview(frame: .zero, configuration: config)
        let delegate = context.coordinator
        view.navigationDelegate = delegate
        view.uiDelegate = delegate
        view.allowsLinkPreview = false
        view.unregisterDraggedTypes()
        let rules = #"[{"trigger":{"url-filter":".*"},"action":{"type":"block"}}]"#
        let store: WKContentRuleListStore? = WKContentRuleListStore.default()
        guard let store else {
            DispatchQueue.main.async { failed() }
            return view
        }
        store.compileContentRuleList(forIdentifier: "AgentPaneReportDenyAll",
                                     encodedContentRuleList: rules) { [weak view, weak delegate] list, error in
            guard let view, let delegate, view.navigationDelegate === delegate else { return }
            guard let list, error == nil else { delegate.failed(); return }
            view.configuration.userContentController.add(list)
            let policy = """
            <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-src 'none'; object-src 'none'">
            <meta name="referrer" content="no-referrer">
            <meta http-equiv="x-dns-prefetch-control" content="off">
            """
            do {
                let body = report.format == .html ? report.text : try markdownPreview(report.text)
                delegate.initial = view.loadHTMLString(policy + body, baseURL: nil)
                if delegate.initial == nil { delegate.failed() }
            } catch {
                delegate.failed()
            }
        }
        return view
    }

    func updateNSView(_ view: WKWebView, context: Context) {
        let zoom = studio.bodySize / previewBodySize
        if view.pageZoom != zoom { view.pageZoom = zoom }
    }

    static func dismantleNSView(_ view: WKWebView, coordinator: Coordinator) {
        view.navigationDelegate = nil
        view.stopLoading()
    }

    @MainActor final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        let search: ReportSearch
        let failed: () -> Void
        var initial: WKNavigation?
        private var allowed = false

        init(search: ReportSearch, failed: @escaping () -> Void) {
            self.search = search
            self.failed = failed
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            guard !allowed, action.targetFrame?.isMainFrame == true, action.navigationType == .other,
                  action.request.url?.absoluteString == "about:blank", !action.shouldPerformDownload else {
                decisionHandler(.cancel)
                return
            }
            allowed = true
            decisionHandler(.allow)
        }

        func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                     decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
            decisionHandler(response.isForMainFrame && response.canShowMIMEType &&
                            response.response.url?.absoluteString == "about:blank" ? .allow : .cancel)
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            if navigation === initial { search.attach(webView) }
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            if navigation === initial { failed() }
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            if navigation === initial { failed() }
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { failed() }

        func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                     initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
            completionHandler(nil)
        }
    }
}

private func markdownPreview(_ text: String) throws -> String {
    let markdown = try AttributedString(markdown: text)
    var html = """
    <style>
    :root {color-scheme:light dark}
    body {font:\(previewBodySize)px/1.55 system-ui;margin:20px;overflow-wrap:anywhere}
    table {border-collapse:collapse} th,td {padding:6px 10px;border:1px solid #8888}
    th,code,pre {background:#8882} pre {padding:12px;white-space:pre-wrap}
    li p {margin:0} blockquote {border-left:3px solid #8888;padding-left:12px}
    </style>
    """
    var stack: [(id: Int, end: String)] = []
    for run in markdown.runs {
        // Intents are innermost first. Shared identities keep cells, rows and lists together across runs.
        let blocks = Array((run.presentationIntent?.components ?? []).reversed())
        var common = 0
        while common < min(stack.count, blocks.count), stack[common].id == blocks[common].identity {
            common += 1
        }
        while stack.count > common { html += stack.removeLast().end }
        for block in blocks.dropFirst(common) {
            let tag: String
            var attributes = ""
            switch block.kind {
            case .header(let level): tag = "h\(level)"
            case .paragraph: tag = "p"
            case .orderedList: tag = "ol"
            case .unorderedList: tag = "ul"
            case .listItem(let ordinal):
                tag = "li"
                attributes = " value=\"\(ordinal)\""
            case .codeBlock: tag = "pre"
            case .blockQuote: tag = "blockquote"
            case .table: tag = "table"
            case .tableHeaderRow: tag = "tr"
            case .tableRow: tag = "tr"
            case .tableCell:
                tag = blocks.contains { if case .tableHeaderRow = $0.kind { return true }; return false } ? "th" : "td"
            case .thematicBreak: tag = "hr"
            @unknown default: tag = "div"
            }
            html += "<\(tag)\(attributes)>"
            stack.append((block.identity, tag == "hr" ? "" : "</\(tag)>"))
        }
        var value = String(markdown[run.range].characters)
            .replacingOccurrences(of: "&", with: "&amp;")
            .replacingOccurrences(of: "<", with: "&lt;")
            .replacingOccurrences(of: ">", with: "&gt;")
        if let inline = run.inlinePresentationIntent {
            if inline.contains(.code) { value = "<code>\(value)</code>" }
            if inline.contains(.stronglyEmphasized) { value = "<strong>\(value)</strong>" }
            if inline.contains(.emphasized) { value = "<em>\(value)</em>" }
            if inline.contains(.lineBreak) { value += "<br>" }
        }
        html += value
    }
    while let block = stack.popLast() { html += block.end }
    return html
}
