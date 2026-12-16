// How Kajo's phone screens look (DESIGN.md's colours): the app is a terminal. Ink
// ground, Paper type, and one face, the system's mono, for every word. A path on top
// says where you are, as a prompt does; lists are lines with a gutter; labels are
// comments; actions are keys; the one action of a screen is a Sun block; the cursor is
// Signal's block and it blinks; a status line closes every screen, as tmux and vim
// close theirs. No cards, glass, gradients or icons.
//
// Nothing here decides anything: these are the parts the screens in Machines.swift are
// made of. Text from a host is shown as text and nothing else.
import UIKit

enum Look {
    static let ground = UIColor(cgColor: Theme().ground.cg)
    static let text = UIColor(cgColor: Theme().text.cg)
    static let signal = UIColor(cgColor: Theme().cursor.cg)
    static let quiet = UIColor(cgColor: RGB(0xA4, 0x9E, 0x91).cg)
    static let sun = UIColor(cgColor: RGB(0xF4, 0xC3, 0x00).cg)
    static let onSun = UIColor(cgColor: RGB(0x17, 0x17, 0x17).cg)
    static let faint = UIColor(cgColor: RGB(0x3B, 0x38, 0x33).cg)
    static let bar = UIColor(cgColor: RGB(0x24, 0x22, 0x1F).cg)
    /// What a field or a key sits on, and what a touched line turns to.
    static let surface = UIColor(cgColor: RGB(0x22, 0x20, 0x1D).cg)
    static let raised = UIColor(cgColor: RGB(0x2E, 0x2B, 0x27).cg)
    /// A hairline: Paper, barely there.
    static let hair = text.withAlphaComponent(0.11)
    /// Space between a screen's edge and its words.
    static let margin: CGFloat = 16
    /// The terminal's own font: never scaled, so a host's columns keep their width.
    static let terminal = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)

    /// Mono for everything a machine says and every label; follows the person's text size.
    static func mono(_ size: CGFloat, _ weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(
            for: .monospacedSystemFont(ofSize: size, weight: weight), maximumPointSize: size * 1.5)
    }

    static func label(_ text: String, font: UIFont = mono(15), color: UIColor = Look.text) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = font
        label.textColor = color
        label.numberOfLines = 0
        return label
    }

    /// A comment, as a shell writes one: a quiet label over what follows.
    static func comment(_ text: String, color: UIColor = Look.quiet) -> NSAttributedString {
        NSAttributedString(
            string: "# \(text.lowercased())", attributes: [.font: mono(12), .foregroundColor: color])
    }

    /// Lines one under another, with nothing between them: a terminal's list.
    static func group(_ parts: [UIView]) -> UIView {
        let stack = UIStackView(arrangedSubviews: parts)
        stack.axis = .vertical
        return stack
    }

    static func rule(_ color: UIColor = Look.hair) -> UIView {
        let rule = UIView()
        rule.backgroundColor = color
        rule.heightAnchor.constraint(equalToConstant: 1).isActive = true
        return rule
    }

    /// Signal's block: always put beside the words it marks.
    static func block() -> UIView {
        let block = UIView()
        block.backgroundColor = signal
        block.widthAnchor.constraint(equalToConstant: 7).isActive = true
        block.heightAnchor.constraint(equalToConstant: 12).isActive = true
        block.isAccessibilityElement = false
        return block
    }

    static func time(_ date: Date) -> String {
        let format = DateFormatter()
        format.dateFormat = Calendar.current.isDateInToday(date) ? "HH:mm" : "d MMM HH:mm"
        return format.string(from: date)
    }
}

/// Signal's block where the next character would go. It blinks while it is on screen.
final class Cursor: UIView {
    init(width: CGFloat = 9, height: CGFloat = 18) {
        super.init(frame: .zero)
        backgroundColor = Look.signal
        isAccessibilityElement = false
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: width), heightAnchor.constraint(equalToConstant: height),
        ])
        NotificationCenter.default.addObserver(
            self, selector: #selector(blink), name: UIApplication.didBecomeActiveNotification, object: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        blink()
    }

    @objc private func blink() {
        layer.removeAnimation(forKey: "blink")
        guard window != nil, !UIAccessibility.isReduceMotionEnabled else { return }
        let blink = CAKeyframeAnimation(keyPath: "opacity")
        (blink.values, blink.keyTimes, blink.calculationMode) = ([1, 1, 0, 0], [0, 0.55, 0.55, 1], .discrete)
        (blink.duration, blink.repeatCount) = (1.1, .infinity)
        layer.add(blink, forKey: "blink")
    }
}

