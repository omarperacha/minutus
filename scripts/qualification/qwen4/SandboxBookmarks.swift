import AppKit
import Foundation

struct StudyError: Error, CustomStringConvertible {
    let description: String

    init(_ description: String) {
        self.description = description
    }
}

func sample(_ url: URL) throws -> UInt64 {
    let reader = try FileHandle(forReadingFrom: url)
    defer { try? reader.close() }
    let size = try reader.seekToEnd()
    guard size > 8 else { throw StudyError("selected file is too short") }
    try reader.seek(toOffset: 0)
    guard try reader.read(upToCount: 4) == Data("GGUF".utf8) else {
        throw StudyError("selected file has no GGUF header")
    }
    try reader.seek(toOffset: size - 4)
    guard try reader.read(upToCount: 4)?.count == 4 else {
        throw StudyError("the end of the selected file is inaccessible")
    }
    return size
}

func bookmarkDirectory() throws -> URL {
    guard ProcessInfo.processInfo.environment["APP_SANDBOX_CONTAINER_ID"] != nil else {
        throw StudyError("probe did not enter the macOS App Sandbox")
    }
    let base = try FileManager.default.url(
        for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
    let directory = base.appendingPathComponent("QW4-001 Bookmarks", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    return directory
}

func register(_ paths: [URL], directory: URL) throws {
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    if #available(macOS 14.0, *) {
        app.activate()
    } else {
        app.activate(ignoringOtherApps: true)
    }
    for (index, expected) in paths.enumerated() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = expected.deletingLastPathComponent()
        panel.message = "Choose \(expected.lastPathComponent) for the Qwen4 read-only access check (\(index + 1) of \(paths.count))."
        panel.prompt = "Grant read access"
        guard panel.runModal() == .OK, let url = panel.url,
              url.resolvingSymlinksInPath() == expected.resolvingSymlinksInPath() else {
            throw StudyError("the expected file was not selected")
        }
        let bookmark = try url.bookmarkData(
            options: [.withSecurityScope, .securityScopeAllowOnlyReadAccess],
            includingResourceValuesForKeys: nil, relativeTo: nil)
        try bookmark.write(to: directory.appendingPathComponent("\(index).bookmark"), options: .atomic)
        print("registered \(index) \(expected.lastPathComponent)")
    }
}

func activateBookmark(index: Int, expected: URL, directory: URL) throws -> URL {
    var stale = false
    let book = try Data(contentsOf: directory.appendingPathComponent("\(index).bookmark"))
    let scoped = try URL(
        resolvingBookmarkData: book,
        options: [.withSecurityScope, .withoutImplicitStartAccessing, .withoutUI, .withoutMounting],
        relativeTo: nil, bookmarkDataIsStale: &stale)
    guard !stale else {
        throw StudyError("stored bookmark is stale for member \(index)")
    }
    guard scoped.startAccessingSecurityScopedResource() else {
        throw StudyError("macOS denied the stored security scope for member \(index)")
    }
    guard scoped.resolvingSymlinksInPath() == expected.resolvingSymlinksInPath() else {
        scoped.stopAccessingSecurityScopedResource()
        throw StudyError("member \(index) reopened a different URL")
    }
    return scoped
}

func reopen(_ paths: [URL], directory: URL) throws {
    for (index, expected) in paths.enumerated() {
        let ambientRead = (try? sample(expected)) != nil
        let scoped = try activateBookmark(index: index, expected: expected, directory: directory)
        let size: UInt64
        do {
            defer { scoped.stopAccessingSecurityScopedResource() }
            size = try sample(scoped)
        }
        let releasedRead = (try? sample(expected)) != nil
        print("reopened \(index) bytes=\(size) ambient_read=\(ambientRead) after_release=\(releasedRead)")
        guard !ambientRead, !releasedRead else {
            throw StudyError("path had ambient reads; bookmark-only access is unproven for \(expected.lastPathComponent)")
        }
    }
}

func live(_ args: ArraySlice<String>, directory: URL) throws -> Int32 {
    guard args.count == 5 else {
        throw StudyError("expected context, managed shard, and the three marked external paths")
    }
    let config = Array(args)
    var scopes = [URL]()
    defer { scopes.reversed().forEach { $0.stopAccessingSecurityScopedResource() } }
    for (index, path) in config.dropFirst(2).enumerated() {
        let expected = URL(fileURLWithPath: path).standardizedFileURL
        guard (try? sample(expected)) == nil else {
            throw StudyError("external member \(index) had ambient read authority")
        }
        scopes.append(try activateBookmark(index: index, expected: expected, directory: directory))
    }
    let library = Bundle.main.bundleURL.appendingPathComponent("Contents/Frameworks/libqw4_live_embedded.dylib")
    guard let handle = dlopen(library.path, RTLD_NOW | RTLD_LOCAL) else {
        throw StudyError("cannot load the pinned native probe library: \(String(cString: dlerror()))")
    }
    guard let symbol = dlsym(handle, "qw4_live_entry") else {
        throw StudyError("the pinned native probe entry point is missing")
    }
    typealias Entry = @convention(c) (Int32, UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Int32
    let entry = unsafeBitCast(symbol, to: Entry.self)
    let canonical = scopes.map { $0.resolvingSymlinksInPath().path }
    let nativeArgs = [CommandLine.arguments[0], config[0], canonical[2], canonical[0], config[1], canonical[1]]
    var owned = nativeArgs.map { strdup($0) }
    defer { owned.forEach { free($0) } }
    guard owned.allSatisfy({ $0 != nil }) else {
        throw StudyError("cannot allocate arguments for the native probe")
    }
    owned.append(nil)
    return owned.withUnsafeMutableBufferPointer { entry(Int32(nativeArgs.count), $0.baseAddress!) }
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    guard args.count >= 2 else {
        throw StudyError("expected register/reopen and the selected file paths")
    }
    let directory = try bookmarkDirectory()
    let paths = args.dropFirst().map { URL(fileURLWithPath: $0).standardizedFileURL }
    switch args[0] {
    case "register": try register(paths, directory: directory)
    case "reopen": try reopen(paths, directory: directory)
    case "live": exit(try live(args.dropFirst(), directory: directory))
    default: throw StudyError("expected register, reopen, or live")
    }
} catch {
    FileHandle.standardError.write(Data("\(error)\n".utf8))
    exit(1)
}
