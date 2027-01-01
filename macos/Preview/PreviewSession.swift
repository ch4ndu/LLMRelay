import Combine
import Foundation
import SwiftUI

typealias MacSettings = PreviewSettings
typealias WindowPreferences = EnvironmentObject<MacPreferences>

@MainActor
final class PreviewSettings: ObservableObject {
    enum Value: Equatable {
        case string(String), bool(Bool), integer(Int), double(Double), data(Data)

        var raw: Any {
            switch self {
            case .string(let value): return value
            case .bool(let value): return value
            case .integer(let value): return value
            case .double(let value): return value
            case .data(let value): return value
            }
        }
    }

    @Published private var values: [String: Value] = [:]
    private var retired = false

    func invalidate() {
        retired = true
        values.removeAll()
    }

    // Only absence selects the caller’s default. Empty data and explicit false are saved choices.
    subscript(key: String) -> Value? {
        get { values[key] }
        set {
            if !retired, values[key] != newValue { values[key] = newValue }
        }
    }

    var studioAppearance: StudioAppearance {
        StudioAppearance(values.compactMapValues { $0.raw as? String })
    }

    func string(forKey key: String) -> String? { self[key]?.raw as? String }
    func bool(forKey key: String) -> Bool { self[key]?.raw as? Bool ?? false }
    func data(forKey key: String) -> Data? { self[key]?.raw as? Data }
    func set(_ value: String, forKey key: String) { self[key] = .string(value) }
    func set(_ value: Bool, forKey key: String) { self[key] = .bool(value) }
    func set(_ value: Data, forKey key: String) { self[key] = .data(value) }
    func removeObject(forKey key: String) { self[key] = nil }
}

extension View {
    func settingsStore(_ store: MacSettings) -> some View {
        environmentObject(store)
    }
}

@MainActor
final class PreviewCopy {
    static let limit = 256 * 1024
    private var bytes: Data?
    private var retired = false

    func keep(_ text: String) -> Bool {
        bytes = nil
        guard !retired, !text.isEmpty, text.utf8.count <= Self.limit else { return false }
        bytes = Data(text.utf8)
        return true
    }

    func invalidate() {
        retired = true
        bytes = nil
    }
}

@propertyWrapper
struct MacSetting<Value>: DynamicProperty {
    @EnvironmentObject private var store: PreviewSettings
    private let key: String
    private let fallback: Value
    private let encode: (Value) -> PreviewSettings.Value?

    private init(_ key: String, fallback: Value, encode: @escaping (Value) -> PreviewSettings.Value?) {
        self.key = key
        self.fallback = fallback
        self.encode = encode
    }

    init(wrappedValue: String, _ key: String) where Value == String {
        self.init(key, fallback: wrappedValue) { .string($0) }
    }

    init(wrappedValue: Bool, _ key: String) where Value == Bool {
        self.init(key, fallback: wrappedValue) { .bool($0) }
    }

    init(wrappedValue: Int, _ key: String) where Value == Int {
        self.init(key, fallback: wrappedValue) { .integer($0) }
    }

    init(wrappedValue: Data, _ key: String) where Value == Data {
        self.init(key, fallback: wrappedValue) { .data($0) }
    }

    init(_ key: String) where Value == String? {
        self.init(key, fallback: nil) { $0.map(PreviewSettings.Value.string) }
    }

    init(_ key: String) where Value == Bool? {
        self.init(key, fallback: nil) { $0.map(PreviewSettings.Value.bool) }
    }

    init(_ key: String) where Value == Int? {
        self.init(key, fallback: nil) { $0.map(PreviewSettings.Value.integer) }
    }

    init(_ key: String) where Value == Double? {
        self.init(key, fallback: nil) { $0.map(PreviewSettings.Value.double) }
    }

    @MainActor var wrappedValue: Value {
        get { store[key].flatMap { $0.raw as? Value } ?? fallback }
        nonmutating set { store[key] = encode(newValue) }
    }

    @MainActor var projectedValue: Binding<Value> {
        Binding(get: { wrappedValue }, set: { wrappedValue = $0 })
    }
}

@MainActor
final class PreviewJournal: DesktopJournal {
    private let identity: DesktopIdentity
    private var forms = DesktopForms()
    private var progress: [RunProgress] = []
    private var evidence: [String: EvidenceLinks] = [:]
    private var retired = false

    init(identity: DesktopIdentity) {
        self.identity = identity
    }

    func invalidate() {
        retired = true
        forms = DesktopForms()
        progress.removeAll()
        evidence.removeAll()
    }