/// A comment over what follows it: quiet words on the left, a quieter word on the
/// right; a Signal block may stand before the words.
final class Line: UIView {
    private let block = Look.block()
    private let left = UILabel()
    private let right = UILabel()

    init() {
        super.init(frame: .zero)
        left.numberOfLines = 0
        right.setContentCompressionResistancePriority(.required, for: .horizontal)
        right.setContentHuggingPriority(.required, for: .horizontal)
        right.textAlignment = .right
        let words = UIStackView(arrangedSubviews: [block, left, right])
        words.axis = .horizontal
        words.alignment = .firstBaseline
        words.spacing = 8
        words.translatesAutoresizingMaskIntoConstraints = false
        addSubview(words)
        NSLayoutConstraint.activate([
            words.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            words.bottomAnchor.constraint(equalTo: bottomAnchor),
            words.leadingAnchor.constraint(equalTo: leadingAnchor),
            words.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
        block.isHidden = true
    }

    required init?(coder: NSCoder) { nil }

    func set(_ words: String, right: String = "", attention: Bool = false) {
        left.attributedText = Look.comment(words)
        left.accessibilityLabel = words
        left.accessibilityTraits = .header
        self.right.attributedText = NSAttributedString(
            string: right, attributes: [.font: Look.mono(12), .foregroundColor: Look.quiet])
        self.right.accessibilityLabel = right
        self.right.isHidden = right.isEmpty
        block.isHidden = !attention
    }
}

/// Quiet words, with a rule down their left side when they are a note about the thing
/// above them.
final class Note: UIView {
    private let label = UILabel()
    private let edge = UIView()

    var text: String {
        get { label.text ?? "" }
        set { label.text = newValue }
    }

    /// `anywhere` breaks a line at any character, for what a machine wrote: a key, a
    /// fingerprint, a terminal's row.
    init(
        _ text: String = "", edge: UIColor? = nil, font: UIFont = Look.mono(13), color: UIColor = Look.quiet,
        anywhere: Bool = false
    ) {
        super.init(frame: .zero)
        label.text = text
        label.font = font
        label.textColor = color
        label.numberOfLines = 0
        label.lineBreakMode = anywhere ? .byCharWrapping : .byWordWrapping
        self.edge.backgroundColor = edge
        for part in [self.edge, label] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        NSLayoutConstraint.activate([
            self.edge.leadingAnchor.constraint(equalTo: leadingAnchor),
            self.edge.topAnchor.constraint(equalTo: topAnchor),
            self.edge.bottomAnchor.constraint(equalTo: bottomAnchor),
            self.edge.widthAnchor.constraint(equalToConstant: 2),
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: edge == nil ? 0 : 12),
            label.trailingAnchor.constraint(equalTo: trailingAnchor),
            label.topAnchor.constraint(equalTo: topAnchor), label.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { nil }
}

/// Something to tap, drawn by Kajo as a terminal would: a block or a key. It gives a
/// little under the finger.
final class Press: UIControl {
    enum Kind {
        /// The one action of a screen: a Sun block, a mark at its right.
        case sun
        /// The same, in a row with others: centred.
        case go
        /// Any other action: a key with a hairline around it.
        case outline
        /// A key of the key row.
        case key
        /// A command line to tap: a prompt, quiet words and the cursor.
        case prompt
        /// A mark alone: something small beside the path.
        case round
    }

    private let label = UILabel()
    private let mark = UILabel()
    private let kind: Kind

    var text: String {
        didSet { show() }
    }

    /// What VoiceOver says, where the words shown are not enough.
    var said: String? {
        didSet { show() }
    }

    /// The mark beside the words: one or two characters, as a terminal has them.
    var glyph: String? {
        didSet { show() }
    }

    init(_ text: String, _ kind: Kind, glyph: String? = nil) {
        (self.text, self.kind) = (text, kind)
        self.glyph = glyph ?? (kind == .sun ? "⏎" : kind == .prompt ? "❯" : nil)
        super.init(frame: .zero)
        isAccessibilityElement = true
        accessibilityTraits = .button
        let onSun = kind == .sun || kind == .go
        backgroundColor = onSun ? Look.sun : kind == .key || kind == .prompt ? Look.surface : .clear
        layer.cornerRadius = 6
        layer.cornerCurve = .continuous
        if kind == .outline || kind == .key || kind == .prompt {
            layer.borderWidth = 1
            layer.borderColor = Look.hair.cgColor
        }
        mark.setContentHuggingPriority(.required, for: .horizontal)
        mark.setContentCompressionResistancePriority(.required, for: .horizontal)
        mark.isAccessibilityElement = false
        label.isHidden = kind == .round
        var parts: [UIView] = kind == .sun ? [label] : [mark, label]
        if kind == .prompt { parts.insert(Cursor(width: 8, height: 17), at: 1) }
        let content = UIStackView(arrangedSubviews: parts)
        content.axis = .horizontal
        content.alignment = .center
        content.spacing = kind == .prompt ? 9 : 7
        content.isUserInteractionEnabled = false
        content.translatesAutoresizingMaskIntoConstraints = false
        addSubview(content)
        var height: CGFloat = 46
        switch kind {
        case .sun:
            height = 50
            mark.translatesAutoresizingMaskIntoConstraints = false
            addSubview(mark)
            NSLayoutConstraint.activate([
                content.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
                mark.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
                mark.centerYAnchor.constraint(equalTo: centerYAnchor),
                content.trailingAnchor.constraint(lessThanOrEqualTo: mark.leadingAnchor, constant: -8),
            ])
        case .prompt:
            height = 50
            NSLayoutConstraint.activate([
                content.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
                content.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -12),
            ])
        case .round:
            height = 40
            NSLayoutConstraint.activate([
                widthAnchor.constraint(greaterThanOrEqualToConstant: 40),
                content.centerXAnchor.constraint(equalTo: centerXAnchor),
            ])
        case .outline, .key, .go:
            height = kind == .key ? 40 : 46
            NSLayoutConstraint.activate([
                content.centerXAnchor.constraint(equalTo: centerXAnchor),
                content.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 4),
            ])
        }
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.7
        // As tall as its kind, taller only for larger text: never stretched to fill.
        let exact = heightAnchor.constraint(equalToConstant: height)
        exact.priority = .defaultHigh
        NSLayoutConstraint.activate([
            content.centerYAnchor.constraint(equalTo: centerYAnchor),
            content.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 6),
            heightAnchor.constraint(greaterThanOrEqualToConstant: height), exact,
        ])
        addTarget(self, action: #selector(touched), for: .touchDown)
        show()
    }

    required init?(coder: NSCoder) { nil }

    private func show() {
        accessibilityLabel = said ?? text
        // Keys keep their capitals (Tab, Esc); words are written as a shell writes them.
        label.text = kind == .key ? text : text.lowercased()
        mark.text = glyph
        mark.isHidden = glyph == nil
        let onSun = kind == .sun || kind == .go
        switch kind {
        case .sun, .go: (label.font, label.textColor) = (Look.mono(15, .bold), Look.onSun)
        case .outline, .round: (label.font, label.textColor) = (Look.mono(14, .medium), Look.text)
        case .key: (label.font, label.textColor) = (Look.mono(14, .medium), Look.text)
        case .prompt: (label.font, label.textColor) = (Look.mono(15), Look.quiet)
        }
        mark.font = Look.mono(kind == .round ? 20 : 15, .bold)
        mark.textColor = onSun ? Look.onSun : kind == .prompt ? Look.sun : kind == .round ? Look.text : Look.quiet
    }

    /// A tap is felt as well as seen. Nothing depends on it.
    @objc private func touched() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred(intensity: 0.7)
    }

    private func dim() {
        accessibilityTraits = isEnabled ? .button : [.button, .notEnabled]
        let down = isHighlighted && isEnabled
        UIView.animate(
            withDuration: down ? 0.06 : 0.25, delay: 0, usingSpringWithDamping: 0.7, initialSpringVelocity: 0,
            options: [.allowUserInteraction, .beginFromCurrentState]
        ) {
            self.alpha = !self.isEnabled ? 0.35 : down ? 0.75 : 1
            self.transform = down ? CGAffineTransform(scaleX: 0.97, y: 0.97) : .identity
        }
    }

    override var isHighlighted: Bool {
        didSet { dim() }
    }

    override var isEnabled: Bool {
        didSet { dim() }
    }
}

/// A line of a list: a gutter, a name, a quieter word under it and a mark at the
/// right. Under the finger the line lights and the gutter shows the prompt, as the
/// chosen line of a terminal's list does.
final class Row: UIControl {
    private let gutter = Look.label("❯", font: Look.mono(15, .bold), color: Look.sun)

