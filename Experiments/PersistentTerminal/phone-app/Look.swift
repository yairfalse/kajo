// How Kajo's phone screens look (DESIGN.md's colours): Ink ground, Paper type, Sun for
// the one action on a screen, Signal only as a mark beside words. The manner is a
// developer tool's: lists grouped on a slightly raised surface, small system symbols,
// a fixed bar on top, a status line at the bottom as an editor has one, and controls
// that answer a touch. System fonts: sans for words a person reads and taps, mono for
// what a machine wrote and for the status line. No glass and no gradients.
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
    /// What a group of rows, a field or a quiet button sits on, and what sits on that.
    static let surface = UIColor(cgColor: RGB(0x22, 0x20, 0x1D).cg)
    static let raised = UIColor(cgColor: RGB(0x2E, 0x2B, 0x27).cg)
    /// A hairline: Paper, barely there.
    static let hair = text.withAlphaComponent(0.09)
    /// Space between a screen's edge and its words.
    static let margin: CGFloat = 20
    /// The terminal's own font: never scaled, so a host's columns keep their width.
    static let terminal = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)

    /// Mono for everything a machine says and every label; follows the person's text size.
    static func mono(_ size: CGFloat, _ weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(
            for: .monospacedSystemFont(ofSize: size, weight: weight), maximumPointSize: size * 1.5)
    }

    static func sans(_ size: CGFloat, _ weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(
            for: .systemFont(ofSize: size, weight: weight), maximumPointSize: size * 1.5)
    }

    static func label(_ text: String, font: UIFont = sans(17), color: UIColor = Look.text) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = font
        label.textColor = color
        label.numberOfLines = 0
        return label
    }

    /// A small quiet label over a group or a field.
    static func small(_ text: String, color: UIColor = Look.quiet) -> NSAttributedString {
        NSAttributedString(
            string: text, attributes: [.font: sans(13, .medium), .kern: 0.1, .foregroundColor: color])
    }

    /// A system symbol, drawn small and in one colour.
    static func symbol(_ name: String, size: CGFloat = 15, weight: UIImage.SymbolWeight = .medium, color: UIColor = Look.text) -> UIImageView {
        let view = UIImageView(
            image: UIImage(systemName: name, withConfiguration: UIImage.SymbolConfiguration(pointSize: size, weight: weight)))
        view.tintColor = color
        view.contentMode = .center
        view.isAccessibilityElement = false
        view.setContentHuggingPriority(.required, for: .horizontal)
        view.setContentCompressionResistancePriority(.required, for: .horizontal)
        return view
    }

    /// Rows as one group: a raised surface with round corners and a hairline around it.
    static func group(_ parts: [UIView]) -> UIView {
        let stack = UIStackView(arrangedSubviews: parts)
        stack.axis = .vertical
        stack.backgroundColor = surface
        stack.layer.cornerRadius = 14
        stack.layer.cornerCurve = .continuous
        stack.layer.borderWidth = 1
        stack.layer.borderColor = hair.cgColor
        stack.clipsToBounds = true
        return stack
    }

    /// A heading: heavy and tight.
    static func heading(_ text: String, size: CGFloat) -> UILabel {
        let label = UILabel()
        label.numberOfLines = 0
        label.lineBreakMode = .byCharWrapping
        label.accessibilityTraits = .header
        title(label, text, size: size)
        return label
    }

    static func title(_ label: UILabel, _ text: String, size: CGFloat) {
        label.attributedText = NSAttributedString(
            string: text,
            attributes: [.font: sans(size, .bold), .kern: -0.025 * size, .foregroundColor: Look.text])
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

/// A group's label: quiet words on the left, a quieter word on the right; a Signal
/// block may stand before the words.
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
            words.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            words.bottomAnchor.constraint(equalTo: bottomAnchor),
            words.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            words.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
        ])
        block.isHidden = true
    }

    required init?(coder: NSCoder) { nil }

    func set(_ words: String, right: String = "", attention: Bool = false) {
        left.attributedText = Look.small(words)
        left.accessibilityLabel = words
        left.accessibilityTraits = .header
        self.right.attributedText = NSAttributedString(
            string: right, attributes: [.font: Look.mono(12), .foregroundColor: Look.quiet])
        self.right.accessibilityLabel = right
        self.right.isHidden = right.isEmpty
        block.isHidden = !attention
    }
}

