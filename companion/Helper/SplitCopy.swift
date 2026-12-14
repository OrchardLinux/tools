// A copy of the split's record where any computer the iPad trusts can read
// it over USB (AFC, which is rooted at /var/mobile/Media): the installer keeps
// no state of its own, so after a restart it learns from this file that a split
// was under way, at which size, at which step, and how often the iPad restarted
// there (PROTOCOL.md, "The split's copy"). The engine's own journal stays where
// it is (root's, 0700/0600); this copy is written in the same moments: by the
// worker right before each APFS call (after the engine wrote its journal), and
// by the helper whenever the operation changes. The worker then waits for the
// disk to settle before the call (`beforeCall`).
//
// Shared by the companion's helper and the in-app installer's helper.
import Foundation
import Darwin
import ResizeCore
import ResizeDevice
import NativeSystem

enum SplitCopy {
    static let directory = "/var/mobile/Media/Orchard"
    static let path = directory + "/split.json"
    /// mobile, which AFC runs as.
    static let mobile: uid_t = 501

    struct Step: Codable, Equatable {
        var number: Int
        var planned: Int
        var fromBytes: Int64
        var targetBytes: Int64
        enum CodingKeys: String, CodingKey {
            case number, planned
            case fromBytes = "from_bytes"
            case targetBytes = "target_bytes"
        }
    }

    struct Record: Codable, Equatable {
        var version = 1
        var operation: String
        /// running, completed or stopped.
        var status: String
        /// The APFS size the user approved (the plan's target).
        var approvedApfsBytes: Int64
        /// From the start of iPadOS's container to the end of the disk: what is
        /// split between iPadOS and the system installed after it.
        var splittableBytes: Int64
        /// The container's size when the split started, and as last measured.
        var startedFromBytes: Int64
        var apfsBytes: Int64
        var step: Step?
        /// When the step (or the operation, before its first step) started, Unix seconds.
        var stepStartedAt: Double
        /// Restarts of the iPad at this step (the same starting size) since a
        /// step last completed there. Kept across operations: a split continued
        /// after a restart starts its first step where the interrupted one did.
        var restarts: Int
        /// The boot (kern.bootsessionuuid) the record was written in.
        var boot: String
        /// palera1n, checkra1n or app (Dopamine, Amethyst): what started the helper.
        var route: String?
        /// The split stopped because the iPad restarted during it (the helper
        /// counted that restart): it is still to be finished at its size.
        var interrupted: Bool?
        var writtenAt: Double
        enum CodingKeys: String, CodingKey {
            case version, operation, status, step, restarts, boot, route, interrupted
            case approvedApfsBytes = "approved_apfs_bytes"
            case splittableBytes = "splittable_bytes"
            case startedFromBytes = "started_from_bytes"
            case apfsBytes = "apfs_bytes"
            case stepStartedAt = "step_started_at"
            case writtenAt = "written_at"
        }
    }

    static func read() -> Record? {
        guard let data = FileManager.default.contents(atPath: path) else { return nil }
        return try? JSONDecoder().decode(Record.self, from: data)
    }

    /// The copy as the operation has it now, carrying the restart count and
    /// the route from the copy before it.
    static func record(_ op: ResizeCore.Operation, previous: Record?, boot: String) -> Record {
        let status: String
        switch op.status {
        case .running: status = "running"
        case .completed: status = "completed"
        case .stopped, .unknown: status = "stopped"
        }
        let before = op.plan.before
        let apfs = before.partitions.first { $0.id == before.backingPartitionID }
        let apfsFirst = apfs?.firstLBA ?? before.firstUsableLBA
        // The split's space ends before the first partition after APFS that
        // isn't Linux (tvOS's recovery container), as the host counts it
        // (companion.rs, splittable_bytes): resuming compares the two.
        let splitLast = before.partitions.filter { $0.firstLBA > (apfs?.lastLBA ?? before.lastUsableLBA) && !$0.isLinux }
            .map(\.firstLBA).min().map { $0 - 1 } ?? before.lastUsableLBA
        let step = op.apfsStep.map { Step(number: $0.number, planned: max($0.number, $0.plannedCount), fromBytes: $0.fromBytes, targetBytes: $0.targetBytes) }
        var restarts = 0
        if status != "completed", let previous, let step, previous.step?.fromBytes == step.fromBytes {
            restarts = previous.restarts
        } else if status == "stopped", let previous, step == nil || previous.step == nil {
            restarts = previous.restarts
        }
        return Record(operation: op.id.uuidString, status: status, approvedApfsBytes: op.plan.targetBytes,
                      splittableBytes: (splitLast - apfsFirst + 1) * before.sectorSize,
                      startedFromBytes: before.containerBytes, apfsBytes: op.observedCapacityBytes ?? before.containerBytes,
                      step: step, stepStartedAt: op.stepStartedAt.timeIntervalSince1970, restarts: restarts,
                      boot: boot, route: previous?.route,
                      interrupted: status == "stopped" && previous?.interrupted == true && previous?.operation == op.id.uuidString ? true : nil,
                      writtenAt: Date().timeIntervalSince1970)
    }

    /// Rewrites the copy when the operation changed (all but the time it was written).
    static func update(_ op: ResizeCore.Operation?, boot: String) {
        guard let op else { return }
        let previous = read()
        var next = record(op, previous: previous, boot: boot)
        if var old = previous {
            old.writtenAt = next.writtenAt
            if old == next { return }
        }
        next.writtenAt = Date().timeIntervalSince1970
        write(next)
    }

