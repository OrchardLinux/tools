// The companion app's screens: read-only status on the iPad while the installer
// on the computer splits the storage (designs 2.7, 2.7b, 2.8 and 2.9), read from
// the helper's status file. Inside the Dopamine app (EmbeddedApp.swift) the
// Storage access page stands before them. UIKit, for iOS 12 and later.
import UIKit

/// The status file of the helper the overlay starts (AppDelegate.swift).
private let statusPath = "/var/run/orchard-companion/status.json"
#if targetEnvironment(simulator)
// The simulator reads a status file the developer writes, to check the screens.
private let readPath = ProcessInfo.processInfo.environment["ORCHARD_COMPANION_STATUS"] ?? statusPath
#else
private let readPath = statusPath
#endif

struct Status: Decodable, Equatable {
    var host: Bool
    var phase: String
    var started: Double?
    var message: String?
    /// The system the installer installs (from the overlay).
    var system: String?
}

private extension UIColor {
    convenience init(_ hex: UInt32, _ alpha: CGFloat = 1) {
        self.init(red: CGFloat((hex >> 16) & 0xff) / 255, green: CGFloat((hex >> 8) & 0xff) / 255,
                  blue: CGFloat(hex & 0xff) / 255, alpha: alpha)
    }
    static let background = UIColor(0x1a1b26)
    static let title = UIColor(0xe6e9fa)
    static let body = UIColor(0x737aa2)
    static let faint = UIColor(0x565f89)
    static let rule = UIColor(0xc0caf5)
    static let accent = UIColor(0x7aa2f7)
    static let ok = UIColor(0x9ece6a)
    static let amber = UIColor(0xe0af68)
    static let red = UIColor(0xf7768e)
}

private func sans(_ size: CGFloat, semibold: Bool = false) -> UIFont {
    UIFont(name: semibold ? "SourceSans3-Semibold" : "SourceSans3-Regular", size: size) ?? .systemFont(ofSize: size, weight: semibold ? .semibold : .regular)
}
private func mono(_ size: CGFloat) -> UIFont {
    UIFont(name: "JetBrainsMono-Regular", size: size) ?? .monospacedDigitSystemFont(ofSize: size, weight: .regular)
}

private func label(_ text: String, _ font: UIFont, _ color: UIColor, lineSpacing: CGFloat = 0, kern: CGFloat = 0, center: Bool = false) -> UILabel {
    let l = UILabel()
    let style = NSMutableParagraphStyle()
    style.lineSpacing = lineSpacing
    style.alignment = center ? .center : .natural
    l.attributedText = NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: color, .paragraphStyle: style, .kern: kern])
    l.numberOfLines = 0
    return l
}

private func fixed(_ view: UIView, _ width: CGFloat, _ height: CGFloat) -> UIView {
    view.translatesAutoresizingMaskIntoConstraints = false
    view.widthAnchor.constraint(equalToConstant: width).isActive = true
    view.heightAnchor.constraint(equalToConstant: height).isActive = true
    return view
}

/// A Lucide icon exported from the design at 3x, centred in its box.
private func icon(_ name: String, _ box: CGFloat) -> UIView {
    let view = UIImageView()
    view.contentMode = .center
    if let path = Bundle.main.path(forResource: name + "@3x", ofType: "png", inDirectory: "Icons"),
       let image = UIImage(contentsOfFile: path), let cg = image.cgImage {
        view.image = UIImage(cgImage: cg, scale: 3, orientation: .up)
    }
    return fixed(view, box, box)
}

/// The square badge above each screen's title, edged in its own colour.
private func badge(_ tint: UIColor, _ alpha: CGFloat, _ content: UIView) -> UIView {
    let box = UIView()
    box.backgroundColor = tint.withAlphaComponent(alpha)
    box.layer.borderColor = tint.withAlphaComponent(0.35).cgColor
    box.layer.borderWidth = 1
    content.translatesAutoresizingMaskIntoConstraints = false
    box.addSubview(content)
    content.centerXAnchor.constraint(equalTo: box.centerXAnchor).isActive = true
    content.centerYAnchor.constraint(equalTo: box.centerYAnchor).isActive = true
    return fixed(box, 88, 88)
}

