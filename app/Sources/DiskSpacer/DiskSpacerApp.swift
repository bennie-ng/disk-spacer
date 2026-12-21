import SwiftUI

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@main
struct DiskSpacerApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate
    @State private var model = Model()

    var body: some Scene {
        Window("Disk Spacer", id: "main") {
            ContentView(model: model)
        }
        .defaultSize(width: 780, height: 720)
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("Scan Again") { model.startScan() }
                    .keyboardShortcut("r")
                    .disabled(model.isScanning)
                Button("Reveal in Finder") { model.revealSelection() }
                    .keyboardShortcut("r", modifiers: [.command, .shift])
                    .disabled(model.selectedFolder == nil)
            }
            CommandGroup(after: .toolbar) {
                Button("Up One Level") { Task { await model.goUp() } }
                    .keyboardShortcut(.upArrow)
                    .disabled(model.atTop)
                Toggle("Sort by Change", isOn: $model.sortByChange)
            }
        }
    }
}