    /// The worker, right before its APFS call: the engine's journal names the
    /// step it is released into. Writes the copy, writes out everything cached
    /// and waits until the disk has settled (`settle`), so that no write of
    /// ours is still in flight when the call takes its APFS lock: a write
    /// completing on the storage workloop needs that lock, and iPadOS then
    /// deadlocks and restarts (omarchy-a#113). The engine's quiet gate ran
    /// before the journal and this copy were written. Returns the log line,
    /// which the caller writes after the call: the log is on the same disk.
    static func beforeCall(journal: String) -> String {
        struct Journal: Decodable { var operation: ResizeCore.Operation }
        var step = "APFS call"
        if let data = FileManager.default.contents(atPath: journal + "/operation.json"),
           let saved = try? JSONDecoder().decode(Journal.self, from: data) {
            update(saved.operation, boot: DeviceEngine.bootIdentity())
            if let number = saved.operation.apfsStep?.number { step = "APFS shrink step \(number)" }
        }
        let wrote = ProcessInfo.processInfo.systemUptime
        Darwin.sync()
        let settled = settle(wrote: wrote, now: { ProcessInfo.processInfo.systemUptime },
                             sample: diskActivity, sleep: { Thread.sleep(forTimeInterval: $0) })
        return step + ": " + describe(settled)
    }

    /// How long the disk must show no write before the call, and how long the
    /// worker waits for that at most: the engine's gate found the disk quiet for
    /// 45 s just before, so what is left are the journal, this copy and their
    /// flush. A disk that does not settle must not hold the split: the call
    /// then goes ahead, and the log says so.
    static let settleQuietSeconds: Double = 5
    static let settleMaximumWait: Double = 30
    static let settlePollSeconds: Double = 0.5

    struct Settled: Equatable {
        /// The disk showed no write for `settleQuietSeconds`.
        var quiet: Bool
        /// Seconds the worker waited.
        var waited: Double
        /// Seconds from the last write seen (or the copy's own) to the call.
        var sinceLastWrite: Double
    }

    /// Polls `sample` until it has not changed for `settleQuietSeconds`, or
    /// `settleMaximumWait` passed. `wrote` is when the worker's own writes
    /// ended (before their flush). Clocks and probe are passed in for tests.
    static func settle(wrote: Double, now: () -> Double, sample: () -> DiskActivity, sleep: (Double) -> Void) -> Settled {
        let start = now()
        var last = sample()
        var lastWrite = wrote
        while true {
            let current = now()
            if current - start >= settleQuietSeconds && current - lastWrite >= settleQuietSeconds {
                return Settled(quiet: true, waited: current - start, sinceLastWrite: current - lastWrite)
            }
            if current - start >= settleMaximumWait {
                return Settled(quiet: false, waited: current - start, sinceLastWrite: current - lastWrite)
            }
            sleep(settlePollSeconds)
            let next = sample()
            if next != last { last = next; lastWrite = now() }
        }
    }

    static func describe(_ settled: Settled) -> String {
        let last = String(format: "last write %.1f s before the call", settled.sinceLastWrite)
        return settled.quiet
            ? "split copy written; the disk was quiet after \(Int(settled.waited)) s (\(last))"
            : "split copy written; the disk was still being written after \(Int(settled.waited)) s; called anyway (\(last))"
    }

    /// What the disk has written so far, read without touching it: the block
    /// drivers' write counters (IOKit, as the engine's quiet gate reads them)
    /// and the data volume's free blocks.
    static func diskActivity() -> DiskActivity {
        var bytes: UInt64 = 0, operations: UInt64 = 0
        let counted = raf_disk_write_totals(&bytes, &operations) == 0
        var info = statfs()
        let free = statfs("/private/var", &info) == 0 ? UInt64(info.f_bfree) : nil
        return DiskActivity(writeBytes: counted ? bytes : nil, writeOperations: counted ? operations : nil, freeBlocks: free)
    }

    /// The helper's start: a copy that says running from another boot means
    /// the iPad restarted during that step. It counts, and the copy says
    /// stopped until the engine reports again; the route is this helper's.
    static func helperStarted(route: String) {
        guard var copy = read() else { return }
        let boot = DeviceEngine.bootIdentity()
        if copy.status == "running" && copy.boot != boot {
            copy.restarts += 1
            copy.status = "stopped"
            copy.interrupted = true
            copy.boot = boot
        }
        copy.route = route
        copy.writtenAt = Date().timeIntervalSince1970
        write(copy)
    }

    /// Readable by mobile (0755 folder, 0644 file, no data protection),
    /// replaced in one step and flushed to the storage itself before the
    /// caller goes on: an APFS call may freeze the iPad right after.
    static func write(_ record: Record) {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        guard var data = try? encoder.encode(record) else { return }
        data.append(0x0a)
        mkdir(directory, 0o755)
        chown(directory, mobile, mobile)
        chmod(directory, 0o755)
        let temporary = directory + "/.split.json.new"
        let fd = open(temporary, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC | O_NOFOLLOW, 0o644)
        guard fd >= 0 else { return }
        let written = data.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
        #if os(iOS)
        // Class D: readable before the first unlock, like the engine's journal.
        _ = fcntl(fd, F_SETPROTECTIONCLASS, 4)
        #endif
        fchown(fd, mobile, mobile)
        fchmod(fd, 0o644)
        if fcntl(fd, F_FULLFSYNC) != 0 { fsync(fd) }
        close(fd)
        guard written == data.count, rename(temporary, path) == 0 else { unlink(temporary); return }
        let folder = open(directory, O_RDONLY | O_CLOEXEC)
        if folder >= 0 {
            if fcntl(folder, F_FULLFSYNC) != 0 { fsync(folder) }
            close(folder)
        }
    }
}
