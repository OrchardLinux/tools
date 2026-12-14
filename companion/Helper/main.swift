// The companion's root helper: answers the installer over usbmux
// (PROTOCOL.md) and splits the storage with resize-apfs's engine. It keeps
// the app informed through a status file; the app never talks to it.
//
// It runs in two places. The overlay's launchd job starts it without
// arguments in a palera1n boot. The app inside Dopamine (App/EmbeddedApp.swift)
// installs it as a launch daemon with
//   --state-dir DIR --token HEX --ipc-dir DIR --embedded IDENTIFIER PROCESS
//   --attempt-file FILE
import Foundation
import Darwin
import ResizeCore
import ResizeDevice
import NativeSystem

let port: UInt16 = 49720
let protocolVersion = 1
/// The overlay, which only a palera1n boot has.
let overlay = "/cores/binpack"
/// The installer's token as a file (--token-file PATH), by default the overlay's.
let tokenPath = argument("--token-file") ?? overlay + "/usr/share/orchard-companion/token"
/// --state-dir DIR holds the status file and the log (helper.log, where the launch
/// daemon sends the helper's output). The app inside Dopamine names a folder on the data
/// partition: iOS empties /var/run after the screen restart that starts the helper.
let stateDirectory = argument("--state-dir")
let statusDirectory = stateDirectory ?? "/var/run/orchard-companion"
let logPath = stateDirectory.map { $0 + "/helper.log" } ?? "/cores/orchard-companion.log"
/// The engine's journal of the split.
let journalDirectory = "/var/root/Library/OrchardCompanion"
/// --embedded IDENTIFIER PROCESS: the helper serves the app inside Dopamine, known by its
/// bundle identifier and the name of its process.
let embedded: (identifier: String, process: String)? = {
    let args = CommandLine.arguments
    guard let index = args.firstIndex(of: "--embedded"), index + 2 < args.count else { return nil }
    return (args[index + 1], args[index + 2])
}()
let maxLine = 1 << 20

@_silgen_name("oc_ecid") func oc_ecid(_ out: UnsafeMutablePointer<UInt64>) -> Int32
@_silgen_name("oc_running") func oc_running(_ name: UnsafePointer<CChar>) -> Int32
@_silgen_name("oc_springboard_launch") func oc_springboard_launch(_ bundleID: UnsafePointer<CChar>) -> Int32
@_silgen_name("oc_restart") func oc_restart() -> Int32

/// The overlay's app, which the helper registers with iPadOS itself: at
/// palera1n's loader path, or on tvOS at its TV loader path (the image
/// palera1n mounts there holds the companion's tvOS app).
let overlayBundleID = "org.orchardlinux.companion"
let appPath = [overlay + "/Applications/palera1nLoader.app", overlay + "/Applications/palera1nLoaderTV.app"]
    .first { FileManager.default.fileExists(atPath: $0 + "/OrchardCompanion") } ?? overlay + "/Applications/palera1nLoader.app"
let uicache = overlay + "/usr/bin/uicache"
let started = Date()
/// When the helper started; operations before it belong to an earlier boot.
let helperStarted = started

/// The helper's log lines while the engine keeps the disk quiet (an APFS call in
/// flight, or the wait before one: DeviceEngine.keepsDiskQuiet). The log is a
/// file on the data partition, so they stay in memory and are written after.
final class HeldLog: @unchecked Sendable {
    private let lock = NSLock()
    private var lines: [String] = []
    /// Set once the engine exists.
    var quiet: () -> Bool = { false }

    func write(_ line: String) {
        lock.lock(); defer { lock.unlock() }
        if quiet() {
            // Bounded: a call never logs much, but memory must not grow without end.
            if lines.count < 2000 { lines.append(line) }
            return
        }
        for held in lines { print(held) }
        lines.removeAll()
        print(line)
        fflush(stdout)
    }
}
let heldLog = HeldLog()

/// A line in the helper's log with seconds since the helper started, to see
/// where the time between boot and the app goes.
func log(_ message: String) {
    heldLog.write(String(format: "[%7.1fs] ", Date().timeIntervalSince(started)) + message)
}