/// Small mono words, with a rule down their left side when they are a note about the
/// thing above them.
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
        _ text: String = "", edge: UIColor? = nil, font: UIFont? = nil, color: UIColor = Look.quiet,
        anywhere: Bool = false
    ) {
        super.init(frame: .zero)
        label.text = text
        label.font = font ?? (anywhere ? Look.mono(13) : Look.sans(15))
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
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: edge == nil ? 0 : 14),
            label.trailingAnchor.constraint(equalTo: trailingAnchor),
            label.topAnchor.constraint(equalTo: topAnchor), label.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { nil }
}

/// Something to tap, drawn by Kajo: it gives a little under the finger.
final class Press: UIControl {
    enum Kind {
        /// The one action of a screen: a Sun block, its symbol at the right.
        case sun
        /// The same, in a row with others: centred.
        case go
        /// Any other action: a quiet block.
        case outline
        /// A key of the key row.
        case key
        /// A symbol alone in a circle: the way back, or adding.
        case round
    }

    private let label = UILabel()
    private let kind: Kind
    private var picture: UIImageView?

    var text: String {
        didSet { show() }
    }

    /// What VoiceOver says, where the words shown are not enough.
    var said: String? {
        didSet { show() }
    }

    init(_ text: String, _ kind: Kind, icon: String? = nil) {
        (self.text, self.kind) = (text, kind)
        super.init(frame: .zero)
        isAccessibilityElement = true
        accessibilityTraits = .button
        let onSun = kind == .sun || kind == .go
        let ink = onSun ? Look.onSun : Look.text
        let name = icon ?? (kind == .sun ? "arrow.right" : nil)
        if let name {
            picture = Look.symbol(name, size: kind == .round ? 16 : 15, weight: .semibold, color: kind == .round ? Look.text : ink)
        }
        var height: CGFloat = 50
        backgroundColor = onSun ? Look.sun : kind == .key ? Look.raised : Look.surface
        layer.cornerRadius = 13
        layer.cornerCurve = .continuous
        if !onSun {
            layer.borderWidth = 1
            layer.borderColor = Look.hair.cgColor
        }
        label.isHidden = kind == .round
        let content = UIStackView(arrangedSubviews: kind == .sun ? [label] : ([picture, label] as [UIView?]).compactMap { $0 })
        content.axis = .horizontal
        content.alignment = .center
        content.spacing = 8
        content.isUserInteractionEnabled = false
        content.translatesAutoresizingMaskIntoConstraints = false
        addSubview(content)
        switch kind {
        case .sun:
            height = 52
            NSLayoutConstraint.activate([content.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 18)])
            if let picture {
                picture.translatesAutoresizingMaskIntoConstraints = false
                addSubview(picture)
                NSLayoutConstraint.activate([
                    picture.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -18),
                    picture.centerYAnchor.constraint(equalTo: centerYAnchor),
                    content.trailingAnchor.constraint(lessThanOrEqualTo: picture.leadingAnchor, constant: -8),
                ])
            }
        case .round:
            height = 38
            layer.cornerRadius = 19
            NSLayoutConstraint.activate([
                widthAnchor.constraint(equalToConstant: 38), content.centerXAnchor.constraint(equalTo: centerXAnchor),
            ])
        case .outline, .key, .go:
            height = kind == .key ? 42 : 50
            layer.cornerRadius = kind == .key ? 9 : 13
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
        label.text = text
        switch kind {
        case .sun, .go: (label.font, label.textColor) = (Look.sans(16, .semibold), Look.onSun)
        case .outline, .round: (label.font, label.textColor) = (Look.sans(15, .medium), Look.text)
        case .key: (label.font, label.textColor) = (Look.mono(14, .medium), Look.text)
        }
    }

    /// The symbol shown, where it changes with what the button does.
    func picture(_ name: String) {
        picture?.image = UIImage(
            systemName: name, withConfiguration: UIImage.SymbolConfiguration(pointSize: 15, weight: .semibold))
    }

    /// A tap is felt as well as seen. Nothing depends on it.
    @objc private func touched() {
        UIImpactFeedbackGenerator(style: .light).impactOccurred(intensity: 0.7)
    }

    private func dim() {
        accessibilityTraits = isEnabled ? .button : [.button, .notEnabled]
        let down = isHighlighted && isEnabled
        UIView.animate(
            withDuration: down ? 0.08 : 0.3, delay: 0, usingSpringWithDamping: 0.6, initialSpringVelocity: 0,
            options: [.allowUserInteraction, .beginFromCurrentState]
        ) {
            self.alpha = !self.isEnabled ? 0.35 : down ? 0.8 : 1
            self.transform = down ? CGAffineTransform(scaleX: 0.96, y: 0.96) : .identity
        }
    }

    override var isHighlighted: Bool {
        didSet { dim() }
    }

    override var isEnabled: Bool {
        didSet { dim() }
    }
}

