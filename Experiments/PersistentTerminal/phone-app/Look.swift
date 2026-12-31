// How Kajo's phone screens look (DESIGN.md): Ink ground, Paper type, Sun for the one
// action on a screen, Signal only as a block beside words. The structure follows the
// False Systems site and the terminal: a small index line on top, numbered sections,
// ruled notes, and a status line at the bottom of every screen. Geist for headings
// and names and Geist Mono for everything else, the terminal too, as the drawings the
// person chose have them; both are in the app (fonts/). No glass, cards, pills or icons.
//
// Nothing here decides anything: these are the parts the screens (Home.swift and those
// it leads to) are made of. Text from a host is shown as text and nothing else.
import UIKit

enum Look {
    /// A colour for a screen on Ink and one for a screen on Paper: a Page says which
    /// it is, and every part on it follows.
    private static func pair(_ ink: RGB, _ paper: RGB) -> UIColor {
        UIColor { UIColor(cgColor: ($0.userInterfaceStyle == .light ? paper : ink).cg) }
    }

    /// DESIGN.md's two grounds, whatever the screen: the artwork's panel is always Ink.
    static let ink = UIColor(cgColor: Theme().ground.cg)
    static let paper = UIColor(cgColor: Theme().text.cg)
    static let ground = pair(Theme().ground, Theme().text)
    static let text = pair(Theme().text, RGB(0x17, 0x17, 0x17))
    static let signal = UIColor(cgColor: Theme().cursor.cg)
    static let quiet = pair(RGB(0xA4, 0x9E, 0x91), RGB(0x6B, 0x66, 0x5C))
    static let sun = UIColor(cgColor: RGB(0xF4, 0xC3, 0x00).cg)
    static let onSun = UIColor(cgColor: RGB(0x17, 0x17, 0x17).cg)
    static let faint = pair(RGB(0x3B, 0x38, 0x33), RGB(0xD2, 0xC7, 0xB1))
    static let bar = pair(RGB(0x24, 0x22, 0x1F), RGB(0xE3, 0xD8, 0xC2))
    /// The ground under a terminal's screen: a shade under the rest.
    static let well = UIColor(cgColor: RGB(0x11, 0x10, 0x0F).cg)
    /// Space between a screen's edge and its words.
    static let margin: CGFloat = 20
    /// The terminal's own font, in the size that the person set for it.
    static func terminal(_ size: TypeSize) -> UIFont {
        face("GeistMono-Regular", size.points, .regular, else: .monospacedSystemFont(ofSize: size.points, weight: .regular))
    }

    /// That size until it was set: it follows the person's text size as other words do.
    static var usualType: CGFloat {
        min(20, UIFontMetrics(forTextStyle: .body).scaledValue(for: 16))
    }

    /// One of the app's two faces at a weight; the system's, should the face be missing.
    private static func face(_ name: String, _ size: CGFloat, _ weight: UIFont.Weight, else other: UIFont) -> UIFont {
        guard UIFont(name: name, size: size) != nil else { return other }
        let heavy: CGFloat = weight == .bold ? 700 : weight == .semibold ? 600 : weight == .medium ? 500 : 400
        // 'wght', the axis both faces vary along.
        let axis = 0x7767_6874
        return UIFont(
            descriptor: UIFontDescriptor(fontAttributes: [
                .name: name, kCTFontVariationAttribute as UIFontDescriptor.AttributeName: [axis: heavy],
            ]), size: size)
    }