/// Eight fading spokes, turning one step at a time (2.8's activity indicator).
private final class Spinner: UIView {
    private var spokes: [CALayer] = []
    private var timer: Timer?
    private var step = 0

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 40, height: 40))
        for i in 0..<8 {
            let spoke = CALayer()
            spoke.bounds = CGRect(x: 0, y: 0, width: 3.5, height: 11)
            spoke.cornerRadius = 1.75
            spoke.backgroundColor = UIColor(0xa9b1d6).cgColor
            spoke.position = CGPoint(x: 20, y: 20)
            spoke.anchorPoint = CGPoint(x: 0.5, y: 0.5 + 13 / 11)
            spoke.setAffineTransform(CGAffineTransform(rotationAngle: CGFloat(i) * .pi / 4))
            layer.addSublayer(spoke)
            spokes.append(spoke)
        }
        tick()
        timer = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { [weak self] _ in self?.tick() }
    }
    required init?(coder: NSCoder) { nil }
    deinit { timer?.invalidate() }

    private func tick() {
        step = (step + 1) % 8
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (i, spoke) in spokes.enumerated() { spoke.opacity = Float(1 - Double((i - step + 8) % 8) * 0.11) }
        CATransaction.commit()
    }
}

private func heading(_ title: String, _ text: String) -> UIView {
    let stack = UIStackView(arrangedSubviews: [
        label(title, sans(30, semibold: true), .title, kern: -0.3, center: true),
        label(text, sans(17), .body, lineSpacing: 8.5, center: true),
    ])
    stack.axis = .vertical
    stack.alignment = .center
    stack.spacing = 12
    stack.translatesAutoresizingMaskIntoConstraints = false
    stack.widthAnchor.constraint(lessThanOrEqualToConstant: 500).isActive = true
    return stack
}

private func framed(_ content: UIView, _ background: UIColor, _ border: UIColor, vertical: CGFloat, horizontal: CGFloat) -> UIView {
    let box = UIView()
    box.backgroundColor = background
    box.layer.borderColor = border.cgColor
    box.layer.borderWidth = 1
    content.translatesAutoresizingMaskIntoConstraints = false
    box.addSubview(content)
    NSLayoutConstraint.activate([
        content.topAnchor.constraint(equalTo: box.topAnchor, constant: vertical),
        content.bottomAnchor.constraint(equalTo: box.bottomAnchor, constant: -vertical),
        content.leadingAnchor.constraint(equalTo: box.leadingAnchor, constant: horizontal),
        content.trailingAnchor.constraint(equalTo: box.trailingAnchor, constant: -horizontal),
    ])
    return box
}

private func row(_ views: [UIView], spacing: CGFloat) -> UIStackView {
    let stack = UIStackView(arrangedSubviews: views)
    stack.axis = .horizontal
    stack.alignment = .center
    stack.spacing = spacing
    return stack
}

/// The note under 2.7 and 2.7b.
private func keepNote() -> UIView {
    framed(row([icon("plug", 16), label("Keep this app open and the cable connected.", sans(15), .body)], spacing: 10),
           UIColor(0x1d1f2b), UIColor(0x292e42), vertical: 10, horizontal: 16)
}

private func column(_ views: [UIView]) -> UIStackView {
    let stack = UIStackView(arrangedSubviews: views)
    stack.axis = .vertical
    stack.alignment = .center
    stack.spacing = 28
    return stack
}

/// 2.7b: the computer hasn't connected yet.
private func waiting() -> UIView {
    column([badge(.accent, 0.08, fixed(Spinner(), 40, 40)),
            heading("Waiting for your computer", "Orchard Installer continues once it reaches this iPad."),
            keepNote()])
}

/// 2.7: the computer is connected and the split hasn't started.
private func before(system: String) -> UIView {
    column([badge(.accent, 0.12, icon("laptop", 38)),
            heading("Continue on your computer", "Your iPad is connected to Orchard Installer. Choose how much space \(system) gets there."),
            keepNote()])
}

/// 2.8: splitting; `minutes` is the label the controller keeps current.
private func splitting(minutes: UILabel) -> UIView {
    let rule = { (name: String, text: String) in row([icon(name, 18), label(text, sans(16, semibold: true), .rule)], spacing: 14) }
    let rules = UIStackView(arrangedSubviews: [
        rule("plug-zap", "Keep the cable connected"),
        rule("power-off", "Don't restart or turn off your iPad"),
        rule("app-window", "Keep this app open"),
        label("Your iPad may freeze or look idle for a while. That's normal, and it doesn't mean anything went wrong.", sans(14), .body, lineSpacing: 7),
    ])
    rules.axis = .vertical
    rules.alignment = .leading
    rules.spacing = 16
    let box = framed(rules, UIColor.amber.withAlphaComponent(0.05), UIColor.amber.withAlphaComponent(0.32), vertical: 24, horizontal: 24)
    box.translatesAutoresizingMaskIntoConstraints = false
    // 500 wide where the screen has the room.
    let width = box.widthAnchor.constraint(equalToConstant: 500)
    width.priority = .defaultHigh
    width.isActive = true
    return column([badge(.accent, 0.08, fixed(Spinner(), 40, 40)),
                   heading("Splitting the storage", "This can take around 30 minutes. Your computer shows how it's going."),
                   minutes, box])
}

