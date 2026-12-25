import SwiftUI

struct ContentView: View {
    @Bindable var model: Model

    var body: some View {
        Group {
            if !model.checked {
                Color.clear
            } else if model.loaded == nil {
                FirstScanView(model: model)
            } else {
                MainView(model: model)
            }
        }
        .frame(minWidth: 640, minHeight: 460)
        .toolbar {
            ToolbarItemGroup(placement: .navigation) {
                Button { Task { await model.goUp() } } label: { Label("Up One Level", systemImage: "chevron.left") }
                    .help("Up one level")
                    .disabled(model.atTop)
            }
            ToolbarItemGroup(placement: .primaryAction) {
                Menu {
                    Picker("Sort by", selection: $model.sortByChange) {
                        Text("Size").tag(false)
                        Text("Change since previous scan").tag(true)
                    }
                    .pickerStyle(.inline)
                } label: { Label("Sort", systemImage: "arrow.up.arrow.down") }
                    .help("Sort")
                    .disabled(model.loaded == nil)
                Button { model.showAdvice = true } label: { Label("Suggest Clean-up", systemImage: "sparkles") }
                    .help("Show what can be removed to free space")
                    .disabled(model.loaded == nil || model.partial)
                Button { model.startScan() } label: { Label("Scan Again", systemImage: "arrow.clockwise") }
                    .help("Scan again")
                    .disabled(model.isScanning)
            }
        }
        .sheet(isPresented: $model.showAdvice) { AdviceSheet(model: model) }
        .task {
            await model.reload()
            model.startScan()
            await runNavigationTiming(model)
            await runSnapshotRequest(model)
        }
    }
}

// MARK: First scan

struct FirstScanView: View {
    var model: Model

    var body: some View {
        VStack(spacing: 14) {
            if let error = model.readError {
                // An index that exists but cannot be read is not "no index yet".
                Image(systemName: "exclamationmark.triangle").font(.system(size: 36)).foregroundStyle(.yellow)
                Text("The index could not be read").font(.title2.weight(.semibold))
                Text(error).foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 420).textSelection(.enabled)
                if model.isScanning {
                    HStack { ProgressView().controlSize(.small); Text("A scan is running. The index is read again when it finishes.").foregroundStyle(.secondary) }
                }
                if case .failed(let message) = model.scanState { Text("The scan failed: \(message)").foregroundStyle(.secondary) }
                Button("Read Again") { Task { await model.reload() } }
            } else {
            switch model.scanState {
            case .running:
                // Only until the scanner's first results arrive, a second or two.
                ProgressView().controlSize(.large)
                Text("Starting the first scan").font(.title2.weight(.semibold))
                if let waiting = model.waitingNotice {
                    Text(waiting).foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 420)
                }
            case .failed(let message):
                Image(systemName: "exclamationmark.triangle").font(.system(size: 36)).foregroundStyle(.yellow)
                Text("The first scan did not finish").font(.title2.weight(.semibold))
                Text(message).foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 420).textSelection(.enabled)
                Button("Try Again") { model.startScan() }.keyboardShortcut(.defaultAction)
            case .idle:
                Image(systemName: "internaldrive").font(.system(size: 36)).foregroundStyle(.secondary)
                Text("Nothing scanned yet").font(.title2.weight(.semibold))
                Button("Scan Now") { model.startScan() }.keyboardShortcut(.defaultAction)
            }
            }
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

// MARK: Main view

struct MainView: View {
    @Bindable var model: Model

    var body: some View {
        VStack(spacing: 0) {
            VolumeHeader(model: model)
            Banners(model: model)
            Divider()
            PathBar(model: model)
            Divider()
            if model.rows.isEmpty {
                ContentUnavailableView("Nothing below this folder", systemImage: "folder",
                                       description: Text(model.partial ? "The scan has found no subfolders or files here so far." : "The last scan found no subfolders or files here."))
            } else {
                FolderList(model: model)
            }
            if model.selection == "unaccounted", let bytes = model.unaccountedBytes {
                Divider()
                UnaccountedPane(model: model, bytes: bytes)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.snappy, value: model.selection == "unaccounted")
        .onChange(of: model.selection) { _, id in
            if id == "unaccounted" { Task { await model.loadUnreadable() } }
        }
    }
}

struct VolumeHeader: View {
    var model: Model

