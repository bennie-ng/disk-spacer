import Foundation
import SQLite3

struct Folder: Hashable, Sendable {
    let id: Int64
    let name: String
    let own: Int64
    let total: Int64
    let unreadable: Bool
    /// A first scan is still reading it: its sizes are what has been found so far.
    let open: Bool
}

struct ScanInfo: Sendable {
    let id: Int64
    let startedAt: Date
    let volumeTotal: Int64
    let volumeUsed: Int64
    let isMountRoot: Bool
}

struct Child: Sendable {
    let folder: Folder
    /// Change since the previous scan; nil when there is no previous scan.
    let delta: Int64?
}

/// Everything the main view needs, read in one short transaction.
struct Loaded: Sendable {
    let scan: ScanInfo
    /// A first scan is still writing the index, or stopped part of the way. Sizes are what it
    /// had found, and `scan` stands in for the one that has not finished: no volume usage yet.
    let partial: Bool
    let root: Folder
    /// Folders below the root that are still in the index, outermost first.
    let stack: [Folder]
    let children: [Child]
}

struct UnreadableGroups: Sendable {
    let count: Int
    let groups: [(path: String, count: Int)]
}

enum IndexError: LocalizedError {
    case sqlite(String)
    var errorDescription: String? {
        if case .sqlite(let message) = self { return message }
        return nil
    }
}

/// Read-only view of the index the CLI writes. Every call opens its own
/// connection and closes it before returning, so nothing stays open across
/// user interaction while a scan may be writing.
struct Index: Sendable {
    /// The CLI's schema version when this was written. Later versions may add tables or
    /// columns but keep those of dirs, scans and changes, so any version from here up is read.
    static let minimumSchemaVersion: Int64 = 4
    let path: String

    /// The latest scan with the root and the chosen level, or nil when there is
    /// no usable index yet (no file, empty, or written by another version).
    func load(stack ids: [Int64]) throws -> Loaded? {
        guard FileManager.default.fileExists(atPath: path) else { return nil }
        return try read { db in
            guard let version = try db.query("PRAGMA user_version", [], { $0.int(0) }).first,
                  version >= Self.minimumSchemaVersion
            else { return nil }
            let scans = try db.query(
                "SELECT id, started_at, volume_total, volume_used, is_mount_root FROM scans ORDER BY id DESC LIMIT 2",
                [],
                { ScanInfo(id: $0.int(0), startedAt: Date(timeIntervalSince1970: Double($0.int(1))),
                           volumeTotal: $0.int(2), volumeUsed: $0.int(3), isMountRoot: $0.int(4) != 0) })
            guard let root = try db.query("\(Self.columns) FROM dirs WHERE parent IS NULL", [], Self.folder).first
            else { return nil }
            let size = (try? FileManager.default.attributesOfFileSystem(forPath: root.name))?[.systemSize] as? Int64
            let scan = scans.first ?? ScanInfo(id: 0, startedAt: .now, volumeTotal: size ?? root.total,
                                               volumeUsed: root.total, isMountRoot: false)
            let baseline = scans.count > 1 ? scans[1].id : nil

            // Walk the remembered path down from the root; stop where a folder is gone.
            var stack: [Folder] = []
            for id in ids {
                let parent = stack.last ?? root
                guard let next = try db.query("\(Self.columns) FROM dirs WHERE id = ?1 AND parent = ?2",
                                              [id, parent.id], Self.folder).first else { break }
                stack.append(next)
            }
            let current = stack.last ?? root
            let children = try db.query(
                """
                \(Self.columns),
                  (SELECT COALESCE(SUM(delta), 0) FROM changes WHERE dir = dirs.id AND scan > ?2)
                FROM dirs WHERE parent = ?1 ORDER BY total_bytes DESC, name
                """,
                [current.id, baseline ?? 0],
                { Child(folder: Self.folder($0), delta: baseline == nil ? nil : $0.int(6)) })
            return Loaded(scan: scan, partial: scans.isEmpty, root: root, stack: stack, children: children)
        }
    }

    /// Unreadable folders grouped by their first four path components below the
    /// root, as `spacer unaccounted` does, largest group first.
    func unreadable(root: String) throws -> UnreadableGroups {
        try read { db in
            let ids = try db.query("SELECT id FROM dirs WHERE unreadable", [], { $0.int(0) })
            var cache: [Int64: (parent: Int64?, name: String)] = [:]
            func entry(_ id: Int64) throws -> (parent: Int64?, name: String)? {
                if let hit = cache[id] { return hit }
                guard let row = try db.query("SELECT parent, name FROM dirs WHERE id = ?1", [id],
                                             { (parent: $0.isNull(0) ? nil : $0.int(0), name: $0.text(1)) }).first
                else { return nil }
                cache[id] = row
                return row
            }
            let depth = root.split(separator: "/").count + 4
            var counts: [String: Int] = [:]
            for id in ids {
                var names: [String] = []
                var next: Int64? = id
                while let current = next, let row = try entry(current) {
                    // The root's name is a full path; every other name is one component.
                    names.append(contentsOf: row.parent == nil ? root.split(separator: "/").reversed().map(String.init) : [row.name])
                    next = row.parent
                }
                let parts = names.reversed().prefix(depth)
                counts["/" + parts.joined(separator: "/"), default: 0] += 1
            }
            let sorted = counts.sorted { ($0.value, $1.key) > ($1.value, $0.key) }
            return UnreadableGroups(count: ids.count, groups: sorted.map { ($0.key, $0.value) })
        }
    }