/// 2.9: done.
private func done() -> UIView {
    column([badge(.ok, 0.12, icon("check", 38)),
            heading("Done on your iPad", "The storage is split. Continue on your computer.")])
}

/// A button that runs `action`.
private final class ActionButton: UIButton {
    private let action: () -> Void

    init(_ title: String, action: @escaping () -> Void) {
        self.action = action
        super.init(frame: .zero)
        backgroundColor = .accent
        setAttributedTitle(NSAttributedString(string: title, attributes: [.font: sans(16, semibold: true), .foregroundColor: UIColor.background]), for: .normal)
        contentEdgeInsets = UIEdgeInsets(top: 12, left: 28, bottom: 12, right: 28)
        addTarget(self, action: #selector(tapped), for: .touchUpInside)
    }
    required init?(coder: NSCoder) { nil }

    @objc private func tapped() { action() }
}

/// The width of the Storage access page's steps and notice (9.1): 500, or what a
/// narrower screen leaves.
private func wide(_ view: UIView) {
    view.widthAnchor.constraint(lessThanOrEqualToConstant: 500).isActive = true
    let wanted = view.widthAnchor.constraint(equalToConstant: 500)
    wanted.priority = .defaultHigh
    wanted.isActive = true
}

/// Some devices restart their screen once before access; nothing can open the app again
/// then, and what that restart was for holds only about 20 seconds. In Amethyst (iOS 12
/// and 13) the first run restarts the whole device instead, and the app is opened again
/// by hand (`restartsDevice`, resize-apfs's same notice).
private func reopenNotice(_ restartsDevice: Bool) -> UIView {
    let line = restartsDevice ? "Your \(UIDevice.current.model) restarts once. Open Orchard Installer again when it’s back."
                              : "If Orchard Installer doesn’t open again by itself, reopen it within 20 seconds."
    let text = label(line, sans(16, semibold: true), .rule, lineSpacing: 4)
    text.numberOfLines = 0
    let content = row([icon("timer", 18), text], spacing: 14)
    let box = framed(content, UIColor.amber.withAlphaComponent(0.05), UIColor.amber.withAlphaComponent(0.32), vertical: 18, horizontal: 24)
    box.translatesAutoresizingMaskIntoConstraints = false
    wide(box)
    return box
}

/// Storage access (the app inside Dopamine, 9.1 and 9.2): with Continue, then with the
/// spinner while access is obtained.
private func storageAccess(working: Bool, restartsDevice: Bool, proceed: @escaping () -> Void) -> UIView {
    let steps = UIStackView(arrangedSubviews: ["The screen restarts and open apps close", "Unlock the device when it is back",
                                               "Orchard Installer opens again by itself"].map {
        row([icon("arrow-right", 18), label($0, sans(16), .rule)], spacing: 14)
    })
    steps.axis = .vertical
    steps.alignment = .leading
    steps.spacing = 12
    steps.translatesAutoresizingMaskIntoConstraints = false
    wide(steps)
    var views = [working ? badge(.accent, 0.08, fixed(Spinner(), 40, 40)) : badge(.accent, 0.12, icon("hard-drive", 38)),
                 heading("Storage access", "Orchard Installer needs access to your device’s storage. This takes about a minute."),
                 steps, reopenNotice(restartsDevice)]
    if !working { views.append(ActionButton("Continue", action: proceed)) }
    return column(views)
}

/// 9.3.
private func accessFailed(restartsDevice: Bool, retry: @escaping () -> Void) -> UIView {
    column([badge(.red, 0.12, icon("x", 38)),
            heading("Couldn’t get storage access", "Your storage was not changed."),
            reopenNotice(restartsDevice), ActionButton("Try again", action: retry)])
}

/// Shows the screen for the helper's status, read every second. Inside the Dopamine app
/// the Storage access page shows instead until access is there.
final class StatusController: UIViewController {
    /// Where storage access stands. `.open`: nothing stands before the status screens.
    /// `.checking`: access is there and the helper is being put in place.
    enum Gate { case open, checking, ask, working, failed }
    var gate: Gate {
        didSet {
            guard isViewLoaded, gate != oldValue else { return }
            render()
            refresh()
        }
    }
    /// The device restarts once while access is obtained (Amethyst's first run).
    var restartsDevice = false
    /// Continue and Try again on the Storage access page.
    var proceed: () -> Void = {}
    var retry: () -> Void = {}