    var body: some View {
        if let l = model.loaded {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(human(l.scan.volumeUsed)).font(.title2.weight(.semibold)).monospacedDigit()
                        .contentTransition(.numericText())
                    Text(l.partial ? "found so far" : "used of \(human(l.scan.volumeTotal))").font(.title3).foregroundStyle(.secondary)
                }
                UsageBar(total: l.scan.volumeTotal, seen: l.root.total, used: l.scan.volumeUsed, mountRoot: l.scan.isMountRoot)
                HStack {
                    if l.partial {
                        Text(model.isScanning ? "First scan. Sizes grow as folders are read, and a few minutes is usual." : "The first scan stopped before it finished.")
                    } else {
                        TimelineView(.periodic(from: .now, by: 30)) { _ in
                            Text("Scanned \(age(of: l.scan.startedAt))")
                        }
                    }
                    Spacer()
                    if case .running(let since) = model.scanState {
                        ProgressView().controlSize(.small)
                        if l.partial {
                            TimelineView(.periodic(from: since, by: 1)) { context in
                                Text("Running for \(duration(context.date.timeIntervalSince(since)))").monospacedDigit()
                            }
                        } else {
                            Text("Scanning again. It may take seconds or minutes.")
                        }
                    }
                }
                .font(.callout).foregroundStyle(.secondary)
            }
            .padding(.horizontal, 20).padding(.vertical, 14)
            .accessibilityElement(children: .combine)
        }
    }
}

struct UsageBar: View {
    let total: Int64, seen: Int64, used: Int64, mountRoot: Bool

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width, t = Double(max(1, total))
            // Whole-volume scans split used space into seen and unaccounted; a scan
            // of one folder only shows how full the volume is.
            let seenW = mountRoot ? w * Double(min(seen, used)) / t : w * Double(used) / t
            let usedW = w * Double(used) / t
            ZStack(alignment: .leading) {
                Capsule().fill(.quaternary)
                Capsule().fill(Color.orange.opacity(mountRoot ? 1 : 0)).frame(width: usedW)
                Capsule().fill(Color.accentColor).frame(width: seenW)
            }
        }
        .frame(height: 8)
        .accessibilityLabel("Volume usage")
        .accessibilityValue("\(human(used)) used of \(human(total))")
    }
}

struct Banners: View {
    var model: Model

    var body: some View {
        if case .failed(let message) = model.scanState {
            banner("The scan failed: \(message)\(message.hasSuffix(".") ? "" : ".") Showing \(model.partial ? "what it had found" : "the scan from \(age(of: model.loaded?.scan.startedAt ?? .now))").", action: "Try Again") { model.startScan() }
        }
        if let error = model.readError {
            banner("The index could not be read: \(error)", action: nil) {}
        }
        if let notice = model.notice {
            banner(notice, action: nil) {}
        }
        if let waiting = model.waitingNotice {
            banner(waiting, action: nil) {}
        } else if let first = model.leftOut.first {
            let n = model.leftOut.count
            let names = n == 1 ? first : n <= 3 ? "\(model.leftOut.dropLast().joined(separator: ", ")) and \(model.leftOut[n - 1])" : "\(first) and \(n - 1) other folders"
            banner("macOS asked about \(names) and got no answer, so \(n == 1 ? "it is" : "they are") left out. Answer its \(n == 1 ? "question" : "questions"), then scan again.",
                   action: model.isScanning ? nil : "Scan Again") { model.startScan() }
        }
    }

    func banner(_ text: String, action: String?, run: @escaping () -> Void) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
            Text(text).textSelection(.enabled)
            Spacer()
            if let action { Button(action, action: run) }
        }
        .font(.callout)
        .padding(.horizontal, 20).padding(.vertical, 8)
        .background(.yellow.opacity(0.12))
    }
}

struct PathBar: View {
    var model: Model