    /// The largest folders, at any depth, as paths below the root ("" is the root itself),
    /// largest first. Folders under a thousandth of the whole are not looked into.
    func largest(_ limit: Int) throws -> [(path: String, total: Int64, own: Int64)] {
        try read { db in
            try db.query(
                """
                WITH RECURSIVE tree(id, path, total, own) AS (
                    SELECT id, '', total_bytes, own_bytes FROM dirs WHERE parent IS NULL
                    UNION ALL
                    SELECT d.id, tree.path || '/' || CAST(d.name AS TEXT), d.total_bytes, d.own_bytes
                    FROM dirs d JOIN tree ON d.parent = tree.id
                    WHERE d.total_bytes >= (SELECT total_bytes / 1000 FROM dirs WHERE parent IS NULL))
                SELECT path, total, own FROM tree ORDER BY total DESC LIMIT ?1
                """,
                [Int64(limit)],
                { (path: $0.text(0), total: $0.int(1), own: $0.int(2)) })
        }
    }

    private static let columns = "SELECT id, name, own_bytes, total_bytes, unreadable, open"

    private static func folder(_ row: Row) -> Folder {
        Folder(id: row.int(0), name: row.text(1), own: row.int(2), total: row.int(3), unreadable: row.int(4) != 0, open: row.int(5) != 0)
    }

    private func read<T>(_ body: (Database) throws -> T) throws -> T {
        // A WAL index whose -shm and -wal files are gone (the scanner removes them when it exits
        // cleanly) cannot be opened with SQLITE_OPEN_READONLY. Open read-write without CREATE and
        // make the connection refuse writes instead; fall back to plain read-only if the file is
        // not writable.
        var handle: OpaquePointer?
        var rc = sqlite3_open_v2(path, &handle, SQLITE_OPEN_READWRITE, nil)
        if rc != SQLITE_OK {
            sqlite3_close(handle)
            handle = nil
            rc = sqlite3_open_v2(path, &handle, SQLITE_OPEN_READONLY, nil)
        }
        guard rc == SQLITE_OK, let handle else {
            let message = handle.map { String(cString: sqlite3_errmsg($0)) } ?? "out of memory"
            sqlite3_close(handle)
            throw IndexError.sqlite(message)
        }
        defer { sqlite3_close(handle) }
        sqlite3_busy_timeout(handle, 5000)
        let db = Database(handle: handle)
        try db.run("PRAGMA query_only = ON")
        // One read transaction per call, ended before returning.
        try db.run("BEGIN")
        defer { try? db.run("COMMIT") }
        return try body(db)
    }
}

struct Row {
    let stmt: OpaquePointer
    func int(_ i: Int32) -> Int64 { sqlite3_column_int64(stmt, i) }
    func isNull(_ i: Int32) -> Bool { sqlite3_column_type(stmt, i) == SQLITE_NULL }
    /// Names are bytes; anything that is not UTF-8 is shown with replacement characters.
    // ponytail: a non-UTF-8 name cannot be revealed in Finder. Keep the raw bytes if that matters.
    func text(_ i: Int32) -> String {
        guard let bytes = sqlite3_column_blob(stmt, i) else { return "" }
        return String(decoding: UnsafeRawBufferPointer(start: bytes, count: Int(sqlite3_column_bytes(stmt, i))), as: UTF8.self)
    }
}

struct Database {
    let handle: OpaquePointer

    func run(_ sql: String) throws {
        guard sqlite3_exec(handle, sql, nil, nil, nil) == SQLITE_OK else { throw error() }
    }

    func query<T>(_ sql: String, _ binds: [Int64], _ map: (Row) -> T) throws -> [T] {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(handle, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else { throw error() }
        defer { sqlite3_finalize(stmt) }
        for (i, value) in binds.enumerated() { sqlite3_bind_int64(stmt, Int32(i + 1), value) }
        var out: [T] = []
        while true {
            switch sqlite3_step(stmt) {
            case SQLITE_ROW: out.append(map(Row(stmt: stmt)))
            case SQLITE_DONE: return out
            default: throw error()
            }
        }
    }

    private func error() -> IndexError { .sqlite(String(cString: sqlite3_errmsg(handle))) }
}