    /// The status file's contents. Called off the main thread and only while the gate is open.
    private let read: () -> Data?
    private let reading = DispatchQueue(label: "org.orchardlinux.companion.status")
    private var status: Status?
    private var shown: String?
    private let content = UIView()
    private let minutes = label("", mono(14), .faint)
    private var timer: Timer?

    init(gate: Gate = .open, read: @escaping () -> Data? = { FileManager.default.contents(atPath: readPath) }) {
        self.gate = gate
        self.read = read
        super.init(nibName: nil, bundle: nil)
    }
    required init?(coder: NSCoder) { nil }

    override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .background
        let footer = label("Orchard Installer", mono(12), .faint, center: true)
        // A phone's screen has no room for the iPad's margin.
        let margin: CGFloat = min(UIScreen.main.bounds.width, UIScreen.main.bounds.height) < 600 ? 24 : 72
        for v in [content, footer] { v.translatesAutoresizingMaskIntoConstraints = false; view.addSubview(v) }
        NSLayoutConstraint.activate([
            content.topAnchor.constraint(equalTo: view.topAnchor),
            content.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: margin),
            content.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -margin),
            content.bottomAnchor.constraint(equalTo: footer.topAnchor),
            footer.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            footer.heightAnchor.constraint(equalToConstant: 72),
            footer.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
        render()
        refresh()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            self?.refresh()
            self?.updateMinutes()
        }
    }

    /// Reads the status and shows its screen when it changed.
    private func refresh() {
        guard gate == .open else { return }
        reading.async { [weak self, read] in
            guard let value = read().flatMap({ try? JSONDecoder().decode(Status.self, from: $0) }) else { return }
            DispatchQueue.main.async {
                guard let self = self, value != self.status else { return }
                self.status = value
                self.render()
            }
        }
    }

    private func updateMinutes() {
        let elapsed = status?.started.map { max(0, Int(Date().timeIntervalSince1970 - $0) / 60) } ?? 0
        minutes.attributedText = NSAttributedString(string: "\(elapsed) min so far", attributes: [.font: mono(14), .foregroundColor: UIColor.faint])
    }

    private func render() {
        let screen: String
        switch (gate, status?.phase, status?.host) {
        case (.ask, _, _): screen = "access"
        case (.working, _, _): screen = "access-working"
        case (.failed, _, _): screen = "access-failed"
        case (.checking, _, _): screen = "waiting"
        case (.open, "splitting"?, _): screen = "splitting"
        case (.open, "done"?, _): screen = "done"
        // A stopped split is not a dead end here: the computer shows why and
        // lets the user choose again, so this shows 2.7/2.7b.
        case (.open, "idle"?, true?), (.open, "failed"?, true?): screen = "before"
        default: screen = "waiting"
        }
        guard screen != shown else { return }
        shown = screen
        content.subviews.forEach { $0.removeFromSuperview() }
        let view: UIView
        switch screen {
        case "access": view = storageAccess(working: false, restartsDevice: restartsDevice) { [weak self] in self?.proceed() }
        case "access-working": view = storageAccess(working: true, restartsDevice: restartsDevice) {}
        case "access-failed": view = accessFailed(restartsDevice: restartsDevice) { [weak self] in self?.retry() }
        case "splitting": updateMinutes(); view = splitting(minutes: minutes)
        case "done": view = done()
        case "before": view = before(system: status?.system ?? "the system")
        default: view = waiting()
        }
        view.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(view)
        NSLayoutConstraint.activate([
            view.centerXAnchor.constraint(equalTo: content.centerXAnchor),
            view.centerYAnchor.constraint(equalTo: content.centerYAnchor),
            view.leadingAnchor.constraint(greaterThanOrEqualTo: content.leadingAnchor),
            view.trailingAnchor.constraint(lessThanOrEqualTo: content.trailingAnchor),
        ])
    }
}

/// The companion's window around `controller`.
func companionWindow(_ window: UIWindow, _ controller: StatusController) -> UIWindow {
    if #available(iOS 13, *) { window.overrideUserInterfaceStyle = .dark }
    window.backgroundColor = .background
    window.rootViewController = controller
    return window
}