    var body: some View {
        HStack {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    let crumbs = [model.rootTitle] + model.stack.map(\.name)
                    ForEach(Array(crumbs.enumerated()), id: \.offset) { depth, name in
                        if depth > 0 { Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.tertiary) }
                        if depth == crumbs.count - 1 {
                            Text(name).fontWeight(.semibold)
                        } else {
                            Button(name) { Task { await model.goTo(depth: depth) } }
                                .buttonStyle(.plain).foregroundStyle(Color.accentColor)
                                .accessibilityHint("Goes up to this folder")
                        }
                    }
                }
            }
            Spacer(minLength: 12)
            if let c = model.current {
                Text(human(c.total) + (c.open ? " so far" : model.atTop && model.loaded?.scan.isMountRoot == true ? " scanned" : ""))
                    .monospacedDigit().foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 20).padding(.vertical, 8)
    }
}

// MARK: List

struct FolderList: View {
    @Bindable var model: Model

    var body: some View {
        List(selection: $model.selection) {
            ForEach(model.rows) { row in
                RowView(model: model, row: row)
                    .tag(row.id)
                    .listRowSeparator(.visible)
            }
        }
        .listStyle(.inset)
        .contextMenu(forSelectionType: String.self) { ids in
            if let id = ids.first, let row = model.rows.first(where: { $0.id == id }), case .folder(let f) = row.kind {
                Button("Open") { Task { await model.enter(f) } }
                Button("Reveal in Finder") { model.reveal(f) }
            }
        } primaryAction: { ids in
            Task { await model.activate(ids.first) }
        }
        .onKeyPress(.return) { Task { await model.activate(model.selection) }; return .handled }
        .onKeyPress(.rightArrow) { Task { await model.activate(model.selection) }; return .handled }
        .onKeyPress(.leftArrow) { Task { await model.goUp() }; return .handled }
    }
}

struct RowView: View {
    var model: Model
    let row: ListRow
    @State private var hovering = false

    var body: some View {
        let share = Double(row.bytes) / Double(model.denominator)
        HStack(spacing: 10) {
            icon.frame(width: 22)
            Text(row.name).foregroundStyle(isFolder ? .primary : .secondary).lineLimit(1).truncationMode(.middle)
            if case .folder(let f) = row.kind, f.unreadable {
                Text("unreadable").font(.caption).foregroundStyle(.secondary)
            }
            if case .folder(let f) = row.kind, f.open {
                ProgressView().controlSize(.mini).help("Still being read")
            }
            Spacer(minLength: 8)
            if let d = row.delta, d != 0 {
                Text(humanSigned(d)).monospacedDigit().foregroundStyle(d > 0 ? Color.orange : Color.green)
                    .frame(minWidth: 70, alignment: .trailing)
            }
            ZStack(alignment: .leading) {
                Capsule().fill(.quaternary)
                Capsule().fill(barColour).frame(width: row.bytes == 0 ? 0 : max(2, 70 * min(1, share)))
            }
            .frame(width: 70, height: 6)
            Text(percent(row.bytes, of: model.denominator)).monospacedDigit().foregroundStyle(.secondary)
                .frame(width: 38, alignment: .trailing)
            Text(human(row.bytes)).monospacedDigit().frame(width: 72, alignment: .trailing)
            trailing.frame(width: 40, alignment: .trailing)
        }
        .padding(.leading, row.indented ? 22 : 0)
        .padding(.vertical, 3)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        // Only on the fold row. A tap gesture on a folder's row takes its clicks away from the
        // list, which then never sees the double-click that opens the folder.
        .gesture(isFold ? TapGesture().onEnded { model.showSmaller.toggle() } : nil)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityLabel)
        .accessibilityHint(isFolder ? "Press Return to open" : "")
        .accessibilityAddTraits(isFolder || isFold ? .isButton : [])
        .accessibilityActions {
            if case .folder(let f) = row.kind {
                Button("Open") { Task { await model.enter(f) } }
                Button("Reveal in Finder") { model.reveal(f) }
            }
        }
    }

    var isFolder: Bool { if case .folder = row.kind { true } else { false } }
    var isFold: Bool { if case .smaller = row.kind { true } else { false } }

    @ViewBuilder var icon: some View {
        switch row.kind {
        case .folder(let f): Image(systemName: "folder.fill").foregroundStyle(f.unreadable ? Color.secondary : Color.accentColor)
        case .files: Image(systemName: "doc.fill").foregroundStyle(.secondary)
        case .unaccounted: Image(systemName: "questionmark.folder.fill").foregroundStyle(.orange)
        case .smaller: Image(systemName: "ellipsis.circle").foregroundStyle(.secondary)
        }
    }

    var barColour: Color {
        switch row.kind {
        case .folder: .accentColor
        case .unaccounted: .orange
        default: .secondary
        }
    }

    @ViewBuilder var trailing: some View {
        switch row.kind {
        case .folder(let f):
            HStack(spacing: 6) {
                Button { model.reveal(f) } label: { Image(systemName: "magnifyingglass.circle") }
                    .buttonStyle(.plain).help("Reveal in Finder")
                    .opacity(hovering || model.selection == row.id ? 1 : 0)
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
            }
        case .smaller:
            Image(systemName: model.showSmaller ? "chevron.down" : "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
        case .unaccounted:
            Image(systemName: "info.circle").foregroundStyle(.tertiary)
        case .files:
            Color.clear
        }
    }

    var accessibilityLabel: String {
        var text = "\(row.name), \(human(row.bytes)), \(percent(row.bytes, of: model.denominator)) of \(model.atTop && model.unaccountedBytes != nil ? "used space" : "this folder")"
        if let d = row.delta, d != 0 { text += d > 0 ? ", grew by \(human(d)) since the previous scan" : ", shrank by \(human(d)) since the previous scan" }
        if case .folder(let f) = row.kind, f.unreadable { text += ", unreadable" }
        if case .folder(let f) = row.kind, f.open { text += ", still being read" }
        return text
    }
}

