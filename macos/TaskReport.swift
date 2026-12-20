import SwiftUI
import UniformTypeIdentifiers

/// A read-only projection. A report never grants permission or changes an approval.
struct TaskReport: Identifiable, Equatable {
    let key: [String]
    let kind: String
    let title: String
    let taskTitle: String
    let source: String
    let revision: String
    let status: String
    let text: String
    var id: String { kind + "-" + source }

    @MainActor static func current(_ context: DecisionContext) -> [Self] {
        let attempt = context.attempt
        guard !context.single, !attempt.id.isEmpty, context.current, context.targetMatches else { return [] }
        let key = context.key
        let title = context.task["title"].text
        var reports: [Self] = []
        let plan = attempt["plan"].text
        let planHash = attempt["plan_hash"].text
        if !plan.isEmpty && desktopDigest(plan) == planHash {
            let approved = attempt["plan_approved_at"].timestampDate != nil
            reports.append(Self(key: key, kind: "plan", title: approved ? "Approved plan" : "Plan",
                                taskTitle: title, source: attempt.id, revision: planHash,
                                status: approved ? "Approved · " + attempt["plan_approved_at"].localTime : "For review",
                                text: plan))
        }
        for (kind, label) in [("plan", "Plan review"), ("code", "Code review"), ("final", "Final verification")] {
            let revision = kind == "plan" ? planHash : attempt["candidate_hash"].text
            // The bounded session list can omit old reviewers. Use the recorded
            // attempt and hash for display only. Decision checks remain separate.
            guard !revision.isEmpty, let review = context.task["reviews"].items.last(where: {
                $0["kind"].text == kind && $0["attempt_id"].text == attempt.id && $0["candidate_hash"].text == revision
            }), review["delivery_state"] == "finished", !review["verdict"].text.isEmpty, !review.id.isEmpty else { continue }
            reports.append(Self(key: key, kind: kind == "plan" ? "plan-review" : kind, title: label,
                                taskTitle: title, source: review.id, revision: revision,
                                status: desktopWords(review["verdict"].text).capitalized,
                                text: review["feedback"].text.isEmpty ? "No additional comments were recorded." : review["feedback"].text))
        }
        return reports
    }

    var html: String {
        func escape(_ value: String) -> String {
            value.replacingOccurrences(of: "&", with: "&amp;")
                .replacingOccurrences(of: "<", with: "&lt;")
                .replacingOccurrences(of: ">", with: "&gt;")
                .replacingOccurrences(of: "\"", with: "&quot;")
                .replacingOccurrences(of: "'", with: "&#39;")
        }
        return """
        <!doctype html>
        <html lang="en"><head><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>\(escape(title)) · \(escape(taskTitle))</title>
        <style>
        :root {color-scheme:light dark}
        body {font:16px/1.6 system-ui,sans-serif;margin:0 auto;max-width:920px;padding:36px 24px;overflow-wrap:anywhere}
        header {border-bottom:1px solid #8888} h1 {line-height:1.2}
        section {white-space:pre-wrap;margin:24px 0} footer {border-top:1px solid #8888;font-size:14px}
        </style></head><body><main>
        <header><p>AgentPane · \(escape(title))</p><h1>\(escape(taskTitle))</h1><p>\(escape(status))</p></header>
        <section>\(escape(text))</section>
        <footer><p>Task \(escape(key[3])) · Run \(escape(key[4]))</p>
        <p>Source \(escape(source))</p><p>Revision \(escape(revision))</p></footer>
        </main></body></html>
        """
    }
}

@MainActor
struct ReportReader: View {
    @ObservedObject var model: DesktopModel
    let report: TaskReport
    @Environment(\.dismiss) private var dismiss
    @State private var message = ""

    private var current: Bool {
        model.page == .inbox && !model.readOnly && TaskReport.current(DecisionContext(model, page: .inbox)).contains(report)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(verbatim: report.title).font(.title2.bold())
            if current {
                Text(verbatim: report.taskTitle).font(.headline)
                Text(verbatim: report.status).foregroundColor(.secondary)
                Divider()
                ScrollView {
                    Text(verbatim: report.text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
                DisclosureGroup("Report details") {
                    Text(verbatim: "Source · " + report.source + "\nRevision · " + report.revision)
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
                if !message.isEmpty { Text(verbatim: message).textSelection(.enabled) }
            } else {
                Text("The task or report changed. Close this report and open the current revision.")
                Spacer()
            }
            HStack {
                if current { Button("Save HTML…") { save() } }
                Spacer()
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            }
        }.padding(22).frame(width: 670, height: 500)
    }

    private func save() {
        let panel = NSSavePanel()
        panel.title = "Save a copy of this report"
        panel.nameFieldStringValue = "AgentPane-" + report.kind + "-" + String(desktopDigest(report.source).prefix(8)) + ".html"
        panel.allowedContentTypes = [.html]
        panel.message = "Choose a new file. This report may contain private project details."
        guard panel.runModal() == .OK, let url = panel.url, current else { return }
        do {
            try Data(report.html.utf8).write(to: url, options: .withoutOverwriting)
            message = "Saved to " + url.path
        } catch {
            message = "Couldn’t save the report. Choose a new file in a writable folder."
        }
    }
}