/// Gets the app onto the screen without the user looking for it: opens it
/// until its process runs. The overlay's app it first registers with iPadOS, as
/// early as iPadOS takes it (palera1n's daemon does the same, possibly later);
/// the app inside Dopamine is an installed app already.
final class Launcher: @unchecked Sendable {
    private let lock = NSLock()
    /// Inside Dopamine the app is opened after a screen restart it asked for itself:
    /// the note of its attempt to get access (--attempt-file) is there then. Another
    /// app's restart, with both installed, leaves this one closed.
    private var wanted: Bool = {
        let args = CommandLine.arguments
        guard embedded != nil, let index = args.firstIndex(of: "--attempt-file"), index + 1 < args.count else { return true }
        return FileManager.default.fileExists(atPath: args[index + 1])
    }()
    private let bundleID = embedded?.identifier ?? overlayBundleID
    private let process = embedded?.process ?? "OrchardCompanion"

    /// Open the app again (when the computer connects, for 2.7).
    func want() { lock.lock(); wanted = true; lock.unlock() }

    func run() {
        Thread.detachNewThread { [self] in
            var registered = embedded != nil, lastRegister = Date.distantPast
            while true {
                Thread.sleep(forTimeInterval: 1)
                autoreleasepool {
                    lock.lock(); let open = wanted; lock.unlock()
                    if !registered {
                        if installed() {
                            registered = true
                            log("app registered with iPadOS")
                        } else if FileManager.default.fileExists(atPath: appPath + "/OrchardCompanion"),
                                  Date().timeIntervalSince(lastRegister) > 3 {
                            lastRegister = Date()
                            log("registering the app: uicache exit \(spawn([uicache, "-p", appPath]))")
                        }
                        return
                    }
                    guard open else { return }
                    if oc_running(process) != 0 {
                        log("app running")
                        lock.lock(); wanted = false; lock.unlock()
                        return
                    }
                    let viaLS = openWithLaunchServices()
                    let viaSB = viaLS ? 0 : oc_springboard_launch(bundleID)
                    log("opening the app: LaunchServices \(viaLS), SpringBoard \(viaSB)")
                }
            }
        }
    }

    private func workspace() -> NSObject? {
        guard let type = NSClassFromString("LSApplicationWorkspace") as? NSObject.Type else { return nil }
        return type.perform(NSSelectorFromString("defaultWorkspace"))?.takeUnretainedValue() as? NSObject
    }

    private func installed() -> Bool {
        guard let ws = workspace() else { return false }
        let selector = NSSelectorFromString("applicationIsInstalled:")
        guard ws.responds(to: selector) else { return false }
        typealias Call = @convention(c) (AnyObject, Selector, NSString) -> Bool
        return unsafeBitCast(ws.method(for: selector), to: Call.self)(ws, selector, bundleID as NSString)
    }

    private func openWithLaunchServices() -> Bool {
        guard let ws = workspace() else { return false }
        let selector = NSSelectorFromString("openApplicationWithBundleID:")
        guard ws.responds(to: selector) else { return false }
        typealias Call = @convention(c) (AnyObject, Selector, NSString) -> Bool
        return unsafeBitCast(ws.method(for: selector), to: Call.self)(ws, selector, bundleID as NSString)
    }

    private func spawn(_ argv: [String]) -> Int32 {
        var pid: pid_t = 0
        let args = argv.map { strdup($0) } + [nil]
        defer { args.forEach { free($0) } }
        guard posix_spawn(&pid, argv[0], nil, nil, args, environ) == 0 else { return -1 }
        var status: Int32 = 0
        while waitpid(pid, &status, 0) < 0 && errno == EINTR {}
        return status
    }
}

func machine() -> String {
    var length = 0
    guard sysctlbyname("hw.machine", nil, &length, nil, 0) == 0, length > 0, length < 256 else { return "unknown" }
    var buffer = [CChar](repeating: 0, count: length)
    guard sysctlbyname("hw.machine", &buffer, &length, nil, 0) == 0 else { return "unknown" }
    return String(cString: buffer)
}

func ecid() -> String? {
    var value: UInt64 = 0
    guard oc_ecid(&value) == 0, value != 0 else { return nil }
    return String(value, radix: 16)
}

func constantTimeEqual(_ lhs: String, _ rhs: String) -> Bool {
    let a = Array(lhs.utf8), b = Array(rhs.utf8)
    guard a.count == b.count else { return false }
    return zip(a, b).reduce(UInt8(0)) { $0 | ($1.0 ^ $1.1) } == 0
}

