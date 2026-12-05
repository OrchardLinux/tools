// Orchard Installer: installs the system from inside iOS. UIKit, for iOS 12
// and later; the screens are installer-app.pen's frames I0.1 to I3.8.
import UIKit

private func makeWindow(_ window: UIWindow) -> UIWindow {
    if #available(iOS 13, *) { window.overrideUserInterfaceStyle = .dark }
    window.backgroundColor = Theme.background
    let mock = Mock.frame
    if mock != nil, let size = Mock.size { window.frame = CGRect(origin: .zero, size: size) }
    window.rootViewController = RootViewController(mock: mock)
    window.makeKeyAndVisible()
    return window
}

/// iOS 13 and later: the window comes from the scene (current iOS requires it).
@available(iOS 13, *)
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
        // build-simulator.sh --check-layout: every frame at every size (LayoutCheck.swift in companion/App).
        if ProcessInfo.processInfo.environment["ORCHARD_LAYOUT_CHECK"] != nil {
            LayoutCheck.start { Mock.frames.flatMap { frame in
                LayoutCheck.problems(frame) { size in
                    Mock.kindOverride = min(size.width, size.height) >= 600 ? "iPad" : size.width == 320 || size.height == 320 ? "iPod touch" : "iPhone"
                    let controller = RootViewController(mock: frame)
                    controller.loadViewIfNeeded()
                    return controller
                }
            }}
            return true
        }
        #endif
        // iOS 12 has no scenes: the window is the app's own.
        if #available(iOS 13, *) {} else { window = makeWindow(UIWindow(frame: UIScreen.main.bounds)) }
        return true
    }
}