    /// Mono for everything a machine says and every label; follows the person's text
    /// size, or the one in `traits`.
    /// `most` is how large the person's text size may make it, half as large again unless told.
    static func mono(
        _ size: CGFloat, _ weight: UIFont.Weight = .regular, for traits: UITraitCollection? = nil, most: CGFloat? = nil
    ) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(
            for: face("GeistMono-Regular", size, weight, else: .monospacedSystemFont(ofSize: size, weight: weight)),
            maximumPointSize: most ?? size * 1.5, compatibleWith: traits)
    }

    static func sans(_ size: CGFloat, _ weight: UIFont.Weight = .regular) -> UIFont {
        UIFontMetrics(forTextStyle: .body).scaledFont(
            for: face("Geist-Regular", size, weight, else: .systemFont(ofSize: size, weight: weight)),
            maximumPointSize: size * 1.5)
    }

    static func label(_ text: String, font: UIFont = sans(18), color: UIColor = Look.text) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = font
        label.textColor = color
        label.numberOfLines = 0
        return label
    }

    /// A small label in capitals, spaced out: the site's eyebrow.
    static func caps(_ text: String, color: UIColor = Look.text) -> NSAttributedString {
        NSAttributedString(
            string: text.uppercased(), attributes: [.font: mono(13), .kern: 0.6, .foregroundColor: color])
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
            attributes: [.font: sans(size, .semibold), .kern: -0.05 * size, .foregroundColor: Look.text])
    }

    static func rule(_ color: UIColor = Look.faint) -> UIView {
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

/// One line of capitals: words on the left, a quieter word on the right. A section's
/// number comes first and quiet ("01 / "); a Signal block may stand before the words.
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
            words.topAnchor.constraint(equalTo: topAnchor), words.bottomAnchor.constraint(equalTo: bottomAnchor),
            words.leadingAnchor.constraint(equalTo: leadingAnchor),
            words.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
        block.isHidden = true
    }

    required init?(coder: NSCoder) { nil }

    func set(_ words: String, number: String? = nil, right: String = "", attention: Bool = false) {
        let line = NSMutableAttributedString()
        if let number { line.append(Look.caps("\(number) / ", color: Look.quiet)) }
        line.append(Look.caps(words))
        left.attributedText = line
        left.accessibilityLabel = words
        self.right.attributedText = Look.caps(right, color: Look.quiet)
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
        _ text: String = "", edge: UIColor? = nil, font: UIFont = Look.mono(14), color: UIColor = Look.quiet,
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
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: edge == nil ? 0 : 14),
            label.trailingAnchor.constraint(equalTo: trailingAnchor),
            label.topAnchor.constraint(equalTo: topAnchor), label.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { nil }
}

/// Something to tap, drawn by Kajo: no system button, so no glass.
final class Press: UIControl {
    enum Kind {
        /// The one action of a screen: a Sun block.
        case sun
        /// Runs the line: a Sun block with a wedge.
        case go
        /// Any other action: an outline.
        case outline
        /// A key beside the keyboard: flat, lit while it is held.
        case key
        /// The way back.
        case link
        /// The same over a terminal: only its mark.
        case back
    }

    private let label = UILabel()
    private let kind: Kind
    private let wedge = CAShapeLayer()

    var text: String {
        didSet { show() }
    }

    /// What VoiceOver says, where the words shown are not enough.
    var said: String? {
        didSet { show() }
    }