/// The system the installer installs (the iPad app's words): `--system NAME`
/// with %20 for each space, where arguments are split on spaces; else the
/// file next to the token's.
let systemName: String = {
    if let name = argument("--system")?.replacingOccurrences(of: "%20", with: " "), !name.isEmpty {
        return name
    }
    let path = (tokenPath as NSString).deletingLastPathComponent + "/system"
    let name = (try? String(contentsOfFile: path, encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    return name.isEmpty ? "the system" : name
}()

final class Status: @unchecked Sendable {
    private let lock = NSLock()
    /// True while the engine keeps the disk quiet: the file is not rewritten then.
    var quiet: () -> Bool = { false }
    private var lastPing: Date?
    /// The engine's last snapshot, so the file can be written without waiting
    /// for the next (slow) inspection.
    private var lastSnapshot: ServiceSnapshot?
    func pinged() { lock.lock(); lastPing = Date(); lock.unlock() }
    /// A new snapshot from the engine's loop.
    func update(_ snapshot: ServiceSnapshot?) {
        lock.lock(); lastSnapshot = snapshot; lock.unlock()
        rewrite()
    }
    /// The file with the current connection and the last snapshot: on connect,
    /// and every second from its own thread (not held up by inspections).
    func rewrite() {
        if quiet() { return }
        lock.lock(); let snapshot = lastSnapshot; lock.unlock()
        write(snapshot)
    }
    var hostConnected: Bool {
        lock.lock(); defer { lock.unlock() }
        return lastPing.map { Date().timeIntervalSince($0) < 5 } ?? false
    }

    /// The app's view of the engine's operation.
    func write(_ snapshot: ServiceSnapshot?) {
        var phase = "idle", started: Double? = nil, message: String? = nil
        // Only a split started since the helper started (this boot) is shown;
        // an older record is history (e.g. a split that completed before the
        // disk changed, which the engine reports as stopped).
        if let op = snapshot?.operation, op.startedAt >= helperStarted {
            started = op.startedAt.timeIntervalSince1970
            switch op.status {
            case .running: phase = "splitting"
            case .completed: phase = "done"
            case .stopped, .unknown: phase = "failed"; message = op.message
            }
        }
        let value: [String: Any] = ["host": hostConnected, "phase": phase, "system": systemName,
                                    "started": started.map { $0 as Any } ?? NSNull(),
                                    "message": message.map { $0 as Any } ?? NSNull()]
        guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]) else { return }
        let url = URL(fileURLWithPath: statusDirectory).appendingPathComponent("status.json")
        try? data.write(to: url, options: .atomic)
        chmod(url.path, 0o644)
    }
}

/// This boot (kern.bootsessionuuid), as the engine names it.
let boot = DeviceEngine.bootIdentity()

/// What started this helper, for the split's copy: the app inside Dopamine or
/// Amethyst, palera1n's overlay, or checkra1n's session (neither of the others).
let route = embedded != nil ? "app" : FileManager.default.fileExists(atPath: overlay) ? "palera1n" : "checkra1n"

final class Server: @unchecked Sendable {
    let engine: DeviceEngine
    let token: String
    let status = Status()
    let launcher = Launcher()
    /// The engine's latest snapshot, encoded. The engine holds its lock while
    /// a resize step runs (minutes, when shrinking), so requests answer from
    /// this copy, refreshed every second, and never wait for the resize.
    private let latestLock = NSLock()
    private var latest: Data?

    private func publish(_ snapshot: ServiceSnapshot?) {
        guard let snapshot, let data = try? JSONEncoder().encode(snapshot) else { return }
        latestLock.lock(); latest = data; latestLock.unlock()
    }

    private func latestSnapshot() throws -> Data {
        latestLock.lock(); let data = latest; latestLock.unlock()
        if let data { return data }
        let fresh = try JSONEncoder().encode(engine.snapshot())
        latestLock.lock(); latest = fresh; latestLock.unlock()
        return fresh
    }

    /// Held locked for as long as the helper runs: one helper owns the journal.
    private let lockFD: Int32