    init(_ name: String, under: String, mark: String? = "›") {
        super.init(frame: .zero)
        gutter.alpha = 0
        gutter.isAccessibilityElement = false
        gutter.setContentHuggingPriority(.required, for: .horizontal)
        gutter.setContentCompressionResistancePriority(.required, for: .horizontal)
        let title = Look.label(name, font: Look.mono(16, .medium))
        title.lineBreakMode = .byCharWrapping
        let detail = Look.label(under, font: Look.mono(12), color: Look.quiet)
        detail.lineBreakMode = .byCharWrapping
        detail.isHidden = under.isEmpty
        let words = UIStackView(arrangedSubviews: [title, detail])
        words.axis = .vertical
        words.spacing = 2
        var parts: [UIView] = [gutter, words]
        if let mark {
            let end = Look.label(mark, font: Look.mono(16), color: Look.quiet)
            end.isAccessibilityElement = false
            end.setContentHuggingPriority(.required, for: .horizontal)
            end.setContentCompressionResistancePriority(.required, for: .horizontal)
            parts.append(end)
        }
        let row = UIStackView(arrangedSubviews: parts)
        row.axis = .horizontal
        row.alignment = .firstBaseline
        row.spacing = 8
        row.isUserInteractionEnabled = false
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Look.margin),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -Look.margin),
            row.topAnchor.constraint(equalTo: topAnchor, constant: 9),
            row.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -9),
            heightAnchor.constraint(greaterThanOrEqualToConstant: 52),
        ])
        isAccessibilityElement = true
        accessibilityTraits = .button
        accessibilityLabel = under.isEmpty ? name : "\(name), \(under)"
    }

    required init?(coder: NSCoder) { nil }

    override var isHighlighted: Bool {
        didSet {
            if isHighlighted { UISelectionFeedbackGenerator().selectionChanged() }
            UIView.animate(withDuration: isHighlighted ? 0.04 : 0.3) {
                self.backgroundColor = self.isHighlighted ? Look.raised : .clear
                self.gutter.alpha = self.isHighlighted ? 1 : 0
            }
        }
    }
}