    init(_ text: String, _ kind: Kind) {
        (self.text, self.kind) = (text, kind)
        super.init(frame: .zero)
        isAccessibilityElement = true
        accessibilityTraits = .button
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        var height: CGFloat = 46
        switch kind {
        case .sun:
            height = 52
            backgroundColor = Look.sun
            layer.cornerRadius = 2
            let arrow = Look.label("→", font: Look.mono(17, .semibold), color: Look.onSun)
            arrow.translatesAutoresizingMaskIntoConstraints = false
            arrow.isAccessibilityElement = false
            addSubview(arrow)
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 16),
                arrow.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -16),
                arrow.centerYAnchor.constraint(equalTo: centerYAnchor),
                label.trailingAnchor.constraint(lessThanOrEqualTo: arrow.leadingAnchor, constant: -8),
            ])
        case .outline, .key, .go, .back:
            height = kind == .outline ? 46 : 44
            if kind == .go { layer.addSublayer(wedge) }
            if kind == .outline { layer.borderWidth = 1 }
            layer.cornerRadius = 2
            label.textAlignment = .center
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 2),
                label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -2),
            ])
        case .link:
            height = 44
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor),
                label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor),
            ])
        }
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.7
        // As tall as its kind, taller only for larger text: never stretched to fill.
        let exact = heightAnchor.constraint(equalToConstant: height)
        exact.priority = .defaultHigh
        NSLayoutConstraint.activate([
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 6),
            heightAnchor.constraint(greaterThanOrEqualToConstant: height), exact,
        ])
        show()
    }

    required init?(coder: NSCoder) { nil }

    private func show() {
        accessibilityLabel = said ?? text
        label.text = text
        switch kind {
        case .sun: (label.font, label.textColor) = (Look.mono(17, .semibold), Look.onSun)
        case .go: label.text = nil
        case .outline: (label.font, label.textColor) = (Look.mono(16, .medium), Look.text)
        case .key: (label.font, label.textColor) = (Look.mono(17), Look.text)
        case .link: (label.font, label.textColor) = (Look.mono(15), Look.quiet)
        case .back: (label.font, label.textColor) = (Look.mono(26), Look.text)
        }
    }

    /// A layer's colour does not follow the screen's ground by itself.
    override func layoutSubviews() {
        super.layoutSubviews()
        if layer.borderWidth > 0 { layer.borderColor = Look.quiet.resolvedColor(with: traitCollection).cgColor }
        guard kind == .go else { return }
        // The touch is 44 points, the block a little less.
        let block = CGRect(x: bounds.midX - 18, y: bounds.midY - 16, width: 36, height: 32)
        let path = UIBezierPath(rect: block)
        path.move(to: CGPoint(x: block.midX - 5, y: block.midY - 7))
        path.addLine(to: CGPoint(x: block.midX + 7, y: block.midY))
        path.addLine(to: CGPoint(x: block.midX - 5, y: block.midY + 7))
        path.close()
        (wedge.path, wedge.fillRule, wedge.fillColor) = (path.cgPath, .evenOdd, Look.sun.cgColor)
    }

    private func dim() {
        if isHighlighted, isEnabled, alpha == 1 { UIImpactFeedbackGenerator(style: .light).impactOccurred(intensity: 0.6) }
        alpha = !isEnabled ? 0.35 : isHighlighted && kind != .key ? 0.6 : 1
        if kind == .key { backgroundColor = isHighlighted ? Look.faint : .clear }
        accessibilityTraits = isEnabled ? .button : [.button, .notEnabled]
    }

    override var isHighlighted: Bool {
        didSet { dim() }
    }

    override var isEnabled: Bool {
        didSet { dim() }
    }
}

/// The head of a machine's terminals: its address, how old its list is, and the way to
/// the machine's own page.
final class Head: UIControl {
    init(_ name: String, right: String, attention: Bool) {
        super.init(frame: .zero)
        let title = Look.label(name, font: Look.mono(17, .semibold))
        title.lineBreakMode = .byCharWrapping
        let age = UILabel()
        age.attributedText = Look.caps(right, color: Look.quiet)
        let way = Look.label("→", font: Look.mono(17), color: Look.quiet)
        for part in [age, way] {
            part.setContentCompressionResistancePriority(.required, for: .horizontal)
            part.setContentHuggingPriority(.required, for: .horizontal)
        }
        let block = Look.block()
        block.isHidden = !attention
        // In the largest type the two do not fit side by side: the time goes under the name.
        let large = UIApplication.shared.preferredContentSizeCategory.isAccessibilityCategory
        let words = UIStackView(arrangedSubviews: [title, age])
        words.axis = large ? .vertical : .horizontal
        words.alignment = large ? .leading : .firstBaseline
        words.spacing = large ? 2 : 10
        let row = UIStackView(arrangedSubviews: [block, words, way])
        row.spacing = 10
        row.alignment = .firstBaseline
        row.isUserInteractionEnabled = false
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor), row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
            row.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 4),
            heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
        ])
        isAccessibilityElement = true
        accessibilityTraits = [.button, .header]
        accessibilityLabel = "\(name), \(right)"
    }

    required init?(coder: NSCoder) { nil }

    override var isHighlighted: Bool {
        didSet { alpha = isHighlighted ? 0.55 : 1 }
    }
}