    init() throws {
        guard geteuid() == 0 else { throw ResizeError("The companion helper must run as root.") }
        // --token HEX, else the token's file.
        let raw = try argument("--token") ?? String(contentsOfFile: tokenPath, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        guard raw.count == 64, raw.allSatisfy(\.isHexDigit) else { throw ResizeError("The installer's token is missing or malformed.") }
        token = raw.lowercased()
        try FileManager.default.createDirectory(atPath: journalDirectory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        lockFD = open(journalDirectory + "/helper.lock", O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0o600)
        guard lockFD >= 0, flock(lockFD, LOCK_EX | LOCK_NB) == 0 else { throw ResizeError("Another companion helper owns the operation journal.") }
        try FileManager.default.createDirectory(atPath: statusDirectory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        // A copy left running in another boot: the iPad restarted during that step.
        SplitCopy.helperStarted(route: route)
        let source = DeviceSource(path: "/dev/disk0", fixtureSectorSize: nil, writesEnabled: true)
        engine = try DeviceEngine(source: source, directory: URL(fileURLWithPath: journalDirectory),
                                  executable: URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL.path)
        // Each system snapshot check, with what it read (every snapshot's markers and
        // parse notes): a refused removal can be diagnosed from this log alone.
        engine.log = { log($0) }
        // While an APFS call is in flight, or the engine waits for a quiet disk before
        // one, the helper writes nothing to the disk (tools#283): no status file, no
        // log line, no USB copy. Requests are answered from memory.
        let engine = engine
        status.quiet = { engine.keepsDiskQuiet }
        heldLog.quiet = { engine.keepsDiskQuiet }
    }

    func run() throws {
        log("helper started")
        // The first answer is the engine's verdict on this boot: a record left
        // running reads "unknown" until the first inspection, and an installer
        // that asked in between was told to restart the iPad (the make-room map's
        // first answer after a restart).
        engine.refresh()
        let first = try? engine.snapshot()
        publish(first)
        SplitCopy.update(first?.operation, boot: boot)
        log("first inspection done")
        launcher.run()
        Thread.detachNewThread { [status] in
            while true {
                autoreleasepool {
                    status.rewrite()
                }
                Thread.sleep(forTimeInterval: 1)
            }
        }
        // The engine's own loop: inspect, then publish (its own thread; the
        // engine is synchronous and lock-guarded, iOS 12 has no async).
        Thread.detachNewThread { [self] in
            while true {
                autoreleasepool {
                    engine.refresh()
                    let snapshot = try? engine.snapshot()
                    publish(snapshot)
                    status.update(snapshot)
                    // The copy any computer reads over USB (SplitCopy.swift); the worker
                    // writes it itself right before its call.
                    if !engine.keepsDiskQuiet { SplitCopy.update(snapshot?.operation, boot: boot) }
                }
                Thread.sleep(forTimeInterval: 1)
            }
        }
        let listener = socket(AF_INET, SOCK_STREAM, 0)
        guard listener >= 0 else { throw ResizeError("Cannot create the installer's socket.") }
        var yes: Int32 = 1
        setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(listener, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        guard bound == 0, listen(listener, 4) == 0 else { throw ResizeError("Cannot listen on 127.0.0.1:\(port).") }
        log("listening on 127.0.0.1:\(port)")
        // The app inside Dopamine takes this file as the sign that its helper serves
        // (resize-apfs's Access/StorageAccess.swift). It holds nothing: the app never connects.
        if let ipc = argument("--ipc-dir") {
            try FileManager.default.createDirectory(atPath: ipc, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            guard FileManager.default.createFile(atPath: ipc + "/client.token", contents: nil, attributes: [.posixPermissions: 0o600]) else {
                throw ResizeError("Cannot write \(ipc)/client.token.")
            }
        }
        // Connections on their own threads; the main thread stays free for
        // the status loop above (a main-actor task).
        Thread.detachNewThread { [self] in
            while true {
                let fd = accept(listener, nil, nil)
                if fd < 0 { if errno == EINTR { continue }; log("accept failed: \(errno)"); continue }
                Thread.detachNewThread { [self] in
                    serve(fd)
                    forget(fd)
                    close(fd)
                }
            }
        }
        dispatchMain()
    }

    /// The installer's current connection. A newer one replaces it (the
    /// installer reconnected), so a dead connection never blocks the next.
    private let connections = NSLock()
    private var current: Int32?

    private func adopt(_ fd: Int32) {
        connections.lock()
        if let old = current, old != fd {
            shutdown(old, SHUT_RDWR)
            log("a newer connection replaced the previous one")
        }
        current = fd
        connections.unlock()
    }

    private func forget(_ fd: Int32) {
        connections.lock()
        if current == fd { current = nil; log("the computer disconnected") }
        connections.unlock()
    }

    private func serve(_ fd: Int32) {
        var timeout = timeval(tv_sec: 10, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
        var noSigpipe: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigpipe, socklen_t(MemoryLayout<Int32>.size))
        var buffer = Data()
        var authenticated = false
        while let line = readLine(fd, &buffer) {
            let keepOpen: Bool = autoreleasepool {
                guard let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
                      object.count == 1, let (name, body) = object.first else { return false }
                let args = body as? [String: Any] ?? [:]
                if !authenticated {
                    guard name == "hello", let given = args["token"] as? String,
                          constantTimeEqual(given.lowercased(), token) else { return false }
                    authenticated = true
                    adopt(fd)
                    status.pinged()
                    // The app shows the computer as connected right away.
                    status.rewrite()
                    log("the computer connected")
                    launcher.want()
                    reply(fd, ok: ["protocol": protocolVersion, "ecid": ecid() as Any? ?? NSNull(), "machine": machine(), "boot": boot,
                                   "started": helperStarted.timeIntervalSince1970])
                    return true
                }
                status.pinged()
                do {
                    switch name {
                    case "ping": reply(fd, ok: [:])
                    case "restart":
                        // The installer quit: back to normal iPadOS.
                        guard engine.idleForRestart else { throw ResizeError("The storage is being split; restart later.") }
                        reply(fd, ok: [:])
                        log("restarting for the installer")
                        Thread.detachNewThread {
                            Thread.sleep(forTimeInterval: 0.5)
                            // The kernel's own restart (no tool needed: works on any route).
                            log("restart: \(oc_restart())")
                        }
                    case "log":
                        // The helper's own log (timings from boot to the app), its last 64 KiB.
                        let data = FileManager.default.contents(atPath: logPath) ?? Data()
                        reply(fd, ok: ["text": String(decoding: data.suffix(65536), as: UTF8.self)])
                    case "snapshot": try reply(fd, okJSON: latestSnapshot())
                    case "split":
                        guard let bytes = (args["apfs_bytes"] as? NSNumber)?.int64Value,
                              let revisionText = args["revision"] as? String, let revision = UUID(uuidString: revisionText)
                        else { throw ResizeError("A split needs apfs_bytes and the layout's revision.") }
                        // Partitions after APFS the user approved erasing, when the size needs their space.
                        let replacing = (args["replacing"] as? [String] ?? []).compactMap(UUID.init(uuidString:))
                        guard replacing.count == (args["replacing"] as? [String] ?? []).count else { throw ResizeError("replacing holds an invalid partition id.") }
                        let plan = try engine.plan(PlanRequest(revision: revision, requestedBytes: bytes, createLinux: false, replacing: replacing))
                        let data = try JSONEncoder().encode(engine.start(StartRequest(planID: plan.id, requestID: UUID())))
                        try reply(fd, okJSON: data)
                        // The copy shows the running split from now on, and the app's
                        // status file says so before the engine first keeps the disk quiet.
                        let started = try? engine.snapshot()
                        publish(started)
                        status.update(started)
                    case "remove_snapshot":
                        // iPadOS 12-14: the system snapshot that keeps APFS from shrinking,
                        // which the user approved removing. The engine checks it again (the
                        // layout's revision, the name, that iPadOS neither runs from it nor
                        // reverts to it) and inspects the storage afterwards.
                        guard let name = args["name"] as? String, !name.isEmpty,
                              let revisionText = args["revision"] as? String, let revision = UUID(uuidString: revisionText)
                        else { throw ResizeError("Removing a snapshot needs its name and the layout's revision.") }
                        log("removing the snapshot \(name)")
                        let snapshot = try engine.removeSnapshot(SnapshotRequest(revision: revision, name: name))
                        log("removed the snapshot \(name)")
                        try reply(fd, okJSON: JSONEncoder().encode(snapshot))
                        publish(snapshot)
                    case "rename_snapshot":
                        // iPadOS 12-14 runs from its update snapshot: renamed (to
                        // checkra1n's orig-fs) so the next start runs without it,
                        // which the user approved. The engine checks it again,
                        // answers, then restarts the device itself.
                        guard let name = args["name"] as? String, !name.isEmpty,
                              let revisionText = args["revision"] as? String, let revision = UUID(uuidString: revisionText)
                        else { throw ResizeError("Renaming a snapshot needs its name and the layout's revision.") }
                        log("renaming the snapshot \(name); the device restarts")
                        let snapshot = try engine.renameSnapshot(SnapshotRequest(revision: revision, name: name))
                        try reply(fd, okJSON: JSONEncoder().encode(snapshot))
                    default: throw ResizeError("Unknown request.")
                    }
                } catch {
                    reply(fd, error: error.localizedDescription)
                }
                return true
            }
            if !keepOpen { return }
        }
    }

    private func readLine(_ fd: Int32, _ buffer: inout Data) -> Data? {
        while true {
            if let newline = buffer.firstIndex(of: 0x0a) {
                let line = buffer[buffer.startIndex..<newline]
                buffer.removeSubrange(buffer.startIndex...newline)
                return Data(line)
            }
            guard buffer.count < maxLine else { return nil }
            var chunk = [UInt8](repeating: 0, count: 65536)
            let n = recv(fd, &chunk, chunk.count, 0)
            if n < 0 && errno == EINTR { continue }
            guard n > 0 else { return nil }
            buffer.append(contentsOf: chunk[0..<n])
        }
    }

    private func send(_ fd: Int32, _ data: Data) {
        var line = data
        line.append(0x0a)
        line.withUnsafeBytes { raw in
            var done = 0
            while done < raw.count {
                let n = Darwin.send(fd, raw.baseAddress!.advanced(by: done), raw.count - done, 0)
                if n < 0 && errno == EINTR { continue }
                if n <= 0 { return }
                done += n
            }
        }
    }

    private func reply(_ fd: Int32, ok: [String: Any]) {
        if let data = try? JSONSerialization.data(withJSONObject: ["ok": ok]) { send(fd, data) }
    }

    /// An answer whose body is already JSON (the engine's own encoding).
    private func reply(_ fd: Int32, okJSON body: Data) throws {
        var data = Data("{\"ok\":".utf8)
        data.append(body)
        data.append(Data("}".utf8))
        send(fd, data)
    }

    private func reply(_ fd: Int32, error message: String) {
        if let data = try? JSONSerialization.data(withJSONObject: ["error": ["message": message]]) { send(fd, data) }
    }
}

extension DeviceEngine {
    /// No split running: a restart can't cut one off.
    var idleForRestart: Bool {
        (try? snapshot())?.operation.map { $0.status != .running } ?? true
    }
}

func argument(_ name: String) -> String? {
    let args = CommandLine.arguments
    return args.firstIndex(of: name).flatMap { $0 + 1 < args.count ? args[$0 + 1] : nil }
}

signal(SIGPIPE, SIG_IGN)
do {
    // The engine runs each storage step in a worker it starts from this same
    // executable, released only by its supervising helper.
    if let job = argument("--worker") {
        guard let gate = argument("--gate-fd").flatMap(Int32.init), raf_wait_for_release(gate) == 0 else {
            throw ResizeError("Worker was not released by its supervising helper; no mutation was attempted.")
        }
        close(gate)
        // The engine wrote its journal before releasing this worker; the copy
        // follows it before the APFS call, which may freeze the iPad, and the
        // disk settles. Its line is logged after the call: the log is on that disk.
        let settled = SplitCopy.beforeCall(journal: journalDirectory)
        do {
            try DeviceWorker.runFile(URL(fileURLWithPath: job))
        } catch {
            log("worker: " + settled)
            throw error
        }
        log("worker: " + settled)
        exit(0)
    }
    guard embedded != nil || !CommandLine.arguments.contains("--embedded") else {
        throw ResizeError("--embedded needs the app's identifier and process name.")
    }
    // What an earlier start left says nothing about this one.
    if let stateDirectory { unlink(stateDirectory + "/status.json") }
    if let ipc = argument("--ipc-dir") { unlink(ipc + "/client.token") }
    if embedded != nil {
        // A palera1n boot brings its own companion, which serves the same port.
        if FileManager.default.fileExists(atPath: overlay) {
            log("idle: this boot has the overlay's companion")
            while FileManager.default.fileExists(atPath: overlay) { Thread.sleep(forTimeInterval: 10) }
        }
        // Nothing here works before the first unlock since the device started:
        // the journal's files and the app both need it.
        FirstUnlock.wait(log: log)
        // That app asks for no terminal password, so Dopamine's default one must not stay.
        Thread.detachNewThread { TerminalPassword.replaceDefault(log: log) }
    }
    try Server().run()
} catch {
    fputs("Orchard companion stopped: \(error.localizedDescription)\n", stderr)
    exit(1)
}