/// A row of a group: a symbol on a small tile, a name, a quieter line under it and a
/// mark at the right. A machine's address is set in mono, as the machine wrote it.
final class Row: UIControl {
    init(_ name: String, under: String, icon: String, machine: Bool = false, mark: String? = "chevron.right", first: Bool = false) {
        super.init(frame: .zero)
        let tile = Look.symbol(icon, size: 14, color: Look.text)
        tile.backgroundColor = Look.raised
        tile.layer.cornerRadius = 9
        tile.layer.cornerCurve = .continuous
        NSLayoutConstraint.activate([
            tile.widthAnchor.constraint(equalToConstant: 34), tile.heightAnchor.constraint(equalToConstant: 34),
        ])
        let title = Look.label(name, font: machine ? Look.mono(15, .medium) : Look.sans(16, .medium))
        title.lineBreakMode = .byCharWrapping
        let detail = Look.label(under, font: Look.sans(13), color: Look.quiet)
        detail.lineBreakMode = .byCharWrapping
        detail.isHidden = under.isEmpty
        let words = UIStackView(arrangedSubviews: [title, detail])
        words.axis = .vertical
        words.spacing = 2
        var parts: [UIView] = [tile, words]
        if let mark { parts.append(Look.symbol(mark, size: 12, weight: .semibold, color: Look.quiet)) }
        let row = UIStackView(arrangedSubviews: parts)
        row.axis = .horizontal
        row.alignment = .center
        row.spacing = 12
        row.isUserInteractionEnabled = false
        let over = Look.rule()
        over.isHidden = first
        for part in [row, over] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            row.topAnchor.constraint(equalTo: topAnchor, constant: 11),
            row.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -11),
            over.leadingAnchor.constraint(equalTo: words.leadingAnchor),
            over.trailingAnchor.constraint(equalTo: trailingAnchor),
            over.topAnchor.constraint(equalTo: topAnchor),
            heightAnchor.constraint(greaterThanOrEqualToConstant: 58),
        ])
        isAccessibilityElement = true
        accessibilityTraits = .button
        accessibilityLabel = under.isEmpty ? name : "\(name), \(under)"
    }

    required init?(coder: NSCoder) { nil }

    override var isHighlighted: Bool {
        didSet {
            UIView.animate(withDuration: isHighlighted ? 0.05 : 0.25) {
                self.backgroundColor = self.isHighlighted ? Look.raised : .clear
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
        backgroundColor = Look.ground
        let top = Look.rule()
        top.translatesAutoresizingMaskIntoConstraints = false
        addSubview(top)
        NSLayoutConstraint.activate([
            top.topAnchor.constraint(equalTo: topAnchor), top.leadingAnchor.constraint(equalTo: leadingAnchor),
            top.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
        let plate = UIView()
        plate.backgroundColor = Look.text
        plate.layer.cornerRadius = 5
        plate.layer.cornerCurve = .continuous
        rest.lineBreakMode = .byTruncatingTail
        rest.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        for part in [plate, mode, block, rest] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        NSLayoutConstraint.activate([
            heightAnchor.constraint(greaterThanOrEqualToConstant: 34),
            plate.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Look.margin),
            plate.topAnchor.constraint(equalTo: mode.topAnchor, constant: -3),
            plate.bottomAnchor.constraint(equalTo: mode.bottomAnchor, constant: 3),
            mode.leadingAnchor.constraint(equalTo: plate.leadingAnchor, constant: 7),
            mode.trailingAnchor.constraint(equalTo: plate.trailingAnchor, constant: -7),
            mode.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            mode.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -8),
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
            attributes: [.font: Look.mono(10, .bold), .kern: 0.6, .foregroundColor: Look.ground])
        self.rest.attributedText = NSAttributedString(
            string: rest, attributes: [.font: Look.mono(11), .kern: 0.2, .foregroundColor: Look.quiet])
        block.isHidden = !attention
        alone?.isActive = !attention
        beside?.isActive = attention
        isAccessibilityElement = true
        accessibilityLabel = "\(mode). \(rest)"
    }
}

/// Every screen: a fixed bar on top with the way back, a name and one thing to do; the
/// words in a scroll view; the actions under them; and the status line at the bottom,
/// above the keyboard when it is up.
class Page: UIViewController {
    let bar = StatusLine()
    let scroll = UIScrollView()
    private let body = UIStackView()
    private let foot = UIStackView()
    private let way = Press("Back", .round, icon: "chevron.left")
    private let named = UILabel()
    private let under = UILabel()
    private let side = UIStackView()

    /// What a later screen's way back calls this one.
    var name: String { "Kajo" }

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
        foot.spacing = 10
        way.addTarget(self, action: #selector(wayBack), for: .touchUpInside)
        way.isHidden = true
        named.font = Look.sans(16, .semibold)
        named.textColor = Look.text
        named.textAlignment = .center
        named.lineBreakMode = .byTruncatingMiddle
        under.font = Look.mono(11)
        under.textColor = Look.quiet
        under.textAlignment = .center
        under.lineBreakMode = .byTruncatingMiddle
        let names = UIStackView(arrangedSubviews: [named, under])
        names.axis = .vertical
        names.spacing = 1
        names.isAccessibilityElement = true
        names.accessibilityTraits = .header
        side.axis = .horizontal
        side.spacing = 8
        side.alignment = .center
        let head = UIView()
        // The status line's ground runs on to the bottom edge of the phone.
        let ground = UIView()
        ground.backgroundColor = Look.ground
        for part in [way, names, side] as [UIView] {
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
            head.topAnchor.constraint(equalTo: safe.topAnchor, constant: 4),
            head.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: Look.margin),
            head.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -Look.margin),
            head.heightAnchor.constraint(equalToConstant: 44),
            way.leadingAnchor.constraint(equalTo: head.leadingAnchor),
            way.centerYAnchor.constraint(equalTo: head.centerYAnchor),
            side.trailingAnchor.constraint(equalTo: head.trailingAnchor),
            side.centerYAnchor.constraint(equalTo: head.centerYAnchor),
            names.centerXAnchor.constraint(equalTo: head.centerXAnchor),
            names.centerYAnchor.constraint(equalTo: head.centerYAnchor),
            names.leadingAnchor.constraint(greaterThanOrEqualTo: head.leadingAnchor, constant: 48),
            names.trailingAnchor.constraint(lessThanOrEqualTo: side.leadingAnchor, constant: -8),
            scroll.topAnchor.constraint(equalTo: head.bottomAnchor, constant: 6),
            ground.topAnchor.constraint(equalTo: bar.topAnchor),
            ground.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            ground.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            ground.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: foot.topAnchor, constant: -8),
            body.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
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

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        navigationController?.setNavigationBarHidden(true, animated: false)
        if let stack = navigationController?.viewControllers, let at = stack.firstIndex(of: self), at > 0 {
            back(to: (stack[at - 1] as? Page)?.name ?? "Back")
        }
    }

    /// Names the way back; the swipe from the edge stays (main.swift keeps its gesture).
    func back(to name: String) {
        way.said = "Back to \(name)"
        way.isHidden = false
    }

    /// The name in the top bar, and a machine's word under it.
    func head(_ name: String, under detail: String = "") {
        named.text = name
        under.text = detail
        under.isHidden = detail.isEmpty
        named.superview?.accessibilityLabel = detail.isEmpty ? name : "\(name), \(detail)"
    }

    /// Something at the right of the top bar.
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