/// A row to tap: a name, a mono line under it, and a state word at the right. A terminal
/// has a cursor before its name: lit while it runs, an outline when it does not, and
/// faint where nobody can say. The word says the same. What runs where this phone cannot
/// open it is quiet.
final class Row: UIControl {
    enum Mark { case none, lit, hollow, faint, quiet }

    /// `lines` is for a title that is a sentence: it wraps between words and is cut after so many.
    init(_ name: String, under: String, state: String = "→", machine: Bool = false, mark: Mark = .none, lines: Int = 0) {
        super.init(frame: .zero)
        let title = Look.label(name, font: machine ? Look.mono(18, .medium) : Look.sans(20, .medium))
        title.lineBreakMode = lines > 0 ? .byTruncatingTail : .byCharWrapping
        title.numberOfLines = lines
        let detail = Look.label(under, font: Look.mono(14), color: Look.quiet)
        detail.lineBreakMode = lines > 0 ? .byWordWrapping : .byCharWrapping
        let words = UIStackView(arrangedSubviews: [title, detail])
        words.axis = .vertical
        words.spacing = 2
        let word = UILabel()
        word.attributedText = Look.caps(state, color: mark == .lit || mark == .none ? Look.text : Look.quiet)
        word.setContentCompressionResistancePriority(.required, for: .horizontal)
        word.setContentHuggingPriority(.required, for: .horizontal)
        word.isHidden = state.isEmpty
        let cursor = UIView()
        cursor.isHidden = mark == .none
        cursor.backgroundColor = mark == .lit ? Look.sun : mark == .quiet ? Look.quiet : mark == .faint ? Look.faint : .clear
        cursor.layer.borderWidth = mark == .hollow ? 1 : 0
        cursor.layer.borderColor = Look.quiet.resolvedColor(with: UITraitCollection(userInterfaceStyle: .dark)).cgColor
        cursor.widthAnchor.constraint(equalToConstant: 8).isActive = true
        cursor.heightAnchor.constraint(equalToConstant: 15).isActive = true
        if mark == .faint || mark == .quiet { title.textColor = Look.quiet }
        let row = UIStackView(arrangedSubviews: [words, word])
        row.axis = .horizontal
        row.alignment = .firstBaseline
        row.spacing = 12
        row.isUserInteractionEnabled = false
        cursor.isUserInteractionEnabled = false
        for part in [row, cursor] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        NSLayoutConstraint.activate([
            cursor.leadingAnchor.constraint(equalTo: leadingAnchor),
            cursor.centerYAnchor.constraint(equalTo: title.topAnchor, constant: title.font.lineHeight / 2),
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: mark == .none ? 0 : 20),
            row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            row.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -4),
            heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
        ])
        isAccessibilityElement = true
        accessibilityTraits = .button
        accessibilityLabel = "\(name), \(under)"
    }

    required init?(coder: NSCoder) { nil }

    override var isHighlighted: Bool {
        didSet {
            if isHighlighted { UISelectionFeedbackGenerator().selectionChanged() }
            UIView.animate(withDuration: isHighlighted ? 0.04 : 0.25) { self.alpha = self.isHighlighted ? 0.55 : 1 }
        }
    }
}

/// The line at the bottom of every page, as an editor has one: where you are in a
/// block of Paper, then what is true now. Over a terminal it is the bar on top, the only
/// one: the way back, a cursor block for who types, what this is, and the mode at the end.
final class StatusLine: UIView {
    let back = Press("‹", .back)
    private let top: Bool
    /// No larger than this, so that a warning and a name still fit on the narrowest phone
    /// with the largest text.
    private func words(_ weight: UIFont.Weight = .regular) -> UIFont {
        Look.mono(top ? 14 : 13, weight, for: traits, most: top ? 18 : 16.5)
    }
    private let plate = UIView()
    private let mode = UILabel()
    private let block = Look.block()
    private let rest = UILabel()
    /// What VoiceOver offers on the words over a terminal: the ways to the others.
    var ways: [UIAccessibilityCustomAction] = [] {
        didSet { rest.accessibilityCustomActions = ways }
    }
    /// The text size to lay out for: the person's own, unless a check asks for another.
    private let traits: UITraitCollection?

