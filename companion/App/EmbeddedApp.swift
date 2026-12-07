// The companion inside the Dopamine app, or the Amethyst app on iOS 12 and 13 (no DFU):
// its settings for resize-apfs's shared access code (Access/StorageAccess.swift there)
// and its start. Amethyst's files live in the system's root, not /var/jb: StorageAccess
// moves the payload's path there by itself (`rooted(at:)`).
import UIKit

extension StorageAccess.Configuration {
    static var companion: StorageAccess.Configuration {
        let folder = "/private/var/OrchardCompanion"
        // What the installer on the computer put into the app before signing it
        // (--token and the token's 64 hex digits), separated by spaces or line ends.
        let given = Bundle.main.url(forResource: "helper-arguments", withExtension: "txt")
            .flatMap { try? String(contentsOf: $0, encoding: .utf8) }?
            .components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty } ?? []
        // The Amethyst part (iOS 12.0 to 13.7) brings the Swift runtime its helper needs
        // where iOS has none (12.0 and 12.1), as payloads; the helper looks for it here.
        let runtime: [(resource: String, path: String)] = (Bundle.main.urls(forResourcesWithExtension: "payload", subdirectory: nil) ?? [])
            .map { $0.deletingPathExtension().lastPathComponent }
            .filter { $0.hasPrefix("libswift") && $0.hasSuffix(".dylib") }
            .sorted()
            .map { (resource: $0, path: "/var/jb/usr/libexec/orchard-companion/Frameworks/" + $0) }
        return StorageAccess.Configuration(
            name: "Orchard Installer", state: "OrchardCompanion", folder: folder, label: "org.orchardlinux.companion.embedded",
            payloads: [(resource: "orchard-companion", path: "/var/jb/usr/libexec/orchard-companion/orchard-companion")] + runtime,
            // The helper's status file and log are in the folder.
            arguments: ["--state-dir", folder] + given,
            lock: "/var/root/Library/OrchardCompanion/helper.lock",
            leftovers: [])
    }
}

/// Started by resize-apfs's Access/AccessBridge.m (Dopamine) or Access/AmethystBridge.m
/// (Amethyst) once the app has launched.
@objc(RAFEmbeddedApp) final class EmbeddedApp: NSObject {
    private static var window: UIWindow?

    @objc(startWithBridge:) static func start(bridge: AnyObject) {
        guard window == nil else { return }
        let access = StorageAccess(bridge: unsafeBitCast(bridge, to: AccessBridge.self), configuration: .companion)
        let status = access.configuration.folder + "/status.json"
        // The helper's folder is outside what the app may read by itself.
        let controller = StatusController(gate: .checking) {
            var data: Data?
            access.privileged { data = FileManager.default.contents(atPath: status) }
            return data
        }
        func begin(_ entry: StorageAccess.Entry) {
            access.begin(entry) { phase in
                switch phase {
                case .ready: controller.gate = .open
                case .checking: controller.gate = .checking
                case .start: controller.gate = .ask
                case .getting: controller.gate = .working
                case .failed: controller.gate = .failed
                }
            }
        }
        controller.restartsDevice = access.restartsDevice
        // Amethyst's files are in the system's own root (jailbreakRoot ""), and it never
        // restarts the screen before access; Dopamine (under /var/jb) can.
        controller.restartsScreen = unsafeBitCast(bridge, to: AccessBridge.self).jailbreakRoot?() != ""
        controller.proceed = { begin(.confirmed) }
        controller.retry = { begin(.retry) }
        let window = companionWindow(UIWindow(frame: UIScreen.main.bounds), controller)
        AccessWindow.show(window)
        self.window = window
        UIApplication.shared.isIdleTimerDisabled = true
        begin(.launch)
    }
}
