import Foundation

/// Folders of one kind that the scanner knows can be removed (`spacer cleanup`).
struct CleanUpGroup: Identifiable {
    struct Item: Identifiable {
        let path: String
        let bytes: Int64
        let how: String
        var id: String { path }
    }

    let title: String
    /// Comes back by itself when needed, as against: look before you delete.
    let safe: Bool
    let what: String
    var items: [Item] = []

    var id: String { title }
    var bytes: Int64 { items.reduce(0) { $0 + $1.bytes } }
    /// The one way to remove them, when all are removed the same way.
    var how: String? { Set(items.map(\.how)).count == 1 ? items.first?.how : nil }

    /// The scanner's lines, one folder each, largest first: safe, title, what, how, bytes, path.
    static func parse(_ text: String) -> [CleanUpGroup] {
        var groups: [CleanUpGroup] = []
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 5, omittingEmptySubsequences: false).map(String.init)
            guard f.count == 6, let bytes = Int64(f[4]) else { continue }
            let i = groups.firstIndex { $0.title == f[1] } ?? {
                groups.append(CleanUpGroup(title: f[1], safe: f[0] == "1", what: f[2]))
                return groups.count - 1
            }()
            groups[i].items.append(Item(path: f[5], bytes: bytes, how: f[3]))
        }
        return groups.sorted { $0.bytes > $1.bytes }
    }
}

/// What Claude suggests cleaning up, as it answers (see `Claude.schema`).
struct Advice: Decodable, Sendable {
    let summary: String
    let suggestions: [Suggestion]
}

struct Suggestion: Decodable, Identifiable, Sendable {
    let title: String
    /// As in the list that was sent: `~` stands for the home folder.
    let path: String
    let gigabytes: Double
    /// "safe": comes back by itself when needed. "check": look before deleting.
    let safety: String
    let what: String
    let how: String

    var id: String { path + title }
    var isSafe: Bool { safety == "safe" }
}

enum AdviceState {
    case idle
    case running(since: Date)
    case done(Advice, asked: Date)
    case failed(String)
}

struct AdviceError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

/// Asks Claude through Claude Code, the command-line tool, which signs in with the user's
/// Claude subscription. Nothing else in the app talks to a network.
enum Claude {
    /// Where Claude Code installs itself. `DISK_SPACER_CLAUDE` names another program, for tests.
    static func find() -> String? {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let places = [ProcessInfo.processInfo.environment["DISK_SPACER_CLAUDE"],
                      home + "/.local/bin/claude", "/opt/homebrew/bin/claude", "/usr/local/bin/claude",
                      home + "/.claude/local/claude"]
        return places.compactMap { $0 }.first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    static let instructions = """
        You help the owner of a Mac decide what to clean up to free disk space. You are given \
        its largest folders, one per line: size in GB including subfolders, then the GB of \
        files directly in the folder, then the path. A folder's size is part of its parent's, \
        so the lines overlap. `~` is the owner's home folder.

        Suggest what is worth cleaning up, largest saving first, at most 15 suggestions. Use \
        paths exactly as they are written in the list, and never both a folder and one of its \
        parents. For each suggestion give: a title of a few words; the path; the gigabytes it \
        would free; what it is and what is lost by removing it, in one or two sentences; how \
        to remove it, naming the tool's own command or menu where there is one (for example \
        `xcrun simctl delete unavailable`, `docker system prune`, `npm cache clean --force`) \
        rather than deleting files by hand; and safety. Safety is "safe" only for things that \
        are rebuilt or downloaded again by themselves when needed, such as caches and build \
        output. It is "check" for anything the owner made or chose to keep: projects, working \
        copies that may hold uncommitted work, datasets, models, virtual machine disks, \
        applications. Leave out the system, personal documents, photos and anything you cannot \
        identify. Do not invent folders or sizes that are not in the list.

        Also give a summary of two or three sentences on where the space goes. Write plain \
        British English, with no filler.
        """

    static let schema = """
        {"type":"object","required":["summary","suggestions"],"properties":{"summary":{"type":"string"},\
        "suggestions":{"type":"array","items":{"type":"object",\
        "required":["title","path","gigabytes","safety","what","how"],"properties":{\
        "title":{"type":"string"},"path":{"type":"string"},"gigabytes":{"type":"number"},\
        "safety":{"type":"string","enum":["safe","check"]},"what":{"type":"string"},"how":{"type":"string"}}}}}}
        """

    private struct Reply: Decodable {
        let is_error: Bool
        let result: String?
        let structured_output: Advice?
    }

    /// Runs `process` as Claude Code with `listing` as the question and waits for the answer.
    /// The caller keeps `process` to be able to stop it.
    static func ask(_ process: Process, claude: String, listing: String) throws -> Advice {
        signal(SIGPIPE, SIG_IGN)  // a child that exits early must not take the app with it
        process.executableURL = URL(fileURLWithPath: claude)
        // No tools: Claude only reads the list and answers. Nothing is saved as a session.
        process.arguments = ["-p", "--output-format", "json", "--model", "sonnet", "--tools", "",
                             "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands",
                             "--system-prompt", instructions, "--json-schema", schema]
        // The subscription's own sign-in, whatever the app was started from.
        process.environment = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("CLAUDE") && !$0.key.hasPrefix("ANTHROPIC") }
        process.currentDirectoryURL = FileManager.default.temporaryDirectory
        let input = Pipe(), output = Pipe()
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try process.run()
        try? input.fileHandleForWriting.write(contentsOf: Data(listing.utf8))
        try? input.fileHandleForWriting.close()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard let reply = try? JSONDecoder().decode(Reply.self, from: data) else {
            throw AdviceError("Claude Code gave no answer (it exited with status \(process.terminationStatus)).")
        }
        if !reply.is_error, let advice = reply.structured_output { return advice }
        let message = reply.result ?? "Claude gave no suggestions."
        throw AdviceError(message.localizedCaseInsensitiveContains("authenticate") || message.localizedCaseInsensitiveContains("log in")
            ? "Claude Code is not signed in. Open Terminal, type claude and press Return, sign in with your Claude account, then ask again."
            : message)
    }
}
