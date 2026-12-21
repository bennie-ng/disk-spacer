import AppKit

/// Test hooks, used to produce screenshots of the real window from inside the
/// app (no screen-recording permission needed). Without these variables it does nothing.
///   DISK_SPACER_PATH=Users/someone   open this folder first
///   DISK_SPACER_SELECT=unaccounted       select a row (by id)
///   DISK_SPACER_APPEARANCE=dark          dark or light
///   DISK_SPACER_WAIT=20                  seconds to let a scan run first
///   DISK_SPACER_SNAPSHOT=/path/out.png   save the window as a PNG, then quit
@MainActor func runSnapshotRequest(_ model: Model) async {
    let env = ProcessInfo.processInfo.environment
    if let appearance = env["DISK_SPACER_APPEARANCE"] {
        NSApp.appearance = NSAppearance(named: appearance == "dark" ? .darkAqua : .aqua)
    }
    guard let output = env["DISK_SPACER_SNAPSHOT"] else { return }
    try? await Task.sleep(for: .seconds(Double(env["DISK_SPACER_WAIT"] ?? "") ?? 0))
    try? await Task.sleep(for: .seconds(1.5))
    for name in (env["DISK_SPACER_PATH"] ?? "").split(separator: "/") {
        guard let row = model.rows.first(where: { $0.name == name }), case .folder(let f) = row.kind else { break }
        await model.enter(f)
    }
    if let id = env["DISK_SPACER_SELECT"] {
        model.selection = id
        await model.loadUnreadable()
    }
    try? await Task.sleep(for: .seconds(1.5))
    if let view = NSApp.windows.first(where: { $0.isVisible })?.contentView?.superview,
       let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
        view.cacheDisplay(in: view.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: output))
    }
    NSApp.terminate(nil)
}
