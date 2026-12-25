import AppKit

/// Test hooks, used to produce screenshots of the real window from inside the
/// app (no screen-recording permission needed). Without these variables it does nothing.
///   DISK_SPACER_PATH=Users/someone   open this folder first
///   DISK_SPACER_SELECT=unaccounted       select a row (by id)
///   DISK_SPACER_APPEARANCE=dark          dark or light
///   DISK_SPACER_WAIT=20                  seconds to let a scan run first
///   DISK_SPACER_CLEANUP="Package caches" open the clean-up sheet at that group (any other value: at
///                                        the overview) and print what it lists
///   DISK_SPACER_ADVICE=1                 ask Claude for clean-up suggestions and print them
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
    if let group = env["DISK_SPACER_CLEANUP"] {  // open the clean-up sheet, at the named group if there is one
        model.showAdvice = true
        try? await Task.sleep(for: .milliseconds(500))  // the sheet starts at the overview as it appears
        while model.cleanUp == nil { try? await Task.sleep(for: .milliseconds(100)) }
        if case .success(let groups) = model.cleanUp {
            if groups.contains(where: { $0.title == group }) { model.cleanUpDetail = group }
            for g in groups { print(String(format: "%8.1f GB  %@  %@ (%d)", Double(g.bytes) / 1e9, g.safe ? "safe " : "check", g.title, g.items.count)) }
        }
        try? await Task.sleep(for: .seconds(1))
    }
    if env["DISK_SPACER_ADVICE"] != nil {  // ask Claude, and take the picture of its answer
        model.showAdvice = true
        model.askForAdvice()
        while case .running = model.advice { try? await Task.sleep(for: .milliseconds(200)) }
        if case .failed(let message) = model.advice { print("advice failed: \(message)") }
        if case .done(let advice, _) = model.advice {
            print(advice.summary)
            for s in advice.suggestions { print(String(format: "%7.1f GB  %@  %@  [%@]", s.gigabytes, s.safety, s.path, s.title)) }
        }
        try? await Task.sleep(for: .seconds(1))
    }
    let sheet = NSApp.windows.first { $0.isVisible && $0.isSheet }
    if let view = (sheet ?? NSApp.windows.first(where: { $0.isVisible }))?.contentView?.superview,
       let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) {
        view.cacheDisplay(in: view.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: output))
    }
    model.showAdvice = false  // an open sheet would hold up quitting
    try? await Task.sleep(for: .milliseconds(600))
    NSApp.terminate(nil)
}

/// DISK_SPACER_TIME_NAV=1: opens and leaves folders, first through the model and then with
/// double-clicks on the first row, prints how long each took, and quits. The clicks only
/// land when the app was started with `open` (and --env, --stdout), so that its window is key.
@MainActor func runNavigationTiming(_ model: Model) async {
    guard ProcessInfo.processInfo.environment["DISK_SPACER_TIME_NAV"] != nil else { return }
    try? await Task.sleep(for: .seconds(2))
    func ms(_ since: Date) -> String { String(format: "%6.1f ms", Date().timeIntervalSince(since) * 1000) }
    /// Returns once the window has laid out and drawn what the model now holds.
    func drawn() async {
        await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
            DispatchQueue.main.async { DispatchQueue.main.async { done.resume() } }
        }
    }
    func largest() -> Folder? {
        for row in model.rows { if case .folder(let f) = row.kind { return f } }
        return nil
    }
    for _ in 0..<5 {
        guard let f = largest() else { break }
        let t = Date()
        await model.enter(f)
        let loaded = ms(t)
        await drawn()
        print("enter \(f.name.prefix(24)): loaded \(loaded), drawn \(ms(t)), \(model.rows.count) rows")
    }
    while !model.atTop {
        let t = Date()
        await model.goUp()
        let loaded = ms(t)
        await drawn()
        print("up: loaded \(loaded), drawn \(ms(t)), \(model.rows.count) rows")
    }
    guard let window = NSApp.windows.first(where: { $0.isVisible }) else { NSApp.terminate(nil); return }
    NSApp.activate(ignoringOtherApps: true)
    window.makeKeyAndOrderFront(nil)
    try? await Task.sleep(for: .milliseconds(500))
    func click(_ count: Int) {
        // The first row of the list, in window coordinates (origin bottom left).
        let at = NSPoint(x: 120, y: window.frame.height - 203)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            if let e = NSEvent.mouseEvent(with: type, location: at, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                          windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: count, pressure: 1) {
                NSApp.postEvent(e, atStart: false)  // through the queue, as a real click arrives
            }
        }
    }
    for _ in 0..<3 {
        let depth = model.stack.count, t = Date()
        click(1)
        try? await Task.sleep(for: .milliseconds(120))
        click(2)
        while model.stack.count == depth, Date().timeIntervalSince(t) < 3 { try? await Task.sleep(for: .milliseconds(5)) }
        let opened = ms(t)
        await drawn()
        print("double-click: \(model.stack.count > depth ? "opened \(model.stack.last?.name.prefix(24) ?? "")" : "did not open") after \(opened) (120 of them between the clicks), drawn \(ms(t)), \(model.rows.count) rows, key window \(window.isKeyWindow)")
    }
    NSApp.terminate(nil)
}