    init(traits: UITraitCollection? = nil, top: Bool = false) {
        (self.traits, self.top) = (traits, top)
        super.init(frame: .zero)
        rest.lineBreakMode = .byTruncatingTail
        rest.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        mode.setContentCompressionResistancePriority(.required, for: .horizontal)
        for part in (top ? [back, mode, block, rest] : [plate, mode, block, rest]) as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        guard !top else {
            let safe = safeAreaLayoutGuide
            NSLayoutConstraint.activate([
                heightAnchor.constraint(greaterThanOrEqualToConstant: 40),
                back.leadingAnchor.constraint(equalTo: safe.leadingAnchor), back.widthAnchor.constraint(equalToConstant: 44),
                back.centerYAnchor.constraint(equalTo: centerYAnchor),
                block.leadingAnchor.constraint(equalTo: back.trailingAnchor, constant: 2),
                block.centerYAnchor.constraint(equalTo: centerYAnchor),
                rest.leadingAnchor.constraint(equalTo: block.trailingAnchor, constant: 9),
                rest.centerYAnchor.constraint(equalTo: centerYAnchor),
                rest.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 4),
                rest.trailingAnchor.constraint(lessThanOrEqualTo: mode.leadingAnchor, constant: -10),
                mode.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -14),
                mode.centerYAnchor.constraint(equalTo: centerYAnchor),
                mode.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 6),
            ])
            mode.setContentHuggingPriority(.required, for: .horizontal)
            rest.numberOfLines = 2
            set("Kajo", "")
            return
        }
        backgroundColor = Look.bar
        plate.backgroundColor = Look.text
        NSLayoutConstraint.activate([
            heightAnchor.constraint(greaterThanOrEqualToConstant: 26),
            plate.leadingAnchor.constraint(equalTo: leadingAnchor), plate.topAnchor.constraint(equalTo: topAnchor),
            plate.bottomAnchor.constraint(equalTo: bottomAnchor),
            // The grounds run to the edges; the words keep clear of a camera cutout.
            mode.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor, constant: 10),
            mode.trailingAnchor.constraint(equalTo: plate.trailingAnchor, constant: -10),
            mode.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            mode.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
            block.leadingAnchor.constraint(equalTo: plate.trailingAnchor, constant: 10),
            block.centerYAnchor.constraint(equalTo: centerYAnchor),
            rest.centerYAnchor.constraint(equalTo: centerYAnchor),
            rest.trailingAnchor.constraint(lessThanOrEqualTo: safeAreaLayoutGuide.trailingAnchor, constant: -10),
        ])
        beside = rest.leadingAnchor.constraint(equalTo: block.trailingAnchor, constant: 8)
        alone = rest.leadingAnchor.constraint(equalTo: plate.trailingAnchor, constant: 10)
        set("Kajo", "")
    }

    private var beside: NSLayoutConstraint?
    private var alone: NSLayoutConstraint?

    required init?(coder: NSCoder) { nil }

    func set(_ mode: String, _ rest: String, attention: Bool = false) {
        set(mode, firstOf: [rest], attention: attention)
    }

    /// Shows the first of `choices` that fits whole, or the last, and chooses again
    /// when the room changes. VoiceOver always gets the first.
    /// `strong` is the name in them that stands out. `typing` fills the block with Sun.
    func set(_ mode: String, firstOf choices: [String], attention: Bool = false, strong: String = "", typing: Bool = false) {
        self.mode.attributedText = NSAttributedString(
            string: mode.uppercased(),
            attributes: [.font: Look.mono(13, top ? .regular : .semibold, for: traits, most: 16.5), .kern: 0.5,
                         .foregroundColor: top ? Look.quiet : Look.ground])
        (self.choices, self.strong) = (choices, strong)
        // The block and its colour say it to the eye.
        let said = "\(mode). \(choices.first ?? "")\(typing ? ". You have control" : "")"
        if top {
            block.backgroundColor = attention ? Look.signal : typing ? Look.sun : Look.quiet
            // The way back is a button of its own.
            isAccessibilityElement = false
            rest.isAccessibilityElement = true
            rest.accessibilityLabel = said
            // `self`: the words given are named the same, and Swift would take the setting for them.
            self.mode.isAccessibilityElement = false
        } else {
            block.isHidden = !attention
            alone?.isActive = !attention
            beside?.isActive = attention
            isAccessibilityElement = true
        }
        accessibilityLabel = said
        choose()
        setNeedsLayout()
    }

    private var choices: [String] = []
    private var strong = ""
    private var chosen: NSAttributedString?

    override func layoutSubviews() {
        super.layoutSubviews()
        choose()
    }

    private func choose() {
        let choice = choices.first(where: fits) ?? choices.last ?? ""
        let text = NSMutableAttributedString(
            string: choice,
            attributes: [.font: words(), .kern: 0.4, .foregroundColor: strong.isEmpty ? Look.text : Look.quiet])
        // Both weights of the face are as wide, so what fits does not depend on it.
        if let name = choice.range(of: strong) {
            text.addAttributes([.font: words(.semibold), .foregroundColor: Look.text], range: NSRange(name, in: choice))
        }
        // Setting it lays this line out again, so only when the words or their size change.
        guard text != chosen else { return }
        chosen = text
        rest.attributedText = text
    }

    /// The mode, what the line shows after it, whether that is whole, and where both are.
    var shown: (mode: String, text: String, whole: Bool, area: CGRect) {
        layoutIfNeeded()
        let text = rest.attributedText?.string ?? ""
        return (mode.attributedText?.string ?? "", text, fits(text), mode.frame.union(rest.frame))
    }

    private func fits(_ text: String) -> Bool {
        let wide = NSAttributedString(string: text, attributes: [.font: words(), .kern: 0.4]).size().width
        return ceil(wide) <= (top ? mode.frame.minX : safeAreaLayoutGuide.layoutFrame.maxX) - rest.frame.minX - 10
    }
}

