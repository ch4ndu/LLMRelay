import SwiftUI

struct ProjectInspection {
    let branch: String?
    let commit: String
    let identity: String
    let problem: String?
    let supportsRelink: Bool
    private let dirty: J

    var directSummary: String {
        if dirty == true { return (branch ?? "No branch selected") + " · " + commit.prefix(10) + " · Includes local edits." }
        return summary
    }

    var summary: String {
        let revision = (branch ?? "No branch selected") + " · " + commit.prefix(10)
        switch dirty {
        case .bool(true): return revision + " · Local edits stay out of the copy."
        case .bool(false): return revision + " · No local changes."
        default: return revision + " · Local edits weren’t checked."
        }
    }

    @MainActor static func inspect(path: String, model: DesktopModel, headOnly: Bool = false) async throws -> Self {
        let reply = try await model.read("/api/project-inspection", body: ["kind": headOnly ? "head" : "folder", "path": .string(path)])
        let issue: String?
        switch reply["problem"].text {
        case "no_commit": issue = "Save your first Git commit, then choose the folder again."
        case "submodules": issue = "This project uses Git submodules. AgentPane can’t copy them safely yet. Choose a project without submodules."
        case "unreadable":
            issue = headOnly ? "The folder is missing or unavailable. Check its location and access."
                : "AgentPane couldn’t read this Git project. Check folder access and choose the top-level project folder."
        default: issue = nil
        }
        return Self(branch: reply["branch"].isNull ? nil : reply["branch"].text, commit: reply["commit"].text,
                    identity: reply["identity"].text, problem: issue, supportsRelink: reply["supports_expected_head"].flag, dirty: reply["dirty"])
    }
}

struct TicketFolderReview {
    let key: [String]
    let inspection: ProjectInspection

    static func binding(_ project: J, _ identity: DesktopIdentity?) -> [String] {
        [identity?.instanceKey ?? "", identity?.incarnation ?? "", project.id, project["repository_path"].text,
         project["repository_identity"].text, project["base_revision"].text]
    }

    func change(in project: J) -> String? {
        if let issue = inspection.problem { return issue }
        if inspection.identity != project["repository_identity"].text {
            return "The saved folder now belongs to a different Git project. Restore the original folder."
        }
        let saved = project["base_revision"].text
        guard inspection.commit != saved else { return nil }
        return "The folder changed from commit \(saved.prefix(10)) to \(inspection.commit.prefix(10))."
    }
}

extension View {
    @MainActor func reviewTicketFolder(_ model: DesktopModel, project: J) -> some View {
        let key = TicketFolderReview.binding(project, model.identity)
        return task(id: key + [model.page.rawValue, model.taskID, String(model.readOnly)]) {
            guard !model.readOnly, !project.id.isEmpty, model.identity != nil else { return }
            // Recheck when entering a project or ticket, never during ordinary state polling.
            do {
                let observed = try await ProjectInspection.inspect(path: project["repository_path"].text, model: model, headOnly: true)
                guard !Task.isCancelled, key == TicketFolderReview.binding(project, model.identity) else { return }
                model.folderReview = TicketFolderReview(key: key, inspection: observed)
            } catch {
                // Older services can still check the baseline when queueing. Don't carry a stale warning across visits.
                if !Task.isCancelled && model.folderReview?.key == key { model.folderReview = nil }
            }
        }
    }
}

/// Browsing is read-only. Only the explicit Add button changes the draft.
@MainActor
struct GuideChooser: View {
    let project: J
    @Binding var paths: String
    @ObservedObject var model: DesktopModel
    var previewOnly = false
    @State private var showing = false

    var body: some View {
        Button(previewOnly ? "Find tests in project guides…" : "Browse saved guides…") { showing = true }
            .desktopAction(.secondary)
            .sheet(isPresented: $showing) {
                GuideBrowser(project: project, paths: $paths, model: model, previewOnly: previewOnly)
                    .id([project.id, project["base_revision"].text]).desktopDialog()
            }
    }
}

@MainActor
private struct GuideBrowser: View {
    @Environment(\.studio) private var studio
    let project: J
    @Binding var paths: String
    @ObservedObject var model: DesktopModel
    let previewOnly: Bool
    @Environment(\.dismiss) private var dismiss
    @State private var files: [String] = []
    @State private var truncated = false
    @State private var search = ""
    @State private var selection: String?
    @State private var preview: (path: String, content: String)?
    @State private var listIssue: String?
    @State private var previewIssue: String?
    @State private var loaded = false
    @State private var refresh = 0

    private var included: [String] {
        paths.components(separatedBy: .newlines).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }

    private var current: Bool {
        !model.readOnly && model.projectID == project.id &&
            model.project["base_revision"] == project["base_revision"] &&
            model.project["repository_identity"] == project["repository_identity"]
    }