/// The line at the bottom of every screen, as an editor has one: where you are in a
/// block of Paper, then what is true now.
final class StatusLine: UIView {
    private let mode = UILabel()
    private let block = Look.block()
    private let rest = UILabel()

    init() {
        super.init(frame: .zero)
        backgroundColor = Look.bar
        let plate = UIView()
        plate.backgroundColor = Look.text
        rest.lineBreakMode = .byTruncatingTail
        rest.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        for part in [plate, mode, block, rest] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(greaterThanOrEqualToConstant: 28),
            plate.leadingAnchor.constraint(equalTo: leadingAnchor), plate.topAnchor.constraint(equalTo: topAnchor),
            plate.bottomAnchor.constraint(equalTo: bottomAnchor),
            mode.leadingAnchor.constraint(equalTo: plate.leadingAnchor, constant: Look.margin),
            mode.trailingAnchor.constraint(equalTo: plate.trailingAnchor, constant: -10),
            mode.topAnchor.constraint(equalTo: topAnchor, constant: 7),
            mode.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -7),
            block.leadingAnchor.constraint(equalTo: plate.trailingAnchor, constant: 10),
            block.centerYAnchor.constraint(equalTo: centerYAnchor),
            rest.centerYAnchor.constraint(equalTo: centerYAnchor),
            rest.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -Look.margin),
        ])
        beside = rest.leadingAnchor.constraint(equalTo: block.trailingAnchor, constant: 8)
        alone = rest.leadingAnchor.constraint(equalTo: plate.trailingAnchor, constant: 10)
        mode.setContentCompressionResistancePriority(.required, for: .horizontal)
        set("Kajo", "")
    }

    private var beside: NSLayoutConstraint?
    private var alone: NSLayoutConstraint?

    required init?(coder: NSCoder) { nil }

    func set(_ mode: String, _ rest: String, attention: Bool = false) {
        self.mode.attributedText = NSAttributedString(
            string: mode.uppercased(),
            attributes: [.font: Look.mono(11, .bold), .kern: 0.4, .foregroundColor: Look.ground])
        self.rest.attributedText = NSAttributedString(
            string: rest, attributes: [.font: Look.mono(11), .foregroundColor: Look.text])
        block.isHidden = !attention
        alone?.isActive = !attention
        beside?.isActive = attention
        isAccessibilityElement = true
        accessibilityLabel = "\(mode). \(rest)"
    }
}

