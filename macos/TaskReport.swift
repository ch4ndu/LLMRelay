import Foundation

struct ReportScope: Equatable {
    let identity: DesktopIdentity
    let projectID, taskID: String

    @MainActor func isCurrent(_ model: DesktopModel) -> Bool {
        !model.readOnly && model.identity == identity &&
            model.state.row("tasks", taskID)["project_id"].text == projectID && !projectID.isEmpty
    }
}

struct ReportSource: Equatable {
    enum Kind: String { case report, review, plan, single }
    let scope: ReportScope
    let attemptID: String
    let kind: Kind
    let id: String
}

enum ReportFormat: String { case markdown, html }

struct ReportEntry: Identifiable, Equatable {
    let scope: ReportScope
    let id, attemptID, resultID, provider, role, createdAt, path, name, sha256, revision: String
    let format: ReportFormat
    let superseded, saved: Bool

    fileprivate init(scope: ReportScope, value: J) throws {
        guard let format = ReportFormat(rawValue: value["format"].text) else { throw DesktopError.invalid }
        self.scope = scope
        self.format = format
        id = value.id
        attemptID = value["attempt_id"].text
        resultID = value["result_id"].text
        provider = value["provider"].text
        role = value["role"].text
        createdAt = value["created_at"].text
        path = value["path"].text
        name = value["name"].text
        sha256 = value["sha256"].text
        revision = value["revision"].text
        superseded = value["superseded"].flag
        saved = value["saved"].flag
    }
}

struct ReportPage {
    let documents: [ReportEntry]
    let nextCursor: String?
}

/// A read-only projection. A report never grants permission or changes an approval.
struct TaskReport: Identifiable, Equatable {
    let sourceKey: ReportSource
    let entry: ReportEntry?
    let kind: String
    let title: String
    let taskTitle: String
    let source: String
    let revision: String
    let status: String
    let text: String
    var format: ReportFormat { entry?.format ?? .markdown }
    var sha256: String { entry?.sha256 ?? desktopDigest(text) }
    var id: String { kind + "-" + source + "-" + revision + "-" + sha256 }

    @MainActor func isCurrent(_ model: DesktopModel, pinned: Bool = false) -> Bool {
        guard sourceKey.scope.isCurrent(model) else { return false }
        if pinned || entry != nil { return true }
        return Self.current(DecisionContext(model, page: model.page)).contains(self)
    }

