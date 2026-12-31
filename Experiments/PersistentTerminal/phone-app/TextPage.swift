import UIKit

/// What a terminal showed at one moment, as text: to read at a size of one's own, to select
/// and copy as anywhere on the phone. It does not change while the terminal goes on.
final class TextController: Page, UITextViewDelegate {
    let reading: Reading
    private let called: String
    /// The time of the screen, or what it is instead of current.
    let when: String
    /// Why the screen may be out of date, if it was not live.
    let old: String?
    let words = UITextView()
    let take = Press("Copy all", .sun)

    override var name: String { "Text" }

    private let size: TypeSize

    /// It is the terminal's, so it is on Ink as well.
    override var onPaper: Bool { false }

    init(_ reading: Reading, of called: String, when: String, old: String?, in size: TypeSize) {
        (self.reading, self.called, self.when, self.old, self.size) = (reading, called, when, old, size)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        index.set("Kajo / Text", right: when)
        let shown = NSMutableAttributedString(
            string: reading.text, attributes: [.font: Look.mono(max(14, size.points)), .foregroundColor: Look.text])
        // Only what is written out as a web address; a tap opens it in the browser.
        for link in reading.links { shown.addAttribute(.link, value: link.address, range: link.range) }
        words.attributedText = shown
        words.linkTextAttributes = [.foregroundColor: Look.text, .underlineStyle: NSUnderlineStyle.single.rawValue]
        words.tintColor = Look.signal
        words.backgroundColor = .clear
        words.isEditable = false
        words.isScrollEnabled = false
        words.adjustsFontForContentSizeCategory = true
        words.textContainerInset = .zero
        words.textContainer.lineFragmentPadding = 0
        words.delegate = self
        words.accessibilityLabel = "The text of \(called)"
        if let old { add(Note(old, edge: Look.signal, color: Look.text)) }
        add(words)
        take.addTarget(self, action: #selector(copyText), for: .touchUpInside)
        addAction(take)
        bar.set("Text", Listing.plain(called, most: 40))
    }

    /// The word that was pressed is selected and in view; without one, the end is, where a
    /// terminal has its newest line.
    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard words.selectedRange.length == 0 else { return }
        if let word = reading.word {
            words.becomeFirstResponder()
            words.selectedRange = word
        }
        let at = reading.word ?? NSRange(location: (reading.text as NSString).length, length: 0)
        guard let start = words.position(from: words.beginningOfDocument, offset: at.location) else { return }
        let line = words.convert(words.caretRect(for: start), to: scroll)
        let most = max(0, scroll.contentSize.height - scroll.bounds.height)
        scroll.setContentOffset(CGPoint(x: 0, y: min(most, max(0, line.midY - scroll.bounds.height / 2))), animated: false)
    }

    func textViewDidChangeSelection(_ words: UITextView) {
        take.text = words.selectedRange.length > 0 ? "Copy selected" : "Copy all"
    }

    @objc private func copyText() {
        let part = words.selectedRange.length > 0 ? words.selectedRange : nil
        UIPasteboard.general.string = reading.copied(part)
        let what = part == nil ? "All of the text" : "What is selected"
        bar.set("Copied", what)
        UIAccessibility.post(notification: .announcement, argument: "Copied. \(what)")
    }
}
