import AppKit
import Foundation
import Observation

/// Where the index and the scanner live. The environment variables are for
/// testing against other files; a normal launch uses the defaults.
struct Config {
    let db: String
    let spacer: String
    /// Optional folder to scan instead of the whole volume (testing only).
    let scanPath: String?

    static let current: Config = {
        let env = ProcessInfo.processInfo.environment
        let bundled = Bundle.main.executableURL!.deletingLastPathComponent().appendingPathComponent("spacer").path
        let support = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/disk-spacer/index.db").path
        return Config(db: env["DISK_SPACER_DB"] ?? support,
                      spacer: env["DISK_SPACER_BIN"] ?? bundled,
                      scanPath: env["DISK_SPACER_SCAN_PATH"])
    }()
}

enum ScanState: Equatable {
    case idle
    case running(since: Date)
    case failed(String)
}

struct ListRow: Identifiable {
    enum Kind { case folder(Folder), files, unaccounted, smaller(Int) }
    let id: String
    let kind: Kind
    let name: String
    let bytes: Int64
    let delta: Int64?
    var indented = false
}

@MainActor @Observable
final class Model {
    let config = Config.current
    var loaded: Loaded?
    var checked = false            // the first read of the index has finished
    var readError: String?
    var scanState: ScanState = .idle
    var selection: String?
    var sortByChange = false { didSet { rebuild() } }
    var showSmaller = false { didSet { rebuild() } }
    var rows: [ListRow] = []
    var unreadable: UnreadableGroups?
    var notice: String?

    private var stackIDs: [Int64] = []
    private var generation = 0
    private var process: Process?
    private var unreadableFor: Int64?

    var stack: [Folder] { loaded?.stack ?? [] }
    var current: Folder? { stack.last ?? loaded?.root }
    var isScanning: Bool { if case .running = scanState { return true } else { return false } }
    var atTop: Bool { stackIDs.isEmpty }
    var partial: Bool { loaded?.partial == true }
    /// The app scans the whole volume unless a test points it at one folder.
    var rootTitle: String {
        guard let l = loaded else { return "" }
        return l.scan.isMountRoot || l.partial && config.scanPath == nil ? "This Mac" : (l.root.name as NSString).lastPathComponent
    }

    /// Unaccounted bytes: the volume's used space minus what the scan saw.
    /// Only meaningful for a scan of the whole volume, and only shown when positive.
    var unaccountedBytes: Int64? {
        guard let l = loaded, l.scan.isMountRoot, atTop, l.scan.volumeUsed > l.root.total else { return nil }
        return l.scan.volumeUsed - l.root.total
    }

    /// What shares are measured against: the volume's used space at the top
    /// of a whole-volume scan, so folders and Unaccounted add up; else the folder.
    var denominator: Int64 {
        guard let l = loaded, let c = current else { return 1 }
        return max(1, unaccountedBytes != nil ? l.scan.volumeUsed : c.total)
    }

