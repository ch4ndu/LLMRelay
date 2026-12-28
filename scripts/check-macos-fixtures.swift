import Foundation

@main
struct MacFixtures {
    @MainActor static func main() async {
        let arguments = Array(CommandLine.arguments.dropFirst())
        do {
            if arguments == ["background"] {
                try await BackgroundFixture.run()
            } else if arguments.count == 2, arguments[0] == "slack", !arguments[1].isEmpty {
                try await OfflineFixture.run(fixtureURL: URL(fileURLWithPath: arguments[1]))
            } else {
                let usage = "Usage: check-macos-fixtures background | slack <fixture.json>\n"
                FileHandle.standardError.write(Data(usage.utf8))
                exit(2)
            }
        } catch {
            let message = "check-macos-fixtures: \(error.localizedDescription)\n"
            FileHandle.standardError.write(Data(message.utf8))
            exit(1)
        }
    }
}