/// Every screen: on top the path to it, as a prompt has one, which is also the way
/// back; the words in a scroll view; the actions under them; and the status line at
/// the bottom, above the keyboard when it is up.
class Page: UIViewController {
    let bar = StatusLine()
    let scroll = UIScrollView()
    private let body = UIStackView()
    private let foot = UIStackView()
    private let way = UIControl()
    private let path = UILabel()
    private let side = UIStackView()

    /// What a later screen's way back calls this one.
    var name: String { "Kajo" }

    /// This screen's part of the path on top.
    var crumb: String { name.lowercased() }

    /// Whether the swipe from the edge leaves this screen now (main.swift asks).
    var swipesBack: Bool { true }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Look.ground
        scroll.keyboardDismissMode = .interactive
        scroll.indicatorStyle = .white
        scroll.alwaysBounceVertical = true
        body.axis = .vertical
        body.spacing = 10
        foot.axis = .vertical
        foot.spacing = 8
        way.addTarget(self, action: #selector(wayBack), for: .touchUpInside)
        way.addTarget(self, action: #selector(wayTouched), for: [.touchDown, .touchUpInside, .touchUpOutside, .touchCancel])
        way.isAccessibilityElement = true
        way.accessibilityTraits = .header
        path.lineBreakMode = .byTruncatingHead
        path.isUserInteractionEnabled = false
        side.axis = .horizontal
        side.spacing = 8
        side.alignment = .center
        let head = UIView()
        let under = Look.rule()
        // The status line's ground runs on to the bottom edge of the phone.
        let ground = UIView()
        ground.backgroundColor = Look.bar
        path.translatesAutoresizingMaskIntoConstraints = false
        way.addSubview(path)
        for part in [way, side, under] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            head.addSubview(part)
        }
        for part in [head, scroll, foot, ground, bar] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
        }
        body.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(body)
        let safe = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            head.topAnchor.constraint(equalTo: safe.topAnchor),
            head.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            head.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            head.heightAnchor.constraint(equalToConstant: 44),
            way.leadingAnchor.constraint(equalTo: head.leadingAnchor),
            way.topAnchor.constraint(equalTo: head.topAnchor), way.bottomAnchor.constraint(equalTo: head.bottomAnchor),
            way.trailingAnchor.constraint(equalTo: side.leadingAnchor, constant: -8),
            path.leadingAnchor.constraint(equalTo: way.leadingAnchor, constant: Look.margin),
            path.trailingAnchor.constraint(lessThanOrEqualTo: way.trailingAnchor),
            path.centerYAnchor.constraint(equalTo: way.centerYAnchor),
            side.trailingAnchor.constraint(equalTo: head.trailingAnchor, constant: -Look.margin),
            side.centerYAnchor.constraint(equalTo: head.centerYAnchor),
            under.leadingAnchor.constraint(equalTo: head.leadingAnchor),
            under.trailingAnchor.constraint(equalTo: head.trailingAnchor),
            under.bottomAnchor.constraint(equalTo: head.bottomAnchor),
            scroll.topAnchor.constraint(equalTo: head.bottomAnchor),
            ground.topAnchor.constraint(equalTo: bar.topAnchor),
            ground.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            ground.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            ground.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: foot.topAnchor, constant: -8),
            body.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor, constant: 12),
            body.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor, constant: -8),
            body.leadingAnchor.constraint(equalTo: scroll.frameLayoutGuide.leadingAnchor),
            body.trailingAnchor.constraint(equalTo: scroll.frameLayoutGuide.trailingAnchor),
            foot.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: Look.margin),
            foot.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -Look.margin),
            foot.bottomAnchor.constraint(equalTo: bar.topAnchor, constant: -10),
            bar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bar.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),
        ])
    }

    @objc private func wayTouched() {
        path.alpha = way.isTracking ? 0.5 : 1
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        navigationController?.setNavigationBarHidden(true, animated: false)
        trace()
    }

    /// Writes the path: the screens before this one, quiet, then this one. With a
    /// screen before it, the path is the way back and starts with its mark.
    func trace() {
        let stack = navigationController?.viewControllers ?? [self]
        let before = stack.prefix { $0 !== self }.compactMap { ($0 as? Page)?.crumb }
        let line = NSMutableAttributedString()
        let (quiet, plain) = (
            [NSAttributedString.Key.font: Look.mono(14), .foregroundColor: Look.quiet],
            [NSAttributedString.Key.font: Look.mono(14, .bold), .foregroundColor: Look.text]
        )
        if !before.isEmpty { line.append(NSAttributedString(string: "‹ ", attributes: plain)) }
        for part in before { line.append(NSAttributedString(string: "\(part) / ", attributes: quiet)) }
        line.append(NSAttributedString(string: crumb, attributes: plain))
        path.attributedText = line
        way.isUserInteractionEnabled = !before.isEmpty
        way.accessibilityTraits = before.isEmpty ? .header : [.header, .button]
        way.accessibilityLabel = before.isEmpty ? crumb : "\(crumb). Back to \(before.last ?? "the screen before")"
    }

    /// Something at the right of the path.
    func beside(_ part: UIView) {
        side.addArrangedSubview(part)
    }

    @objc func wayBack() {
        navigationController?.popViewController(animated: true)
    }

    /// Adds to the words, inside the margins; `bleed` runs from edge to edge.
    func add(_ part: UIView, bleed: Bool = false) {
        guard !bleed else { return body.addArrangedSubview(part) }
        let inset = Inset(part)
        body.addArrangedSubview(inset)
    }

    /// The height left for one part of the words when everything else keeps its own:
    /// what a terminal's screen may fill.
    func room(for part: UIView) -> CGFloat {
        scroll.bounds.height - (body.bounds.height - part.bounds.height) - 8
    }

    func addAction(_ part: UIView) {
        foot.addArrangedSubview(part)
    }

    /// Shows or hides a part of the screen, wherever it was added.
    func show(_ part: UIView, _ on: Bool) {
        let held = part.superview as? Inset ?? part
        if held.isHidden == on { held.isHidden = !on }
    }

    /// Two parts side by side, as wide as each other.
    static func pair(_ parts: [UIView], spacing: CGFloat = 10) -> UIStackView {
        let pair = UIStackView(arrangedSubviews: parts)
        pair.axis = .horizontal
        pair.distribution = .fillEqually
        pair.spacing = spacing
        return pair
    }
}

/// Keeps a part of a screen inside the margins.
private final class Inset: UIView {
    init(_ part: UIView) {
        super.init(frame: .zero)
        part.translatesAutoresizingMaskIntoConstraints = false
        addSubview(part)
        isHidden = part.isHidden
        part.isHidden = false
        NSLayoutConstraint.activate([
            part.topAnchor.constraint(equalTo: topAnchor), part.bottomAnchor.constraint(equalTo: bottomAnchor),
            part.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Look.margin),
            part.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -Look.margin),
        ])
    }

    required init?(coder: NSCoder) { nil }
}