// MARK: Unaccounted

struct UnaccountedPane: View {
    var model: Model
    let bytes: Int64

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .firstTextBaseline) {
                    Text("Unaccounted").font(.headline)
                    Text(human(bytes)).foregroundStyle(.secondary).monospacedDigit()
                    Spacer()
                    if let u = model.unreadable, u.count > 0 {
                        Button("Open Full Disk Access Settings") { model.openFullDiskAccess() }
                    }
                }
                Text("This is the volume's used space minus everything the scan could see, so it is an estimate rather than a list of files. Apart from folders that could not be read, it is space the file system uses for itself and files deleted while a program still had them open.")
                if let u = model.unreadable {
                    if u.count == 0 {
                        Text("Every folder could be read, so the scan did not miss any.")
                    } else {
                        Text("\(u.count) folders could not be read, so what they hold is part of it. They are under:")
                        VStack(alignment: .leading, spacing: 2) {
                            ForEach(Array(u.groups.prefix(5).enumerated()), id: \.offset) { _, g in
                                HStack(alignment: .firstTextBaseline, spacing: 10) {
                                    Text("\(g.count)").monospacedDigit().foregroundStyle(.secondary).frame(width: 40, alignment: .trailing)
                                    Text(shortPath(g.path)).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                                }
                            }
                            if u.groups.count > 5 {
                                let rest = u.groups.dropFirst(5).reduce(0) { $0 + $1.count }
                                Text("\(rest) more in \(u.groups.count - 5) other places").foregroundStyle(.secondary).padding(.leading, 50)
                            }
                        }
                        .font(.callout)
                    }
                } else {
                    HStack { ProgressView().controlSize(.small); Text("Finding the folders that could not be read…").foregroundStyle(.secondary) }
                }
                if let u = model.unreadable, u.count > 0 {
                    Text("Turn on Disk Spacer under Full Disk Access, then scan again. The folders are sized on the next scan.")
                        .font(.callout).foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 20).padding(.vertical, 14)
        }
        .frame(maxHeight: 320)
        .background(.background.secondary)
    }

    func shortPath(_ path: String) -> String {
        path.hasPrefix("/System/Volumes/Data/") ? String(path.dropFirst("/System/Volumes/Data".count)) : path
    }
}