/// Every screen: the index line on top, the words in a scroll view, the actions under
/// them, and the status line at the bottom, above the keyboard when it is up.
class Page: UIViewController {
    let index = Line()
    private(set) lazy var bar = StatusLine(top: isTerminal)
    let scroll = UIScrollView()
    private let body = UIStackView()
    private let foot = UIStackView()
    private let way = Press("", .link)

    /// What a later screen's way back calls this one.
    var name: String { "Kajo" }

    /// Whether the swipe from the edge leaves this screen now (main.swift asks).
    var swipesBack: Bool { true }

    /// Whether this screen is set on Paper, as the pages around the work are; a
    /// terminal's is on Ink.
    var onPaper: Bool { true }

    /// Whether this screen is a terminal: from edge to edge on its own ground, under one
    /// bar, with nothing at the bottom but what types.
    var isTerminal: Bool { false }

    override var preferredStatusBarStyle: UIStatusBarStyle { onPaper ? .darkContent : .lightContent }

    override func viewDidLoad() {
        super.viewDidLoad()
        overrideUserInterfaceStyle = onPaper ? .light : .dark
        view.backgroundColor = isTerminal ? Look.well : Look.ground
        scroll.keyboardDismissMode = .interactive
        scroll.alwaysBounceVertical = true
        body.axis = .vertical
        body.spacing = 11
        foot.axis = .vertical
        foot.spacing = 10
        way.addTarget(self, action: #selector(wayBack), for: .touchUpInside)
        way.isHidden = true
        guard !isTerminal else { return layTerminal() }
        add(way)
        // The status line's ground runs on to the bottom edge of the phone.
        let under = UIView()
        under.backgroundColor = Look.bar
        for part in [scroll, foot, under, bar] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
        }
        body.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(body)
        let safe = view.safeAreaLayoutGuide
        index.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(index)
        NSLayoutConstraint.activate([
            index.topAnchor.constraint(equalTo: safe.topAnchor, constant: 8),
            index.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: Look.margin),
            index.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -Look.margin),
            scroll.topAnchor.constraint(equalTo: index.bottomAnchor, constant: 4),
            under.topAnchor.constraint(equalTo: bar.topAnchor),
            under.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            under.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            under.trailingAnchor.constraint(equalTo: view.trailingAnchor),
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

    private func layTerminal() {
        bar.back.addTarget(self, action: #selector(wayBack), for: .touchUpInside)
        body.spacing = 8
        foot.spacing = 0
        // What types stands on a ground of its own, down to the edge or the keyboard.
        let under = UIView()
        under.backgroundColor = Look.ground
        for part in [scroll, under, foot, bar] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
        }
        body.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(body)
        let safe = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            bar.topAnchor.constraint(equalTo: safe.topAnchor),
            bar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: bar.bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: foot.topAnchor),
            body.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            body.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            body.leadingAnchor.constraint(equalTo: scroll.frameLayoutGuide.leadingAnchor),
            body.trailingAnchor.constraint(equalTo: scroll.frameLayoutGuide.trailingAnchor),
            foot.leadingAnchor.constraint(equalTo: safe.leadingAnchor),
            foot.trailingAnchor.constraint(equalTo: safe.trailingAnchor),
            foot.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),
            under.topAnchor.constraint(equalTo: foot.topAnchor),
            under.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            under.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            under.trailingAnchor.constraint(equalTo: view.trailingAnchor),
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
        way.text = "← \(name)"
        way.said = "Back to \(name)"
        if isTerminal { bar.back.said = way.said } else { show(way, true) }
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
        // The words are laid out after the screen that holds them, and the parts after the
        // words: asked for now, each on its own, as inside a pass one does not do the other.
        scroll.layoutIfNeeded()
        body.layoutIfNeeded()
        return scroll.bounds.height - (body.bounds.height - part.bounds.height) - (isTerminal ? 0 : 8)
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

/// Which of the host's columns are in view: a thin track with the part in view marked.
final class Span: UIView {
    private let part = UIView()