    init() {
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.process?.terminate() }
        }
    }

    // MARK: Reading the index

    func reload(keepNotice: Bool = false) async {
        generation += 1
        if !keepNotice { notice = nil }
        let mine = generation
        let index = Index(path: config.db), ids = stackIDs
        let result = await Task.detached { Result { try index.load(stack: ids) } }.value
        guard mine == generation else { return }
        checked = true
        switch result {
        case .success(let value):
            readError = nil
            loaded = value
            stackIDs = value?.stack.map(\.id) ?? []
            if unreadableFor != value?.scan.id { unreadable = nil }
            if selection == "unaccounted" { rebuild(); await loadUnreadable() }
        case .failure(let error):
            // Keep what is on screen; say why it could not be refreshed.
            readError = error.localizedDescription
        }
        rebuild()
    }

    func enter(_ folder: Folder) async { stackIDs.append(folder.id); selection = nil; showSmaller = false; await reload() }

    func goUp() async { await goTo(depth: stackIDs.count - 1) }

    /// Depth 0 is the root.
    func goTo(depth: Int) async {
        guard depth >= 0, depth < stackIDs.count else { return }
        let left = stackIDs[depth]
        stackIDs.removeSubrange(depth...)
        showSmaller = false
        await reload()
        selection = "dir:\(left)"  // land on the folder we came out of
    }

    func loadUnreadable() async {
        guard let l = loaded, unreadableFor != l.scan.id || unreadable == nil else { return }
        let index = Index(path: config.db), root = l.root.name
        let result = await Task.detached { try? index.unreadable(root: root) }.value
        unreadable = result
        unreadableFor = l.scan.id
    }

    private func rebuild() {
        guard let l = loaded, let c = current else { rows = []; return }
        var items = l.children.map { ListRow(id: "dir:\($0.folder.id)", kind: .folder($0.folder), name: $0.folder.name, bytes: $0.folder.total, delta: $0.delta) }
        if c.own > 0 {
            items.append(ListRow(id: "files", kind: .files, name: "Files in this folder", bytes: c.own, delta: nil))
        }
        if let u = unaccountedBytes {
            items.append(ListRow(id: "unaccounted", kind: .unaccounted, name: "Unaccounted", bytes: u, delta: nil))
        }
        if sortByChange {
            rows = items.sorted { (abs($0.delta ?? 0), $0.bytes) > (abs($1.delta ?? 0), $1.bytes) }
            return
        }
        items.sort { $0.bytes > $1.bytes }
        // Fold the long tail of tiny folders (under 1% of the whole, past the first ten rows).
        let limit = denominator / 100
        var kept: [ListRow] = [], folded: [ListRow] = []
        for item in items {
            if case .folder = item.kind, kept.count >= 10, item.bytes < limit { folded.append(item) } else { kept.append(item) }
        }
        if folded.count < 3 { rows = items; return }
        let more = ListRow(id: "smaller", kind: .smaller(folded.count), name: "\(folded.count) smaller folders", bytes: folded.reduce(0) { $0 + $1.bytes }, delta: nil)
        rows = kept + [more] + (showSmaller ? folded.map { var r = $0; r.indented = true; return r } : [])
    }

    // MARK: Scanning

    func startScan() {
        guard !isScanning else { return }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: config.spacer)
        p.arguments = ["scan", "--db", config.db] + (config.scanPath.map { [$0] } ?? [])
        // Stderr goes to a file so the child can never block on a full pipe.
        let log = FileManager.default.temporaryDirectory.appendingPathComponent("disk-spacer-\(UUID().uuidString).log")
        FileManager.default.createFile(atPath: log.path, contents: nil)
        p.standardError = try? FileHandle(forWritingTo: log)
        p.standardOutput = FileHandle.nullDevice
        p.terminationHandler = { [weak self] done in
            let text = String(decoding: (try? Data(contentsOf: log)) ?? Data(), as: UTF8.self)
            try? FileManager.default.removeItem(at: log)
            let signalled = done.terminationReason == .uncaughtSignal, status = done.terminationStatus
            Task { @MainActor in await self?.scanEnded(status: status, signalled: signalled, errors: text) }
        }
        do {
            try p.run()
            process = p
            scanState = .running(since: Date())
            // A first scan writes what it has found about once a second; follow it.
            Task {
                while isScanning {
                    try? await Task.sleep(for: .seconds(1))
                    if isScanning, loaded?.partial != false { await reload(keepNotice: true) }
                }
            }
        } catch {
            scanState = .failed("The scanner could not be started (\(error.localizedDescription)).")
        }
    }

    private func scanEnded(status: Int32, signalled: Bool, errors: String) async {
        process = nil
        if status == 0 && !signalled {
            scanState = .idle
            await reload()
        } else if signalled {
            scanState = .failed("The scan was stopped before it finished.")
        } else {
            let line = errors.split(separator: "\n").last.map(String.init) ?? "it exited with status \(status)"
            scanState = .failed(line.replacingOccurrences(of: "spacer: ", with: ""))
        }
    }

    // MARK: Finder and System Settings

    func path(of folder: Folder?) -> String? {
        guard let l = loaded else { return nil }
        let parts = (stack.map(\.name) + (folder.map { [$0.name] } ?? []))
        var path = l.root.name
        for part in parts { path += (path.hasSuffix("/") ? "" : "/") + part }
        // The data volume's folders are also reachable without its mount point.
        if path.hasPrefix("/System/Volumes/Data/") { path.removeFirst("/System/Volumes/Data".count) }
        return path
    }

    func reveal(_ folder: Folder?) {
        guard let path = path(of: folder) else { return }
        if FileManager.default.fileExists(atPath: path) {
            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
            notice = nil
        } else {
            notice = "That folder is no longer there. It will disappear from the list after the next scan."
        }
    }

    func openFullDiskAccess() {
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")!)
    }
}

extension Model {
    var selectedFolder: Folder? {
        guard let id = selection, let row = rows.first(where: { $0.id == id }), case .folder(let f) = row.kind else { return nil }
        return f
    }

    func revealSelection() { reveal(selectedFolder) }

    /// Return, double-click and the right arrow: open a folder, or unfold the small ones.
    func activate(_ id: String?) async {
        guard let id, let row = rows.first(where: { $0.id == id }) else { return }
        switch row.kind {
        case .folder(let f): await enter(f)
        case .smaller: showSmaller.toggle()
        default: break
        }
    }
}
