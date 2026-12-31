// Kajo's phone app, first slice (docs/salomoniko.md, step 4): the Mac app's self-test
// (../client-app/SelfTest.swift) in an iPhone app, painting with the same painter
// (../client-app/Screen.swift) into a UIView. Shipped nowhere yet.
//
// Launched with the self-test's arguments (in the simulator: `xcrun simctl launch
// --console … app.kajo.phone --self-test HANDLE TEXT --ssh …`), it runs the self-test on
// a thread of its own, prints its report to standard error and exits with its code.
// Launched without them, it shows the machines this phone knows (Home.swift). It reaches a host
// over SSH in its own process (`--ssh`): an iPhone app can start no program, and without
// `--ssh` the self-test's other route, standard input and output, leads nowhere here.
import KajoClient
import UIKit

/// The native view: the model's latest painted screen, drawn in a UIView.
final class TerminalView: UIView, TerminalDisplay {
    nonisolated let model: ScreenModel
    /// Space around the screen, in points.
    static let margin: CGFloat = 6

    init(frame: CGRect, font: CTFont, scale: CGFloat) {
        // The terminal sits in a well a shade under the ground, as the drawings have it.
        // 160 columns and 60 rows at the finest scale are 12 million pixels.
        model = ScreenModel(
            font: font, scale: scale, theme: Theme(ground: RGB(0x11, 0x10, 0x0F)), most: 16_000_000)
        super.init(frame: frame)
        isOpaque = true
        let refresh = PaintNotice()
        model.changed = { [weak self] in
            guard refresh.schedule() else { return }
            DispatchQueue.main.async {
                refresh.consume()
                self?.fit()
            }
        }
    }

    required init?(coder: NSCoder) { nil }

    /// Where a screen that zooms the view sets its size itself: told the size of each
    /// newly sized screen, with its margin, in points.
    var resized: ((CGSize) -> Void)?
    private var told = CGSize.zero

    /// Takes the size of the last painted screen, with its margin, so the scroll view can
    /// reach every column and row the host has, then redraws.
    func fit() {
        if let (painted, scale) = model.painted {
            // Its own pixels are no finer than what it shows.
            contentScaleFactor = scale
            let size = CGSize(
                width: painted.width + 2 * TerminalView.margin, height: painted.height + 2 * TerminalView.margin)
            if let resized {
                if told != size {
                    told = size
                    resized(size)
                }
            } else if frame.size != size {
                frame.size = size
                (superview as? UIScrollView)?.contentSize = size
            }
        }
        setNeedsDisplay()
    }

    nonisolated var size: CGSize {
        DispatchQueue.main.sync { MainActor.assumeIsolated { bounds.size } }
    }

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        model.draw(in: ctx, bounds: bounds, margin: TerminalView.margin)
    }

    /// Draws the view off screen, on the main thread, at the model's scale.
    nonisolated func render() -> Int {
        DispatchQueue.main.sync {
            MainActor.assumeIsolated {
                let format = UIGraphicsImageRendererFormat()
                format.scale = model.painter.scale
                format.opaque = true
                let image = UIGraphicsImageRenderer(bounds: bounds, format: format).image { _ in
                    draw(bounds)
                }
                return ink(image.cgImage)
            }
        }
    }
}

/// The window's root: a header line, and under it the screen the self-test paints, in a
/// scroll view, since a host's 80 columns are wider than a phone: unchanged host columns,
/// panned, not resized (docs/mobile-companion.md).
@MainActor
final class Root: UIViewController {
    private let scroll = UIScrollView()
    // Keep every test view alive on the main thread.
    private var views: [TerminalView] = []
    private var started = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = UIColor(cgColor: Theme().ground.cg)
        let label = UILabel()
        label.text = "Kajo · phone view · self-test"
        label.font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        label.textColor = UIColor(cgColor: Theme().text.cg)
        label.translatesAutoresizingMaskIntoConstraints = false
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.indicatorStyle = .white
        view.addSubview(label)
        view.addSubview(scroll)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            label.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 12),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: label.bottomAnchor, constant: 12),
            scroll.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor),
        ])
    }

    // The test can finish before a cold simulator has presented its window.
    // Only the self-test installs this controller. Never submit twice on reappearance.
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard !started else { return }
        started = true
        let arguments = CommandLine.arguments
        let font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        Thread.detachNewThread {
            let code = runSelfTest(arguments, name: "KajoPhone", font: font as CTFont) {
                DispatchQueue.main.sync {
                    MainActor.assumeIsolated {
                        let view = TerminalView(
                            frame: CGRect(x: 0, y: 0, width: 800, height: 420), font: font as CTFont, scale: 2)
                        self.views.append(view)
                        self.show(view)
                        return view
                    }
                }
            }
            exit(code)
        }
    }

    /// Shows a view of the self-test in the scroll view.
    func show(_ terminal: TerminalView) {
        scroll.subviews.forEach { $0.removeFromSuperview() }
        scroll.addSubview(terminal)
        scroll.contentSize = terminal.frame.size
    }
}

/// Lets the swipe from the edge go back only where there is somewhere to go back to,
/// the screen allows it (not over a draft) and nothing is moving: on the first screen, or in the middle of a push, the gesture
/// can leave the navigation stack unable to push again.
final class PopGate: NSObject, UIGestureRecognizerDelegate {
    weak var navigation: UINavigationController?

    func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        guard let navigation else { return false }
        guard (navigation.topViewController as? Page)?.swipesBack ?? true else { return false }
        return navigation.viewControllers.count > 1 && navigation.transitionCoordinator == nil
    }
}

@objc(KajoSceneDelegate)
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private let popGate = PopGate()

    func scene(
        _ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions
    ) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        window.overrideUserInterfaceStyle = .dark
        window.tintColor = Look.signal
#if targetEnvironment(simulator)
        if CommandLine.arguments.dropFirst().first == "--work-probe" {
            HomeController.probe(in: window, arguments: CommandLine.arguments)
            window.makeKeyAndVisible()
            self.window = window
            return
        }
        if ["--watch-probe", "--stall-probe", "--scroll-probe", "--above-probe"].contains(CommandLine.arguments.dropFirst().first) {
            WatchController.probe(in: window, arguments: CommandLine.arguments)
            window.makeKeyAndVisible()
            self.window = window
            return
        }
#endif
        if CommandLine.arguments.dropFirst().first == "--self-test" {
            window.rootViewController = Root()
        } else {
            let navigation = Stack(rootViewController: HomeController())
            // The screens bring their own index line and way back (Look.swift), so the
            // system's bar, which is glass, is never shown. That would switch the swipe
            // from the edge off; this gate keeps it, off the first screen.
            navigation.setNavigationBarHidden(true, animated: false)
            popGate.navigation = navigation
            navigation.interactivePopGestureRecognizer?.delegate = popGate
            window.rootViewController = navigation
        }
        window.makeKeyAndVisible()
        self.window = window
    }
}

@objc(KajoAppDelegate)
final class AppDelegate: UIResponder, UIApplicationDelegate {}

UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, "KajoAppDelegate")

/// The clock and battery take their colour from the screen on top: dark on Paper,
/// light on Ink.
final class Stack: UINavigationController {
    override var childForStatusBarStyle: UIViewController? { topViewController }
}