    @MainActor static func current(_ context: DecisionContext) -> [Self] {
        let attempt = context.attempt
        guard let identity = context.identity, !attempt.id.isEmpty, context.current, context.targetMatches,
              context.task["project_id"] == context.project["id"], !context.project.id.isEmpty,
              !context.task.id.isEmpty else { return [] }
        let scope = ReportScope(identity: identity, projectID: context.project.id, taskID: context.task.id)
        func key(_ kind: ReportSource.Kind, _ id: String) -> ReportSource {
            ReportSource(scope: scope, attemptID: attempt.id, kind: kind, id: id)
        }
        let title = context.task["title"].text
        if context.single {
            guard context.boundResult else { return [] }
            let result = context.run["result"]
            var sections = [result["summary"].text]
            for row in result["acceptance_rows"].items {
                let evidence = row["evidence"].items.map { "- " + $0["kind"].text + " · " + $0["detail"].text }
                let heading = row["criterion"].text + " · " + row["status"].text
                sections.append(([heading] + evidence).joined(separator: "\n"))
            }
            return [Self(sourceKey: key(.single, result.id), entry: nil, kind: "single", title: "Single agent result",
                         taskTitle: title, source: result.id, revision: result["candidate_hash"].text,
                         status: desktopWords(result["state"].text).capitalized + " · " + result["created_at"].localTime,
                         text: sections.joined(separator: "\n\n"))]
        }
        var reports: [Self] = []
        let plan = attempt["plan"].text
        let planHash = attempt["plan_hash"].text
        if !plan.isEmpty && desktopDigest(plan) == planHash {
            let approved = attempt["plan_approved_at"].timestampDate != nil
            let waived = attempt["progression"].planReviewWaived
            let approval = waived ? "Review waived" : "Approved"
            reports.append(Self(sourceKey: key(.plan, planHash), entry: nil, kind: "plan", title: approved && !waived ? "Approved plan" : "Plan",
                                taskTitle: title, source: attempt.id, revision: planHash,
                                status: approved ? approval + " · " + attempt["plan_approved_at"].localTime : "For review",
                                text: plan))
        }
        for (kind, label) in [("plan", "Plan review"), ("code", "Code review"), ("final", "Final verification")] {
            let current = kind == "plan" ? planHash : attempt["candidate_hash"].text
            let view = attempt["progression"]
            let pinned = kind == "plan" ? view["plan"]["hash"] : view["candidate"]["manifest_hash"]
            let revision = current.isEmpty ? pinned.text : current
            // The bounded session list can omit old reviewers. Use the recorded
            // attempt and hash for display only. Decision checks remain separate.
            guard !revision.isEmpty, let review = context.task["reviews"].items.last(where: {
                $0["kind"].text == kind && $0["attempt_id"].text == attempt.id && $0["candidate_hash"].text == revision
            }), review["delivery_state"] == "finished", !review["verdict"].text.isEmpty, !review.id.isEmpty else { continue }
            let recheck = view["repair_cycles"].items.contains { $0["review_request_id"] == review["id"] }
            reports.append(Self(sourceKey: key(.review, review.id), entry: nil, kind: kind == "plan" ? "plan-review" : kind,
                                title: recheck ? "Retained code recheck" : label,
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
        <header><p>Argus Prime · \(escape(title))</p><h1>\(escape(taskTitle))</h1><p>\(escape(status))</p></header>
        <section>\(escape(text))</section>
        <footer><p>Task \(escape(sourceKey.scope.taskID)) · Run \(escape(sourceKey.attemptID))</p>
        <p>Source \(escape(source))</p><p>Revision \(escape(revision))</p></footer>
        </main></body></html>
        """
    }
}

enum ReportUnavailable: String, LocalizedError {
    case missing, unsafe, stale, tooLarge = "too_large", invalid, unavailable

    var errorDescription: String? {
        let reason: String
        switch self {
        case .missing: reason = "The file is missing."
        case .unsafe: reason = "Argus Prime cannot safely open this path."
        case .stale: reason = "This link belongs to an older version."
        case .tooLarge: reason = "The file is too large to preview."
        case .invalid: reason = "Argus Prime could not verify this document."
        case .unavailable: reason = "This document is unavailable."
        }
        return reason + " Look for a saved copy in Reports or History."
    }
}

extension ReportScope {
    @MainActor fileprivate func read(_ model: DesktopModel, _ request: J) async throws -> J {
        guard isCurrent(model) else { throw DesktopError.stale }
        var body = request
        body["project_id"] = .string(projectID)
        body["task_id"] = .string(taskID)
        let reply = try await model.read("/api/task-reports/read", body: body)
        guard isCurrent(model) else { throw DesktopError.stale }
        if let reason = ReportUnavailable(rawValue: reply["unavailable"].text) { throw reason }
        return reply
    }

    @MainActor func page(_ model: DesktopModel, source: ReportSource?, cursor: String?) async throws -> ReportPage {
        var body: J = ["kind": "list"]
        if let source {
            guard source.scope == self, source.kind == .report, !source.attemptID.isEmpty, !source.id.isEmpty else {
                throw DesktopError.stale
            }
            body["attempt_id"] = .string(source.attemptID)
            body["result_id"] = .string(source.id)
        }
        if let cursor { body["cursor"] = .string(cursor) }
        let reply = try await read(model, body)
        let entries = try reply["documents"].items.map { try ReportEntry(scope: self, value: $0) }
        let next = reply["next_cursor"]
        return ReportPage(documents: entries, nextCursor: next.isNull ? nil : next.text)
    }
}

extension TaskReport {
    @MainActor static func load(_ model: DesktopModel, entry: ReportEntry) async throws -> Self {
        guard entry.saved else { throw DesktopError.stale }
        let reply = try await entry.scope.read(model, [
            "kind": "document", "attempt_id": .string(entry.attemptID),
            "document_id": .string(entry.id), "sha256": .string(entry.sha256)
        ])
        let current = try ReportEntry(scope: entry.scope, value: reply["document"])
        guard current.id == entry.id, current.attemptID == entry.attemptID, current.sha256 == entry.sha256,
              current.resultID == entry.resultID, current.path == entry.path, current.format == entry.format,
              current.revision == entry.revision else { throw DesktopError.stale }
        let source = ReportSource(scope: entry.scope, attemptID: entry.attemptID, kind: .report, id: entry.resultID)
        return document(model, source, current, reply["content"].text)
    }

    @MainActor static func load(_ model: DesktopModel, source: ReportSource, reference: String) async throws -> Self {
        guard !source.attemptID.isEmpty, !source.id.isEmpty, !reference.isEmpty else { throw ReportUnavailable.invalid }
        let reply = try await source.scope.read(model, [
            "kind": "reference", "attempt_id": .string(source.attemptID), "source_kind": .string(source.kind.rawValue),
            "source_id": .string(source.id), "reference": .string(reference)
        ])
        let entry = try ReportEntry(scope: source.scope, value: reply["document"])
        return document(model, source, entry, reply["content"].text)
    }

    @MainActor private static func document(_ model: DesktopModel, _ source: ReportSource,
                                            _ entry: ReportEntry, _ text: String) -> Self {
        let status = entry.saved ? (entry.superseded ? "Saved · Older version" : "Saved") : "Current workspace file"
        let task = model.state.row("tasks", source.scope.taskID)
        return Self(sourceKey: source, entry: entry, kind: "document", title: entry.name,
                    taskTitle: task["title"].text, source: entry.id, revision: entry.revision,
                    status: status, text: text)
    }
}

extension TaskReport {
    // Keep the original destination for source matching. Only the host can authorize a read.
    static func references(in text: String) -> [String] {
        // Consume the whole link even when its destination fails the local path check.
        let label = #"\[(?:\\.|[^\[\]\\]|\[(?:\\.|[^\[\]\\])*+\])*+\]"#
        let destination = #"(?:<([^<>\r\n]*+)>|((?:\\.|[^\s()\\<>]|\((?:\\.|[^()\\\s])*+\))*+))"#
        let title = #"(?:\s++(?:"(?:\\.|[^"\\])*+"|'(?:\\.|[^'\\])*+'|\((?:\\.|[^()\\])*+\)))?"#
        let link = label + #"\(\s*+"# + destination + title + #"\s*+\)"#
        let bare = #"<([^<>\s]++)>|(?:\\ |[^\s<>"'\x60\[\]()])++"#
        guard let tokens = try? NSRegularExpression(pattern: link + "|" + bare) else { return [] }
        var seen = Set<Data>()
        var references: [String] = []
        for match in tokens.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            let group = (1..<match.numberOfRanges).first { match.range(at: $0).location != NSNotFound } ?? 0
            guard let range = Range(match.range(at: group), in: text) else { continue }
            var target = String(text[range])
            if group == 0 {
                while let last = target.last, ".,;:!?".contains(last) { target.removeLast() }
            }
            guard isLocalDocument(target), seen.insert(Data(target.utf8)).inserted else { continue }
            references.append(target)
        }
        return references
    }

    private static func isLocalDocument(_ target: String) -> Bool {
        let raw = target.prefix { $0 != "#" }.replacingOccurrences(of: "\\ ", with: " ")
        guard var path = raw.removingPercentEncoding, !path.contains("?"), !path.contains("\\"),
              path.rangeOfCharacter(from: .controlCharacters) == nil else { return false }
        if path.lowercased().hasPrefix("file://localhost/") {
            path.removeFirst("file://localhost".count)
        } else if path.lowercased().hasPrefix("file:///") {
            path.removeFirst("file://".count)
        }
        guard !path.hasPrefix("//"), !path.contains(":"), !path.split(separator: "/").contains("..") else { return false }
        return ["md", "markdown", "html", "htm"].contains((path as NSString).pathExtension.lowercased())
    }
}