    private func requireSession(_ key: String) throws {
        guard !retired, key == identity.instanceKey, key.utf8.count == 64, key.allSatisfy(\.isHexDigit),
              !identity.incarnation.isEmpty else { throw DesktopError.stale }
    }

    func load(_ key: String, checkForms: Bool, finishTransitions: Bool) async throws -> SavedMutation? {
        try Task.checkCancellation()
        try requireSession(key)
        if checkForms { try forms.validate(for: key) }
        return nil
    }

    func save(_ record: SavedMutation, form: DesktopForm?, accessVersion: Int64?) async throws {
        throw DesktopError.unsupported
    }

    func remove(_ record: SavedMutation, resolution: JournalResolution) async throws {
        throw DesktopError.unsupported
    }

    nonisolated func workspaceJournals(_ key: String, expected: SavedMutation?, checkRequest: Bool) throws -> WorkspaceJournals {
        throw DesktopError.unsupported
    }

    nonisolated func ledgerDirectory(for key: String) throws -> URL {
        throw DesktopError.unsupported
    }

    func loadForms(_ key: String) async throws -> [DesktopForm] {
        try Task.checkCancellation()
        try requireSession(key)
        try forms.validate(for: key)
        return forms.records
    }

    func verifyForm(_ form: DesktopForm) throws {
        guard forms.records.contains(form) else { throw DesktopError.stale }
    }

    private func commit(_ updated: DesktopForms) throws {
        guard !retired else { throw DesktopError.stale }
        try updated.validate(for: identity.instanceKey)
        _ = try Self.encodedRecord(updated)
        forms = updated
    }

    func saveForm(_ form: DesktopForm, previous: DesktopForm?,
                  completion: @escaping @MainActor @Sendable (Bool) -> Void) {
        // A synchronous flush must see this write even before the model receives its callback.
        let result = Result { try flushForm(form, previous: previous, writing: nil, discard: false) }
        DispatchQueue.main.async { completion((try? result.get()) != nil) }
    }

    func flushForm(_ form: DesktopForm, previous: DesktopForm?, writing: DesktopForm?, discard: Bool) throws {
        try requireSession(form.scope.identity.instanceKey)
        guard form.scope.identity == identity, form.intent == nil,
              [previous, writing].compactMap({ $0 }).allSatisfy({
                  $0.id == form.id && $0.scope == form.scope && $0.intent == nil
              }) else { throw DesktopError.stale }
        if discard && previous == nil && writing == nil {
            guard !forms.records.contains(where: { $0.id == form.id }) else { throw DesktopError.stale }
            return
        }
        var updated = forms
        try updated.replace(id: form.id, previous: previous, next: discard ? nil : form, writing: writing)
        try commit(updated)
    }

    func moveTaskDraft(_ previous: DesktopForm, to next: DesktopForm) throws {
        try DesktopForms.checkTaskMove(previous, to: next)
        try move(previous, to: next)
    }

    func resumeReview(_ previous: DesktopForm, in scope: DesktopForm.Scope) throws -> DesktopForm {
        let next = try DesktopForms.resumedReview(previous, in: scope)
        try move(previous, to: next)
        return next
    }

    private func move(_ previous: DesktopForm, to next: DesktopForm) throws {
        guard next.scope.identity == identity else { throw DesktopError.stale }
        var updated = forms
        try updated.move(previous, to: next)
        try commit(updated)
    }

    func updateProgress(_ key: String, with entries: [RunProgress]) async throws -> [RunProgress] {
        try Task.checkCancellation()
        try requireSession(key)
        let updated = RunProgress.merge(entries, into: progress)
        if updated != progress {
            _ = try Self.encodedRecord(updated)
            progress = updated
        }
        return progress
    }

    func evidenceLinks(for result: EvidenceResult, replacing previous: EvidenceLinks?,
                       with next: EvidenceLinks?) async throws -> EvidenceLinks {
        try Task.checkCancellation()
        try requireSession(result.identity.instanceKey)
        guard result.identity == identity else { throw DesktopError.stale }
        let current = evidence[result.id] ?? EvidenceLinks(result: result.id)
        guard current.valid(for: result) else { throw DesktopError.storage }
        guard let next else { return current }
        for link in next.links {
            if case .media = link.source { throw DesktopError.unsupported }
        }
        guard previous == current, next.valid(for: result) else { throw DesktopError.stale }
        _ = try Self.encodedRecord(next)
        evidence[result.id] = next
        return next
    }
}