// MARK: Clean-up suggestions

struct AdviceSheet: View {
    @Bindable var model: Model
    /// The second page: asking Claude about what the scanner's own list leaves out.
    @State private var askingClaude = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if askingClaude { claude } else { found }
            Divider()
            HStack {
                Text("Disk Spacer deletes nothing. Check a suggestion before you act on it.").font(.callout).foregroundStyle(.secondary)
                Spacer()
                if askingClaude { claudeButtons } else {
                    if model.cleanUpDetail != nil {
                        Button("Back") { model.cleanUpDetail = nil }.keyboardShortcut(.cancelAction)
                    } else {
                        Button("Ask Claude…") { askingClaude = true }
                            .help("For a second opinion on the largest folders, including ones not listed here")
                    }
                    Button("Done") { model.showAdvice = false }.keyboardShortcut(.defaultAction)
                }
            }
            .padding(.horizontal, 20).padding(.vertical, 12)
        }
        .frame(width: 680, height: 670)
        .onAppear { model.cleanUpDetail = nil; model.findCleanUp() }
    }

    // MARK: What the scanner found

    @ViewBuilder var found: some View {
        switch model.cleanUp {
        case nil:
            ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
        case .failure(let error):
            message("exclamationmark.triangle", .yellow, "The last scan could not be read", error.localizedDescription)
        case .success(let groups) where groups.isEmpty:
            message("checkmark.circle", .green, "Nothing stands out",
                    "The last scan holds no caches, build output or other removable folders over 100 MB that Disk Spacer knows.")
        case .success(let groups):
            if let group = groups.first(where: { $0.title == model.cleanUpDetail }) { detail(group) } else { overview(groups) }
        }
    }

    func message(_ symbol: String, _ colour: Color, _ title: String, _ text: String) -> some View {
        VStack(spacing: 12) {
            Image(systemName: symbol).font(.system(size: 32)).foregroundStyle(colour)
            Text(title).font(.title3.weight(.semibold))
            Text(text).foregroundStyle(.secondary).multilineTextAlignment(.center).textSelection(.enabled).frame(maxWidth: 440)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// The dashboard: one figure, the disk, and a bar for each kind. Folders are a click deeper.
    func overview(_ groups: [CleanUpGroup]) -> some View {
        let safe = groups.filter(\.safe), check = groups.filter { !$0.safe }
        let safeBytes = safe.reduce(0) { $0 + $1.bytes }, checkBytes = check.reduce(0) { $0 + $1.bytes }
        let longest = groups.map(\.bytes).max() ?? 1
        return ScrollView {
            VStack(alignment: .leading, spacing: 22) {
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: 0) {
                        Text(human(safe.isEmpty ? checkBytes : safeBytes)).font(.system(size: 48, weight: .semibold))
                        Text(safe.isEmpty ? "could be freed, once you have looked at what it is"
                                          : "can be freed, and comes back by itself when it is needed")
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if let scan = model.loaded?.scan {
                        Text("From the scan \(age(of: scan.startedAt))").font(.callout).foregroundStyle(.secondary)
                    }
                }
                if let scan = model.loaded?.scan, scan.isMountRoot, scan.volumeTotal > 0 {
                    disk(scan, safe: safeBytes, check: checkBytes)
                }
                kinds("Comes back by itself", safe, .cleanSafe, longest)
                kinds("Look before you delete", check, .cleanCheck, longest)
            }
            .padding(20)
        }
    }

    /// How the volume splits, with a legend that carries the figures.
    func disk(_ scan: ScanInfo, safe: Int64, check: Int64) -> some View {
        let parts: [(name: String, bytes: Int64, colour: Color)] = [
            ("Everything else", max(0, scan.volumeUsed - safe - check), .cleanOther),
            ("Comes back by itself", safe, .cleanSafe),
            ("Look before you delete", check, .cleanCheck),
            ("Free", max(0, scan.volumeTotal - scan.volumeUsed), .cleanTrack),
        ]
        return VStack(alignment: .leading, spacing: 10) {
            GeometryReader { geo in
                HStack(spacing: 2) {
                    ForEach(parts, id: \.name) { part in
                        Rectangle().fill(part.colour)
                            .frame(width: max(0, (geo.size.width - 6) * Double(part.bytes) / Double(scan.volumeTotal)))
                            .help("\(part.name): \(human(part.bytes))")
                    }
                }
            }
            .frame(height: 12)
            .clipShape(RoundedRectangle(cornerRadius: 4))
            .accessibilityHidden(true)
            HStack(alignment: .top, spacing: 0) {
                ForEach(parts, id: \.name) { part in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        RoundedRectangle(cornerRadius: 2).fill(part.colour).frame(width: 10, height: 10)
                            .overlay(RoundedRectangle(cornerRadius: 2).strokeBorder(.primary.opacity(0.15)))
                        VStack(alignment: .leading, spacing: 1) {
                            Text(part.name).font(.callout).foregroundStyle(.secondary)
                            Text(human(part.bytes)).fontWeight(.medium)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityElement(children: .combine)
                }
            }
        }
    }

    /// One row per kind, bars on one scale so the two lists compare.
    @ViewBuilder func kinds(_ title: String, _ groups: [CleanUpGroup], _ colour: Color, _ longest: Int64) -> some View {
        if !groups.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.headline).padding(.bottom, 4)
                ForEach(groups) { group in
                    KindRow(group: group, colour: colour, share: Double(group.bytes) / Double(max(1, longest))) {
                        model.cleanUpDetail = group.title
                    }
                }
            }
        }
    }

    /// One kind's folders, and how to remove them.
    func detail(_ group: CleanUpGroup) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline) {
                    Text(group.title).font(.title2.weight(.semibold))
                    Spacer()
                    Text(human(group.bytes)).font(.title2.weight(.semibold))
                }
                HStack(spacing: 6) {
                    RoundedRectangle(cornerRadius: 2).fill(group.safe ? Color.cleanSafe : .cleanCheck).frame(width: 10, height: 10)
                    Text("\(group.safe ? "Comes back by itself" : "Look before you delete") · \(group.items.count) \(group.items.count == 1 ? "folder" : "folders")")
                        .font(.callout).foregroundStyle(.secondary)
                }
                Text(group.what)
                if let how = group.how { Text(how).foregroundStyle(.secondary).textSelection(.enabled) }
            }
            .padding(20)
            Divider()
            List(group.items) { item in
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(tilde(item.path)).font(.callout.monospaced()).lineLimit(1).truncationMode(.middle)
                            .help(item.path).textSelection(.enabled)
                        Spacer()
                        Text(human(item.bytes)).monospacedDigit()
                        Button { model.reveal(path: item.path) } label: { Image(systemName: "magnifyingglass.circle") }
                            .buttonStyle(.plain).help("Reveal in Finder")
                    }
                    if group.how == nil { Text(item.how).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
                }
                .accessibilityElement(children: .combine)
            }
            .listStyle(.inset)
        }
    }

    func tilde(_ path: String) -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return path.hasPrefix(home + "/") ? "~" + path.dropFirst(home.count) : path
    }

    // MARK: Asking Claude

    @ViewBuilder var claude: some View {
        switch model.advice {
        case .idle:
            intro
        case .running(let since):
            VStack(spacing: 12) {
                ProgressView().controlSize(.large)
                Text("Claude is reading the list").font(.title3.weight(.semibold))
                TimelineView(.periodic(from: since, by: 1)) { context in
                    Text("It usually answers within a minute. Waiting for \(duration(context.date.timeIntervalSince(since))).")
                        .monospacedDigit().foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .failed(let text):
            message("exclamationmark.triangle", .yellow, "Claude could not be asked", text)
        case .done(let advice, let asked):
            answer(advice, asked: asked)
        }
    }

    @ViewBuilder var claudeButtons: some View {
        if case .running = model.advice {
            Button("Stop") { model.stopAdvice() }.keyboardShortcut(.cancelAction)
        } else {
            Button("Back") { askingClaude = false }.keyboardShortcut(.cancelAction)
            switch model.advice {
            case .idle: Button("Ask Claude") { model.askForAdvice() }.keyboardShortcut(.defaultAction)
            case .failed: Button("Try Again") { model.askForAdvice() }.keyboardShortcut(.defaultAction)
            default: Button("Ask Again") { model.askForAdvice() }
            }
        }
    }

    var intro: some View {
        VStack(spacing: 12) {
            Image(systemName: "sparkles").font(.system(size: 32)).foregroundStyle(Color.accentColor)
            Text("Ask Claude what else to clean up").font(.title3.weight(.semibold))
            Text("Disk Spacer sends the names and sizes of your \(Model.adviceFolders) largest folders to Claude, through Claude Code on this Mac and your Claude subscription. It sends no file names and nothing that is inside a file.")
                .foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 440)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    func answer(_ advice: Advice, asked: Date) -> some View {
        let safe = advice.suggestions.filter(\.isSafe), check = advice.suggestions.filter { !$0.isSafe }
        return List {
            Section {
                Text(advice.summary).textSelection(.enabled)
            } footer: {
                Text("From Claude, \(age(of: asked)). Sizes are its reading of the last scan.")
            }
            if !safe.isEmpty {
                Section("Comes back by itself: \(human(bytes(safe)))") { ForEach(safe) { row($0) } }
            }
            if !check.isEmpty {
                Section("Look before you delete: \(human(bytes(check)))") { ForEach(check) { row($0) } }
            }
        }
        .listStyle(.inset)
    }

    func bytes(_ suggestions: [Suggestion]) -> Int64 { Int64(suggestions.reduce(0) { $0 + $1.gigabytes } * 1e9) }

    func row(_ s: Suggestion) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(s.title).fontWeight(.semibold)
                Spacer()
                Text(human(Int64(s.gigabytes * 1e9))).monospacedDigit()
                Button { model.reveal(path: s.path) } label: { Image(systemName: "magnifyingglass.circle") }
                    .buttonStyle(.plain).help("Reveal in Finder")
            }
            Text(s.path).font(.callout.monospaced()).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
            Text(s.what)
            Text(s.how).foregroundStyle(.secondary).textSelection(.enabled)
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
    }
}

