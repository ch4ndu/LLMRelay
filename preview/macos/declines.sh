#!/bin/sh
# Disposable, unlinked input review. The manager pins both files outside this tree.
set -euC
export LC_ALL=C PATH=/usr/bin:/bin
umask 077
recipe=preview/macos/declines.sh
pins=preview/macos/declines.sha256
build=preview/macos/build.sh
root=.local/mac-preview
sources="macos preview scripts/build-macos-menu.sh scripts/check-macos-fixtures.swift scripts/macos_sources.py scripts/verify.sh"
out=
created=

refuse() {
    echo "Declined projection: $*" >&2
    exit 1
}

finish() {
    status=$?
    set +e
    trap - EXIT
    trap '' HUP INT TERM
    if [ "$status" -ne 0 ] && [ -n "$out" ] && [ ! -L .local ] && [ ! -L "$root" ] && [ -d "$out" ] && [ ! -L "$out" ]; then
        for name in $created; do
            output="$out/$name.swift"
            [ ! -L "$output" ] && [ -f "$output" ] && rm -f "$output"
        done
        rmdir "$out"
    fi
    exit "$status"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM

check_inputs() {
    for dir in macos macos/Icons macos/Preview macos/Preview/Examples macos/Production \
        preview preview/macos scripts .local "$root"; do
        [ -d "$dir" ] && [ ! -L "$dir" ] || refuse "$dir"
    done
    [ "$(find $sources -type d -print | wc -l)" -eq 7 ] || refuse "unclassified directory"
    # Original Git modes may be narrowed by the manager's private umask.
    invalid=$(find $sources ! -type d ! \( -type f -links 1 \( \
        \( \( -path scripts/verify.sh -o -path "$build" \) \( -perm 0700 -o -perm 0755 \) \) -o \
        \( ! -path scripts/verify.sh ! -path "$build" \( -perm 0600 -o -perm 0644 \) \) \
    \) \) -print)
    [ -z "$invalid" ] || refuse "linked, special or wrong-mode path"
    pair=$(shasum -a 256 "$recipe" "$pins")
    digest=$(printf '%s\n' "$pair" | shasum -a 256)
    [ "$digest" = "$1  -" ] || refuse "unreviewed pair"
    ! grep -Evq '^[0-9a-f]{64}  (\./[A-Za-z]+\.swift|(macos|scripts)/[A-Za-z0-9_./-]+)$' "$pins" || refuse "malformed row"
    names=$(cut -c 67- "$pins")
    [ "$(printf '%s\n' "$names" | wc -l)" -eq 164 ] && printf '%s\n' "$names" | sort -uc || refuse "row inventory"
    repeated=$(printf '%s\n' "$names" | sed -n '/^macos\/.*\.swift$/s|.*/||p' | tr A-Z a-z | sort | uniq -d)
    [ -z "$repeated" ] || refuse "ambiguous Swift filename"
    # build.sh holds the pair digest, so pinning it here would be circular.
    expected=$({ printf '%s\n' "$names" | grep -v '^\./'; printf '%s\n' "$build" "$recipe" "$pins"; } | sort)
    [ "$(find $sources ! -type d -print | sort)" = "$expected" ] || refuse "inventory drift"
    grep -E '  (macos|scripts)/' "$pins" | shasum -a 256 -c > /dev/null
}

[ "$#" -eq 1 ] && [ "$0" = "$recipe" ] || refuse "expected reviewed pair digest"
check_inputs "$1"
out=$(mktemp -d "$root/declines.XXXXXXXX")
project() {
    [ -d "$out" ] && [ ! -L "$out" ] || refuse "$out"
    [ ! -L "$out/$1.swift" ] && [ ! -e "$out/$1.swift" ] || refuse "$1"
    # The body runs only after noclobber creates this output, so cleanup may remove it.
    {
        created="$created $1"
        sed -e "$2
" "macos/$1.swift"
    } > "$out/$1.swift" || return
}

# An empty output omits its whole source from the build.
project AcceptedExport d
project ReportReader d

project AgentPaneMenu '221d
1135,1142d
1271,1275d
1293s/guard /guard desktop.page == .chat || desktop.editedForm == nil, /
1320,1499c\
        return .terminateCancel'

project Automation '37i\
    let origin: DesktopModel.EditOrigin\
    let recordID: UUID?\
    var ownsRecord: Bool { current && origin == model.editOrigin && recordID != nil && recordID == model.liveEdit?.record }
43c\
    init(_ model: DesktopModel, recordID: UUID? = nil) {\
        origin = model.editOrigin\
        self.recordID = recordID
103c\
    @State private var mount = UUID()\
    @State private var record = UUID()\
    private var ownsEditor: Bool { scope.current && scope.origin == scope.model.editOrigin && scope.model.mountID == mount }\
    private var editorScope: AutomationScope { AutomationScope(scope.model, recordID: record) }\
    private var editor: Binding<J?> {\
        Binding(get: { editing }, set: { [record] value in\
            guard ownsEditor, self.record == record else { return }\
            self.record = UUID()\
            editing = value\
        })\
    }\
    private var discardRecord: () -> Void {\
        { [record] in if self.record == record { leaveEditor(for: section) } }\
    }\
    private func bindEditor() {\
        scope.model.installReader(mount, scope.origin) { [tab = $section, item = $editing, draft = $note, task = $taskEdit, id = $record] in\
            (nil, tab.wrappedValue, item.wrappedValue == nil ? nil : id.wrappedValue,\
             draft.wrappedValue?.dirty == true || task.wrappedValue != nil)\
        }\
    }
115,118c\
        guard ownsEditor, editing == nil || (note?.dirty != true && taskEdit == nil) else { return }
123s/editing = nil/editor.wrappedValue = nil/
127d
151i\
                        guard ownsEditor, editing == nil else { return }
152s/editing =/editor.wrappedValue =/
169s/scope: scope, editing: \$editing/scope: editorScope, editing: editor/
170s/guard scope.current/guard ownsEditor/
173s/editing =/editor.wrappedValue =/
176s/scope: scope, editing: \$editing/scope: editorScope, editing: editor/
177s/guard scope.current/guard ownsEditor/
179s/editing =/editor.wrappedValue =/
186i\
            bindEditor()\
            guard ownsEditor else { return }
187s/showRequestedSection()/showRequestedSection(scope.model.editRequest?.id)/
190c\
        .onChange(of: scope.origin) { _ in bindEditor() }\
        .onDisappear { scope.model.removeReader(mount) }\
        .onChange(of: scope.model.editRequest?.id, perform: showRequestedSection)
196,207d
210,212c\
    private func showRequestedSection(_ id: UUID?) {\
        guard ownsEditor, let next = scope.model.takeRequest(id, mount: mount)?.section,\
              scope.model.acceptsSection(next) else { return }
1138d
1205,1221d
1224,1243d
2575s/$/.id(scope.recordID)/
2748i\
        guard scope.ownsRecord else { return }
2767c\
        guard scope.ownsRecord, scope.model.liveEdit?.section == .templates, scope.model.canLeaveTemplate(editID) else { return }
2857c\
        .onChange(of: dirty) { if scope.ownsRecord { scope.model.trackEdits(editID, name: "template", dirty: $0) } }
3315s/$/.id(scope.recordID)/'

project ChangesWindow '668d
694,696d
700,716d
720,727d
730,737d
747,824d
1297s/guard /guard !remove, /
1359d
1528i\
        let current = model.taskID == target.request["task_id"].text && [.inbox, .decisions].contains(model.page)\
            && DecisionContext(model, page: model.page).showsResultDecision\
        guard current || model.allowsSelection(.decisions, project: target.key[2], task: target.request["task_id"].text) else { return }\
        showSummary = false
1869i\
                    guard model.allowsSelection(.decisions, project: scope.projectID, task: scope.taskID) else { return }
1923d
1953s/removing = note//
1969d
1972,1978d'

project Chat '507,514d
776i\
              terminal.currentRun, terminal.editorEnabled, window?.isKeyWindow == true,\
              window?.firstResponder === self, !isHiddenOrHasHiddenAncestor, !visibleRect.isEmpty, terminal.acceptsText(""),'
project ChatPlans '557s/ else { leaving = true }//
599,605d'
project ChatRecording '94s/saving = true//
109,110d
114,134d
137,232d'
project Decisions '2399,2406d
2447s/confirmingDiscard = true//'
project Diagnostics '1695,1723d
1827,1836d
1853,1883c\
        guard pathProblem == nil, !project.isNull, !reading, !model.readOnly, model.identity != nil,\
              model.page == .diagnostics else { return }\
        invalidate()\
        error = "File import is unavailable in Preview. No file was read."
1886,1898d
1930,1955d'
project DiffViewer '241s/ else { confirmDiscard = true }//
250,253d'
project EvidenceLinks '57,86d'
project FocusNavigation '332s/{$/{ [origin = model.editOrigin, owner = model.mountID] in/
333i\
                    guard !offline, !navigationBlocked, workspace.observed == .running, model.workspaceSetup == nil,\
                          origin == model.editOrigin, owner == model.mountID, selected.id == model.visibleProjectID,\
                          selected == model.state.row("projects", selected.id), model.acceptsPanel("Repository") else { return }
334s/model.page == .projects/model.projectArrival == model.editOrigin/'
project History '659s/expanded.toggle()/if !["report", "review"].contains(key["kind"].text) { expanded.toggle() }/
661s/if expanded/if expanded, !["report", "review"].contains(key["kind"].text)/
1899,1912d
1939,1950d
1976,1980d
1987,1994d
2020,2021d
2066,2083d'
project InboxDetail '92,94d
415s/openedReport = report//'
project LiveTeam '386d
424s/open(report)//
431,434d
437,447d'

project NativeClient '4957c\
    struct EditOrigin: Equatable {\
        let model: ObjectIdentifier\
        let route: DesktopBinding\
        let identity: DesktopIdentity?\
        let lesson: UUID\
        let registration: UUID?\
    }\
    var editOrigin: EditOrigin {\
        EditOrigin(model: ObjectIdentifier(self), route: binding, identity: identity,\
                   lesson: lessonGeneration, registration: addProjectRequest)\
    }\
    typealias LiveEdit = (panel: String?, section: AutomationSection?, record: UUID?, dirtyNotes: Bool)\
    @Published private var reader: (id: UUID, origin: EditOrigin, read: @MainActor () -> LiveEdit)?\
    var mountID: UUID? { reader?.id }\
    var liveEdit: LiveEdit? { reader?.origin == editOrigin ? reader?.read() : nil }\
    func installReader(_ id: UUID, _ origin: EditOrigin, read: @escaping @MainActor () -> LiveEdit) {\
        guard origin == editOrigin, reader == nil || mountID == id else { return }\
        reader = (id, origin, read)\
    }\
    func removeReader(_ id: UUID? = nil) {\
        guard id == nil || id == mountID else { return }\
        reader = nil\
        if id == nil || editRequest?.owner == id { editRequest = nil }\
    }\
    typealias EditRequest = (id: UUID, origin: EditOrigin, owner: UUID?, record: UUID?, panel: String?, section: AutomationSection?)\
    @Published private(set) var editRequest: EditRequest?\
    func takeRequest(_ id: UUID?, mount: UUID) -> EditRequest? {\
        guard let request = editRequest, request.id == id, mountID == mount, let liveEdit,\
              request.owner == nil || request.owner == mount else { return nil }\
        editRequest = nil\
        return request.origin == editOrigin && request.record == liveEdit.record ? request : nil\
    }\
    private(set) var projectArrival: EditOrigin?\
    var projectSetupPanel: String? {\
        get { editRequest?.panel }\
        set {\
            guard let panel = newValue, page == .projects, panel == "History" || projectArrival == editOrigin else { return }\
            editRequest = (UUID(), editOrigin, mountID, nil, panel, nil)\
        }\
    }\
    var requestedAutomationSection: AutomationSection? {\
        get { editRequest?.section }\
        set { editRequest = newValue.map { (UUID(), editOrigin, mountID, liveEdit?.record, nil, $0) } }\
    }\
    func acceptsPanel(_ panel: String) -> Bool {\
        guard !readOnly, !state.isNull, allowsSelection(.projects, project: visibleProjectID) else { return false }\
        guard page == .projects, !project.isNull, addProjectRequest == nil else { return true }\
        guard let current = liveEdit?.panel else { return false }\
        if let run = preparation, run.projectSetup, run.projectID == project.id { return true }\
        return panel == current || editedForm == nil\
    }\
    func acceptsSection(_ next: AutomationSection) -> Bool {\
        if project.isNull { return true }\
        guard let edit = liveEdit, let section = edit.section else { return false }\
        return next == section || edit.record == nil || (!edit.dirtyNotes && editedForm == nil)\
    }\
    func canLeaveTemplate(_ id: UUID) -> Bool {\
        !readOnly && !busy && confirmation == nil && pending == nil && terminalOwner.isEmpty\
            && liveEdit?.dirtyNotes == false && editedForms.keys.allSatisfy { $0 == id }\
    }
4969d
4986s/$/ { willSet { if newValue != addProjectRequest { removeReader() } } }/
5038i\
        willSet { if newValue != page { removeReader() } }
5071a\
        willSet { if page == .projects, newValue["kind"] != target["kind"] { removeReader() } }
5138i\
        willSet { if newValue != projectID { removeReader() } }
5162i\
        willSet { if page == .projects, newValue != taskID { removeReader() } }
5647,5693c\
        return false
5718i\
        guard editedForm == nil else { return false }
5722,5733c\
        return flushForms()
5961i\
        removeReader()
6641,6650d
6740s/guard /guard editedForm == nil || (page == self.page \&\& target.isNull), /
6807,6818s/canLeave(/editedForm == nil, canLeave(/
6843i\
        if page == .projects { projectArrival = editOrigin }
6848,6857s/canLeave(/editedForm == nil, canLeave(/
7004s/if !canLeave/if !acceptsSection(section) || !canLeave/
7188i\
        if editedForm != nil, page == .board, revision == state["revision"].text,\
           workspaceTickets.contains(where: { $0.id == ticket.id && $0.task == ticket.task }) { return }
7209i\
        if page == .projects { projectArrival = nil }
7232i\
        if page == .projects { projectArrival = editOrigin }
7290i\
    func allowsSelection(_ page: DesktopPage, project: String, task: String = "", session: String = "",\
                         target: J = .null, attentionID: String? = nil, focus: QueueFocus? = nil) -> Bool {\
        editedForm == nil || (page == self.page && projectID == project && self.target == target && taskID == task\
            && sessionID == session && focus == queueFocus && attentionID == targetAttentionID\
            && !(page == .inbox && queueFocus != nil && focus == .list && workspaceProjectID != project))\
    }
7293i\
        guard allowsSelection(page, project: project, task: task, session: session, target: target,\
                              attentionID: attentionID, focus: focus) else { return false }'

project Projects '253i\
    let origin: DesktopModel.EditOrigin
260i\
        origin = model.editOrigin
379,409c\
    struct Input: Equatable {\
        let origin: DesktopModel.EditOrigin\
        let bytes: Data\
        let attempt: Int\
    }
616s/folder?.input == input/folder?.input.utf8.elementsEqual(input.utf8) == true/
628,637d
640,663c\
                    .task(id: ProjectFolder.Input(origin: context.origin, bytes: Data(input.utf8), attempt: inspectionAttempt)) { [inspectionAttempt] in\
                        guard !Task.isCancelled, path.utf8.elementsEqual(input.utf8), self.inspectionAttempt == inspectionAttempt,\
                              request == model.addProjectRequest, context.origin == model.editOrigin else { return }\
                        folder = input.isEmpty ? nil : ProjectFolder(input: input, problem: "Folder checks are unavailable in Preview.")
770i\
    @State private var mount = UUID()\
    private func bindPanel() {\
        model.installReader(mount, context.origin) { [panel = $panel] in (panel.wrappedValue, nil, nil, false) }\
    }
777,779c\
    private func requestedPanel(_ id: UUID?) {\
        guard context.origin == model.editOrigin, let target = model.takeRequest(id, mount: mount)?.panel else { return }
817s/context: context/context: context, mount: mount/
846,848c\
        .onAppear {\
            bindPanel()\
            requestedPanel(model.editRequest?.id)\
            if model.mountID == mount { model.currentProjectPanel = panel }\
        }\
        .onChange(of: context.origin) { _ in bindPanel() }\
        .onDisappear { model.removeReader(mount) }\
        .onChange(of: panel) { if model.mountID == mount { model.currentProjectPanel = $0 } }\
        .onChange(of: model.editRequest?.id, perform: requestedPanel)
865s/folder?.input == input/folder?.input.utf8.elementsEqual(input.utf8) == true/
876,884d
888,908c\
            .task(id: ProjectFolder.Input(origin: context.origin, bytes: Data(input.utf8), attempt: retry)) { [retry] in\
                guard !Task.isCancelled, path.utf8.elementsEqual(input.utf8), self.retry == retry,\
                      context.origin == context.model.editOrigin, project == context.model.project else { return }\
                folder = ProjectFolder(input: input, problem: "Folder checks are unavailable in Preview.")
1287i\
    let mount: UUID\
    private func requestSetup() {\
        guard context.origin == context.model.editOrigin, context.model.mountID == mount,\
              context.model.liveEdit?.panel == "Tests", context.model.acceptsPanel("Setup") else { return }\
        context.model.openProjectSetup()\
    }
1310,1421s/context.model.openProjectSetup()/requestSetup()/'

project ProviderUpgrade '49s/importing = true//
74,87d
92,101d
115i\
        guard request == Self.statusRequest else {\
            guard !controlsDisabled, model.page == .providers, model.providerTab == .overview else { return }\
            notice = ""\
            error = "Preview only. No update or settings request was sent."\
            return\
        }
123s/guard /guard request == Self.statusRequest, /'
project RequirementEvidenceView '212,222d
226,231d'
project ReviewDelivery '350,351c\
                    if draft.current(model), preview["pr_url"].present {\
                        Button("Open PR on GitHub") {}.buttonStyle(.link)'
project Sessions '526d
531i\
        guard model.editedForm == nil, model.canDiscardEdits(), scope.current else { return }'
project StartFreshReview '385,394d
398,430d
487s/NSWorkspace.shared.activateFileViewerSelecting(\[URL(fileURLWithPath: path)\])//'
project TaskDocuments '72,77d
98,99d
103,106d
109,110d
113,129d
153s/openedReport = report//'
project TaskReport '130,156d
205,238d'
project TeamPresets '114s/archive = preset//
163,168d'
project WatchTerminal '788,794d
1239,1241d
1244i\
    private func displayPaste(_ event: NSEvent) -> Bool {\
        window?.firstResponder === self && event.modifierFlags.contains(.command)\
            && event.charactersIgnoringModifiers?.lowercased() == "v"\
    }
1245i\
        if displayPaste(event) { return true }
1247d
1256i\
        if displayPaste(event) { return }'

check_inputs "$1"
invalid=$(find "$out" ! \( -type f -links 1 -perm 0600 \) ! \( -type d -perm 0700 \) -print)
[ -z "$invalid" ] || refuse "linked, special or wrong-mode output"
expected=$(printf '.\n'; cut -c 67- "$pins" | grep '^\./')
[ "$(cd -P "./$out" && find . -print | sort)" = "$expected" ] || refuse "output inventory drift"
grep '  \./' "$pins" | (cd -P "./$out" && shasum -a 256 -c > /dev/null)
printf '%s\n' "$out"
