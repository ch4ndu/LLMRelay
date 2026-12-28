import Foundation

struct InboxSnapshot: Codable {
    let count: Int
    let checked: Int64

    static var configured: Bool {
        (Bundle.main.object(forInfoDictionaryKey: "InboxAppGroup") as? String)?.hasPrefix("group.") == true
    }

    static var url: URL? {
        guard configured, let group = Bundle.main.object(forInfoDictionaryKey: "InboxAppGroup") as? String else {
            return nil
        }
        return FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)?
            .appendingPathComponent("inbox-count.json")
    }
}

#if WIDGET_EXTENSION
import SwiftUI
import WidgetKit

private struct InboxEntry: TimelineEntry {
    let date: Date
    let snapshot: InboxSnapshot?
}

private struct InboxProvider: TimelineProvider {
    func placeholder(in context: Context) -> InboxEntry {
        InboxEntry(date: Date(), snapshot: nil)
    }

    func getSnapshot(in context: Context, completion: @escaping (InboxEntry) -> Void) {
        completion(entries().first ?? placeholder(in: context))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<InboxEntry>) -> Void) {
        completion(Timeline(entries: entries(), policy: .never))
    }

    private func entries() -> [InboxEntry] {
        let now = Date()
        let unavailable = InboxEntry(date: now, snapshot: nil)
        guard let url = InboxSnapshot.url,
              let data = try? Data(contentsOf: url),
              let snapshot = try? JSONDecoder().decode(InboxSnapshot.self, from: data),
              (0...1000).contains(snapshot.count), snapshot.checked > 0 else { return [unavailable] }
        let checked = Date(timeIntervalSince1970: Double(snapshot.checked) / 1000)
        let expiry = checked.addingTimeInterval(30 * 60)
        guard checked <= now, now < expiry else { return [unavailable] }
        return [InboxEntry(date: now, snapshot: snapshot), InboxEntry(date: expiry, snapshot: nil)]
    }
}

private struct InboxView: View {
    let entry: InboxEntry

    var body: some View {
        if #available(iOS 17.0, *) {
            content.containerBackground(.background, for: .widget)
        } else {
            content.padding()
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Argus Prime", systemImage: "tray").font(.headline)
            if let snapshot = entry.snapshot {
                Text("\(snapshot.count) waiting").font(.title3).privacySensitive()
                Text(Date(timeIntervalSince1970: Double(snapshot.checked) / 1000), style: .time)
                    .font(.caption).privacySensitive()
            } else if InboxSnapshot.configured {
                Text("Count unavailable").font(.caption)
            }
            Text("Open inbox").foregroundStyle(.secondary)
        }
        .widgetURL(URL(string: "agentpane://inbox"))
    }
}

@main
struct AttentionWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "AttentionWidget", provider: InboxProvider()) { entry in
            InboxView(entry: entry)
        }
        .configurationDisplayName("Argus Prime inbox")
        .description("Open your inbox to check current requests.")
        .supportedFamilies([.systemSmall, .systemMedium])
    }
}
#endif