    private func read(_ path: String? = nil) async throws -> J {
        guard current else { throw DesktopError.stale }
        let request: J = ["kind": "guides", "project_id": project["id"], "base_revision": project["base_revision"],
                          "path": path.map(J.string) ?? .null]
        return try await model.read("/api/project-inspection", body: request)
    }

    private func loadFiles() async {
        loaded = false
        listIssue = nil
        do {
            let result = try await read()
            try Task.checkCancellation()
            files = result["paths"].items.map(\.text)
            truncated = result["truncated"].flag
            loaded = true
        } catch {
            guard !Task.isCancelled else { return }
            listIssue = "Couldn’t load guides. Check folder access and the service version, then try again."
        }
    }

    private func loadPreview() async {
        preview = nil
        previewIssue = nil
        guard let path = selection else { return }
        do {
            let result = try await read(path)
            guard !Task.isCancelled, path == selection else { return }
            preview = (path, result["content"].text)
        } catch {
            guard !Task.isCancelled, path == selection else { return }
            previewIssue = "No preview available. Choose a committed text file without secrets, up to 256 KB."
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label(previewOnly ? "Project guides" : "Choose project instructions", systemImage: "book").font(studio.title)
            Text(previewOnly ? "Read project guides to find the recommended tests. No files or settings will change." : "Preview files from commit \(project["base_revision"].text.prefix(10)). Selected guides can be shared with agents. Leave out secrets.")
                .fixedSize(horizontal: false, vertical: true)
            if !current {
                Text("This project changed. Close this window and check the project before adding guides.")
            } else if let listIssue {
                Text(verbatim: listIssue)
                Button("Try again") { refresh += 1 }
            } else if !loaded {
                ProgressView("Finding guides…")
            } else {
                browser
            }
            Divider()
            HStack {
                if !previewOnly { StudioBadge("\(included.count) of 32 guides selected") }
                Spacer()
                Button("Done") { dismiss() }.desktopAction(.primary).keyboardShortcut(.cancelAction)
            }
        }
        .padding(18).frame(width: 710, height: 430)
        .task(id: refresh) { await loadFiles() }
        .task(id: selection) { await loadPreview() }
    }

    private var browser: some View {
        HStack(alignment: .top, spacing: 14) {
            VStack(alignment: .leading) {
                Text("Saved guides").font(.headline)
                TextField("Find a guide", text: $search).desktopFind().textFieldStyle(.roundedBorder)
                    .onChange(of: search) { _ in selection = nil }
                let matches = files.filter { search.isEmpty || $0.localizedCaseInsensitiveContains(search) }
                if matches.isEmpty {
                    Text(previewOnly ? "No guides found." : "No guides found. You can enter a path manually.").foregroundColor(.secondary)
                }
                List(matches, id: \.self, selection: $selection) { path in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: path).lineLimit(2).truncationMode(.middle)
                        let name = (path as NSString).lastPathComponent.lowercased()
                        let suggested = ["agents.md", "claude.md", "gemini.md", "contributing.md", "readme.md"].contains(name)
                        let scope = path.contains("/") ? "Subfolder" : "Project root"
                        Text(scope + (included.contains(path) ? " · Added" : suggested ? " · Suggested" : ""))
                            .font(.caption).foregroundColor(.secondary)
                    }.frame(minHeight: studio.row).tag(path)
                }
                if truncated { Text(previewOnly ? "Showing a limited list." : "Showing a limited list. Enter other paths manually.").font(.caption) }
            }.frame(width: 270)
            Divider()
            VStack(alignment: .leading, spacing: 8) {
                if let path = selection {
                    Text(verbatim: path).font(.headline).lineLimit(2).truncationMode(.middle)
                    if let preview, preview.path == path {
                        ScrollView {
                            Text(verbatim: preview.content.isEmpty ? "Empty file" : preview.content)
                                .font(.system(.callout, design: .monospaced)).textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }.id(path)
                        if !previewOnly && included.contains(path) {
                            Button("Remove from instructions") {
                                paths = included.filter { $0 != path }.joined(separator: "\n")
                            }
                        } else if !previewOnly {
                            Button("Add to instructions") {
                                guard current, selection == path, included.count < 32 else { return }
                                paths = (included + [path]).joined(separator: "\n")
                            }.desktopAction(.primary).disabled(included.count >= 32 || preview.content.isEmpty)
                        }
                    } else if let previewIssue {
                        Text(verbatim: previewIssue)
                    } else {
                        ProgressView("Loading preview…")
                    }
                } else {
                    Label("Select a file to preview it. Nothing is added automatically.", systemImage: "doc.text.magnifyingglass")
                        .foregroundColor(studio.muted)
                }
            }.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading).studioCard()
        }
    }
}
