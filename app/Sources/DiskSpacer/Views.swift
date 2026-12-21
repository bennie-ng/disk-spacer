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
                Button { model.startScan() } label: { Label("Scan Again", systemImage: "arrow.clockwise") }
                    .help("Scan again")
                    .disabled(model.isScanning)
            }
        }
        .task {
            await model.reload()
            model.startScan()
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
        .onTapGesture { if case .smaller = row.kind { model.showSmaller.toggle() } else { model.selection = row.id } }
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
