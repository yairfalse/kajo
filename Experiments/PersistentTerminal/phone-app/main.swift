// Kajo's phone app, first slice (docs/salomoniko.md, step 4): the Mac app's self-test
// (../client-app/SelfTest.swift) in an iPhone app, painting with the same painter
// (../client-app/Screen.swift) into a UIView. Shipped nowhere yet.
//
// Launched with the self-test's arguments (in the simulator: `xcrun simctl launch
// --console … app.kajo.phone --self-test HANDLE TEXT --ssh …`), it runs the self-test on
// a thread of its own, prints its report to standard error and exits with its code.
// Launched without them, it shows an empty Kajo Ink screen saying so. It reaches a host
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
        model = ScreenModel(font: font, scale: scale)
        super.init(frame: frame)
        isOpaque = true
        model.changed = { [weak self] in
            DispatchQueue.main.async { self?.setNeedsDisplay() }
        }
    }

    required init?(coder: NSCoder) { nil }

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

@objc(KajoSceneDelegate)
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(
        _ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions
    ) {
        guard let scene = scene as? UIWindowScene else { return }
        let ground = Theme().ground
        let root = UIViewController()
        root.view.backgroundColor = UIColor(cgColor: ground.cg)
        let label = UILabel()
        label.text = "Kajo · phone view\nself-test only: launch with --self-test"
        label.numberOfLines = 0
        label.font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)
        label.textColor = UIColor(cgColor: Theme().text.cg)
        label.translatesAutoresizingMaskIntoConstraints = false
        root.view.addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: root.view.layoutMarginsGuide.leadingAnchor),
            label.topAnchor.constraint(equalTo: root.view.safeAreaLayoutGuide.topAnchor, constant: 12),
        ])
        let window = UIWindow(windowScene: scene)
        window.rootViewController = root
        window.makeKeyAndVisible()
        self.window = window
    }
}

@objc(KajoAppDelegate)
final class AppDelegate: UIResponder, UIApplicationDelegate {
    /// Every view the self-test made, kept here so none is freed off the main thread.
    var views: [TerminalView] = []

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        let arguments = CommandLine.arguments
        if arguments.dropFirst().first == "--self-test" {
            let font = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular) as CTFont
            Thread.detachNewThread {
                let code = runSelfTest(arguments, name: "KajoPhone", font: font) {
                    DispatchQueue.main.sync {
                        MainActor.assumeIsolated {
                            let view = TerminalView(
                                frame: CGRect(x: 0, y: 0, width: 800, height: 420), font: font, scale: 2)
                            self.views.append(view)
                            return view
                        }
                    }
                }
                exit(code)
            }
        }
        return true
    }
}

UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, "KajoAppDelegate")