/// A kind of removable folder on the dashboard: its name, a bar and its size. Opens the kind.
struct KindRow: View {
    let group: CleanUpGroup
    let colour: Color
    /// The bar's length, as a share of the longest bar.
    let share: Double
    let open: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: open) {
            HStack(spacing: 12) {
                Text(group.title).lineLimit(1).frame(width: 250, alignment: .leading)
                GeometryReader { geo in
                    UnevenRoundedRectangle(bottomTrailingRadius: 4, topTrailingRadius: 4).fill(colour)
                        .frame(width: max(2, geo.size.width * share))
                }
                .frame(height: 12)
                Text(human(group.bytes)).monospacedDigit().frame(width: 76, alignment: .trailing)
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
            }
            .padding(.vertical, 6).padding(.horizontal, 8)
            .background(RoundedRectangle(cornerRadius: 6).fill(.primary.opacity(hovering ? 0.06 : 0)))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help("\(group.title): \(human(group.bytes)) in \(group.items.count) \(group.items.count == 1 ? "folder" : "folders")")
        .accessibilityLabel("\(group.title), \(human(group.bytes))")
        .padding(.horizontal, -8)
    }
}

extension Color {
    /// Chart colours, stepped separately for the light and the dark window.
    private static func chart(light: UInt32, dark: UInt32) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let hex = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: CGFloat(hex >> 16 & 0xff) / 255, green: CGFloat(hex >> 8 & 0xff) / 255, blue: CGFloat(hex & 0xff) / 255, alpha: 1)
        })
    }
    static let cleanSafe = chart(light: 0x257de0, dark: 0x338ced)
    static let cleanCheck = chart(light: 0xf47230, dark: 0xe76624)
    static let cleanOther = chart(light: 0x9c9c9c, dark: 0x6f6f6f)
    static let cleanTrack = chart(light: 0xe7e7e7, dark: 0x303030)
}
