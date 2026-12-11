// The companion as an app of its own, as the overlay brings it: its start.
import UIKit

private func makeWindow(_ window: UIWindow) -> UIWindow {
    #if targetEnvironment(simulator)
    // The simulator shows the Storage access pages too, to check them.
    let gates: [String: StatusController.Gate] = ["ask": .ask, "working": .working, "failed": .failed, "checking": .checking]
    let env = ProcessInfo.processInfo.environment
    let controller = StatusController(gate: env["ORCHARD_COMPANION_GATE"].flatMap { gates[$0] } ?? .open)
    controller.restartsDevice = env["ORCHARD_COMPANION_RESTARTS"] != nil
    controller.restartsScreen = env["ORCHARD_COMPANION_AMETHYST"] == nil
    #else
    let controller = StatusController()
    #endif
    let window = companionWindow(window, controller)
    window.makeKeyAndVisible()
    return window
}

/// iOS 13 and later: the window comes from the scene (current iOS requires it).
@available(iOS 13, tvOS 13, *)
@objc(SceneDelegate)
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        window = makeWindow(UIWindow(windowScene: scene))
    }
}

@UIApplicationMain
final class AppDelegate: UIResponder, UIApplicationDelegate {
    var window: UIWindow?

    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        #if targetEnvironment(simulator)
        if ProcessInfo.processInfo.environment["ORCHARD_LAYOUT_CHECK"] != nil {
            // Dopamine (the screen restarts), Amethyst's first run (the device restarts)
            // and its later run (no restart before access, no notice).
            // The Apple TV has only the overlay's screens: no Dopamine or Amethyst there.
            #if os(tvOS)
            let routes: [(name: String, device: Bool, screen: Bool)] = [("", false, true)]
            let screens = StatusController.overlayScreens
            #else
            let routes: [(name: String, device: Bool, screen: Bool)] = [("", false, true), (" (restarts)", true, false), (" (amethyst)", false, false)]
            let screens = StatusController.screens
            #endif
            LayoutCheck.start { routes.flatMap { route in
                screens.flatMap { screen in
                    LayoutCheck.problems(screen + route.name) { _ in
                        let controller = StatusController(gate: .open) { nil }
                        controller.restartsDevice = route.device
                        controller.restartsScreen = route.screen
                        controller.loadViewIfNeeded()
                        controller.show(screen)
                        return controller
                    }
                }
            }}
            return true
        }
        #endif
        application.isIdleTimerDisabled = true
        // iOS 12 has no scenes: the window is the app's own.
        if #available(iOS 13, tvOS 13, *) {} else { window = makeWindow(UIWindow(frame: UIScreen.main.bounds)) }
        return true
    }
}