    init() {
        super.init(frame: .zero)
        backgroundColor = Look.faint
        part.backgroundColor = Look.text
        addSubview(part)
        isAccessibilityElement = false
        heightAnchor.constraint(equalToConstant: 2).isActive = true
    }

    required init?(coder: NSCoder) { nil }

    private var shown: (CGFloat, CGFloat) = (0, 1)

    /// `start` and `end` as shares of the whole, 0 to 1.
    func set(_ start: CGFloat, _ end: CGFloat) {
        shown = (max(0, min(1, start)), max(0, min(1, end)))
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        part.frame = CGRect(
            x: bounds.width * shown.0, y: 0, width: bounds.width * max(0.02, shown.1 - shown.0), height: bounds.height)
    }
}

/// The Speaking Machine on its Ink panel, as Kajo's card shows it: the artwork whole
/// and unchanged, a word in each far corner.
final class Plate: UIView {
    init() {
        super.init(frame: .zero)
        backgroundColor = Look.ink
        let art = UIImageView(image: UIImage(named: "kajo-512"))
        art.contentMode = .scaleAspectFit
        art.isAccessibilityElement = true
        art.accessibilityLabel = "Kajo, the Speaking Machine"
        let (name, line) = (UILabel(), UILabel())
        let caps = { (text: String) in
            NSAttributedString(
                string: text.uppercased(), attributes: [.font: Look.mono(12), .kern: 0.6, .foregroundColor: Look.paper])
        }
        name.attributedText = caps("Kajo")
        line.attributedText = caps("The Speaking Machine")
        for part in [art, name, line] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            addSubview(part)
        }
        name.isAccessibilityElement = false
        line.isAccessibilityElement = false
        NSLayoutConstraint.activate([
            heightAnchor.constraint(equalToConstant: 190),
            art.centerXAnchor.constraint(equalTo: centerXAnchor), art.centerYAnchor.constraint(equalTo: centerYAnchor),
            art.heightAnchor.constraint(equalToConstant: 150), art.widthAnchor.constraint(equalToConstant: 150),
            name.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            name.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            line.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            line.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -10),
        ])
    }

    required init?(coder: NSCoder) { nil }
}
