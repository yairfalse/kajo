import Network
import UIKit

/// One terminal: the host's screen as it is, read only until the person writes
/// (docs/mobile-companion.md). The host's columns are never resized for the phone: the
/// screen is shown at a size that can be read, with the cursor's row in view, to be
/// dragged sideways; a double tap shows all of it small, and a pinch sets any size
/// between. Its last written lines are what VoiceOver reads of it. A long press opens its
/// text, to read, select and copy (TextPage.swift).
///
/// A tap on the screen or "Write a follow-up" opens a command line over the keyboard, with
/// the terminal still above it and the extra keys in two rows between. Writing is a local
/// draft in a native editor, so the keyboard's dictation works as anywhere, and Mic puts
/// what is heard there too; speech, leaving or locking never sends. Return, on the keyboard
/// or beside the draft, runs the line: the draft, and a Return once the host has written
/// all of it. "Type" leaves the Return out, Tab completes what is in the draft, and on an
/// empty draft Return, Tab and Backspace go to the terminal alone. Pasted line breaks are
/// not sent until they are taken out. Each is one submission with one receipt
/// (docs/input-receipts.md), one at a time, and none is ever sent again. A lost connection
/// is made again by itself, to observe only.
final class WatchController: Page, UITextViewDelegate, NSTextStorageDelegate, UIScrollViewDelegate {
    private let machine: Machine
    private let network = NWPathMonitor()
    private var path: NWPath?
    private let store: MachineStore
    private var visit = ShortcutVisit()
    private let handle: String
    private let called: String
    private let on: String
    /// The way to a machine. A check gives its own.
    private let route: @Sendable (Machine) throws -> [String: Any]
    /// The terminals of the page this one was opened from, for a swipe to the next.
    private let round: () -> Round
    /// Told when the machine says that this terminal is gone.
    private var lost: (Stop) -> Void
    private var here: Stop { Stop(machine: machine, on: on, handle: handle, name: called) }
    private let well = UIScrollView()
    private let terminal: TerminalView
    /// The size of its type: the one set on this phone, and the one in use. That is smaller
    /// where a screen of so many cells would not fit in memory.
    private var typeSize: TypeSize
    private var typeUsed: TypeSize
    private var wellHeight: NSLayoutConstraint?
    /// The host's screen in points, as last painted.
    private var painted = CGSize.zero
    private var wellWidth: CGFloat = 0
    private let span = Span()
    /// The room the well last had, and whether the person set the size or the place
    /// themselves: until then all columns show and the cursor's row is kept.
    private var wellRoom: CGFloat = 0
    private enum Zoom {
        case typed, whole
    }
    private var zoom = Zoom.typed
    /// The scale at which every column is in view.
    private var whole: CGFloat = 1
    private var follows = true
    private let stale = Note("", edge: Look.signal, color: Look.text)
    private let draftBox = UIView()
    private let draft = CommandLineView()
    private lazy var preferredHeight = draft.heightAnchor.constraint(equalToConstant: 44)
    private let keyRow = UIScrollView()
    private let typing = UIStackView()
    private var inputRow = UIStackView()
    private let outcome = Note("", edge: Look.quiet)
    private var revealingOutcome = false
    private let hint = Look.label("tap to type", font: Look.mono(18), color: Look.quiet)
    private let type = Press("type", .key)
    private let retry = Press("Try now", .outline)
    private let takeOver = Press("Take over", .outline)
    private let enter = Press("Run", .go)
    private let mic = Press("mic", .key)
    private let copying = Press("copy", .key)
    /// Smaller and larger type, and the same as a finger over a program that scrolls by
    /// itself: among the keys while the person writes, beside the line otherwise.
    private let typeKeys = WatchController.typePresses(), typeBeside = WatchController.typePresses()
    private let turnKeys = WatchController.turnPresses(), turnBeside = WatchController.turnPresses()
    private lazy var beside = Page.pair(typeBeside + turnBeside, spacing: 0)
    private let runway = Runway()
    private var turning = Turning()
    private var turnedAt = (column: 1, row: 1)
    /// Sends what is still owed when nothing else would: the finger rests, the grant came.
    private var paying: Task<Void, Never>?
    /// The program scrolls by itself, so what came earlier is the program's to show.
    private var scrolls = false
    /// What came earlier in a shell: how many rows the host keeps above the screen, those
    /// that were read, and the ones in view.
    private var total = 0
    private var above = Above()
    private lazy var aboveView = AboveView(like: terminal.model.painter, font: Look.terminal(typeUsed) as CTFont)
    /// The person looks at rows above the screen, which more output does not move.
    private var reading: Bool = false {
        didSet { if reading != oldValue { above.reads(reading) } }
    }
    /// Where a page key is taking the well, until it has arrived.
    private var goal: CGFloat?
    private let read = Press("Read and copy the text", .outline)
    private let ending = UIStackView()
    private let shared = Shared()
    // Screens arrive on the session thread. Local release and role changes
    // run on main. Serialize the two paints, never a network operation.
    private let drawing = NSLock()
    private var announceControl: (String) -> Void = {
        UIAccessibility.post(notification: .announcement, argument: $0)
    }
    /// Every decision about sending; this screen only shows what it says.
    private var composing = Composing()
    private var keyButtons: [Press] = []
    private let dictation = Dictation()
    /// The draft as it was when listening began: what is heard is added after it.
    private var spokenAfter = ""
    /// Whether the lower half is the draft.
    private var writing = false
    /// The host's columns and rows, once a screen has come.
    private var grid: (columns: Int, rows: Int)?
    /// The row the host's cursor is on, counted from the top.
    private var cursorRow = 0
    /// When the live screen was last seen.
    private var lastLive: Date?

    override var name: String { "Terminal" }

    /// A terminal is on Ink.
    override var onPaper: Bool { false }
    override var isTerminal: Bool { true }

    /// Over a draft the swipe from the edge does nothing: it would leave the terminal
    /// and lose the draft, where the way back on the screen only closes the draft.
    override var swipesBack: Bool { !writing }

    init(
        _ stop: Stop, store: MachineStore = machineStore(),
        route: @escaping @Sendable (Machine) throws -> [String: Any] = { try $0.route() },
        round: @escaping () -> Round = { Round() }, lost: @escaping (Stop) -> Void = { _ in }
    ) {
        (machine, on, handle, called) = (stop.machine, stop.on, stop.handle, stop.name)
        (self.store, self.route, self.round, self.lost) = (store, route, round, lost)
        typeSize = store.typeSize(usual: Look.usualType)
        typeUsed = typeSize
        terminal = TerminalView(
            frame: CGRect(x: 0, y: 0, width: 10, height: 10), font: Look.terminal(typeSize) as CTFont,
            scale: UIScreen.main.scale)
        super.init(nibName: nil, bundle: nil)
        paint(in: typeSize)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        well.backgroundColor = Look.well
        well.indicatorStyle = .white
        well.delegate = self
        well.bouncesZoom = false
        // A tap on the status bar would jump over a thousand rows that are not read yet.
        well.scrollsToTop = false
        well.addSubview(terminal)
        well.isAccessibilityElement = true
        well.accessibilityLabel = "The terminal's screen"
        well.pinchGestureRecognizer?.addTarget(self, action: #selector(handled(_:)))
        well.panGestureRecognizer.addTarget(self, action: #selector(handled(_:)))
        scroll.panGestureRecognizer.addTarget(self, action: #selector(handled(_:)))
        let twice = UITapGestureRecognizer(target: self, action: #selector(closer(_:)))
        twice.numberOfTapsRequired = 2
        well.addGestureRecognizer(twice)
        let once = UITapGestureRecognizer(target: self, action: #selector(typeHere))
        once.require(toFail: twice)
        well.addGestureRecognizer(once)
        well.addGestureRecognizer(UILongPressGestureRecognizer(target: self, action: #selector(held(_:))))
        // It goes before the page and before the screen itself, wherever it takes the finger.
        well.addSubview(runway)
        // Inside the terminal, so that it takes part in its size, though outside its bounds.
        terminal.addSubview(aboveView)
        well.addGestureRecognizer(runway.panGestureRecognizer)
        well.panGestureRecognizer.require(toFail: runway.panGestureRecognizer)
        scroll.panGestureRecognizer.require(toFail: runway.panGestureRecognizer)
        runway.takes = { [weak self] in self?.isForProgram($0) ?? false }
        runway.touched = { [weak self] in self?.touchedRunway() }
        runway.moved = { [weak self] in self?.turned($0) }
        wellHeight = well.heightAnchor.constraint(equalToConstant: 120)
        wellHeight?.isActive = true
        add(well, bleed: true)
        add(span, bleed: true)
        add(stale)

        let prompt = Look.label("›", font: Look.mono(20, .semibold), color: Look.sun)
        prompt.isAccessibilityElement = false
        hint.isAccessibilityElement = false
        hint.isUserInteractionEnabled = false
        hint.numberOfLines = 1
        hint.adjustsFontSizeToFitWidth = true
        hint.minimumScaleFactor = 0.5
        draft.font = Look.mono(18)
        draft.textColor = Look.text
        draft.tintColor = Look.signal
        draft.backgroundColor = .clear
        draft.textContainerInset = UIEdgeInsets(top: 12, left: 0, bottom: 12, right: 8)
        preferredHeight.priority = .defaultHigh
        preferredHeight.isActive = true
        draft.autocapitalizationType = .none
        draft.autocorrectionType = .no
        // Without suggestions the keyboard drops their row, and the terminal gets it.
        draft.spellCheckingType = .no
        draft.inlinePredictionType = .no
        draft.smartQuotesType = .no
        draft.smartDashesType = .no
        draft.delegate = self
        draft.textStorage.delegate = self
        draft.accessibilityLabel = "Draft for \(called) on \(on)"
        draft.accessibilityHint = "Return sends the draft and presses Return in the terminal. Stopping speech never sends."
        draft.run = { [weak self] in self?.runLine() }
        draft.nothingToDelete = { [weak self] in self?.ask(Composing.backspace) }
        for part in [prompt, hint, draft] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            draftBox.addSubview(part)
        }
        NSLayoutConstraint.activate([
            prompt.leadingAnchor.constraint(equalTo: draftBox.leadingAnchor, constant: 16),
            prompt.firstBaselineAnchor.constraint(equalTo: hint.firstBaselineAnchor),
            hint.leadingAnchor.constraint(equalTo: draft.leadingAnchor, constant: 5),
            hint.topAnchor.constraint(equalTo: draft.topAnchor, constant: 12),
            hint.trailingAnchor.constraint(lessThanOrEqualTo: draftBox.trailingAnchor),
            draft.leadingAnchor.constraint(equalTo: prompt.trailingAnchor, constant: 6),
            draft.trailingAnchor.constraint(equalTo: draftBox.trailingAnchor),
            draft.topAnchor.constraint(equalTo: draftBox.topAnchor),
            draft.bottomAnchor.constraint(equalTo: draftBox.bottomAnchor),
            draft.heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
            draft.heightAnchor.constraint(lessThanOrEqualToConstant: 120),
        ])
        prompt.setContentHuggingPriority(.required, for: .horizontal)
        prompt.setContentCompressionResistancePriority(.required, for: .horizontal)
        keyButtons = Composing.keys.enumerated().map { at, key in
            let button = Press(key.shows, .key)
            button.said = "\(key.said) key"
            button.tag = at
            button.addTarget(self, action: #selector(pressKey(_:)), for: .touchUpInside)
            return button
        }
        // One row: what a phone's keyboard lacks, then the other ways to send. It scrolls
        // where a phone is too narrow for all of them.
        for (at, key) in (turnKeys + turnBeside).enumerated() {
            key.tag = at % 2 == 0 ? -1 : 1
            key.addTarget(self, action: #selector(pressTurn(_:)), for: .touchUpInside)
        }
        for (at, key) in (typeKeys + typeBeside).enumerated() {
            key.tag = at % 2 == 0 ? -1 : 1
            key.addTarget(self, action: #selector(pressType(_:)), for: .touchUpInside)
        }
        let keys = Page.pair(keyButtons + turnKeys + typeKeys + [type, mic, copying], spacing: 0)
        keys.translatesAutoresizingMaskIntoConstraints = false
        keyRow.showsHorizontalScrollIndicator = false
        keyRow.addSubview(keys)
        NSLayoutConstraint.activate([
            keys.topAnchor.constraint(equalTo: keyRow.contentLayoutGuide.topAnchor),
            keys.bottomAnchor.constraint(equalTo: keyRow.contentLayoutGuide.bottomAnchor),
            keys.leadingAnchor.constraint(equalTo: keyRow.contentLayoutGuide.leadingAnchor),
            keys.trailingAnchor.constraint(equalTo: keyRow.contentLayoutGuide.trailingAnchor),
            keys.heightAnchor.constraint(equalTo: keyRow.heightAnchor),
            keys.widthAnchor.constraint(greaterThanOrEqualTo: keyRow.frameLayoutGuide.widthAnchor),
        ])
        for key in keyButtons + turnKeys + turnBeside + typeKeys + typeBeside + [type, mic, copying] {
            key.widthAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        }
        type.said = "Type the draft without Return"
        type.addTarget(self, action: #selector(typeText), for: .touchUpInside)
        enter.addTarget(self, action: #selector(runLine), for: .touchUpInside)
        mic.addTarget(self, action: #selector(toggleMic), for: .touchUpInside)
        // The command line: the draft and what runs it. It sits on the keyboard, under the
        // keys, and grows upward with the draft; turned on its side, the phone has no
        // height for two rows, so the keys stand beside it.
        inputRow = UIStackView(arrangedSubviews: [draftBox, beside, enter])
        inputRow.axis = .horizontal
        inputRow.alignment = .bottom
        enter.widthAnchor.constraint(equalToConstant: 56).isActive = true
        retry.addTarget(self, action: #selector(cameBack), for: .touchUpInside)
        takeOver.said = "Take control from the other device"
        takeOver.addTarget(self, action: #selector(takeItOver), for: .touchUpInside)
        copying.said = "Read and copy the text"
        copying.addTarget(self, action: #selector(openAllText), for: .touchUpInside)
        read.addTarget(self, action: #selector(openAllText), for: .touchUpInside)
        add(outcome)
        add(takeOver)
        add(retry)
        // Nothing is under it once the terminal has ended, so it keeps off the edge itself.
        ending.isLayoutMarginsRelativeArrangement = true
        ending.directionalLayoutMargins = .init(top: 0, leading: 0, bottom: 12, trailing: 0)
        ending.addArrangedSubview(read)
        add(ending)
        typing.addArrangedSubview(keyRow)
        typing.addArrangedSubview(inputRow)
        addAction(Look.rule())
        addAction(typing)
        sideways()
        registerForTraitChanges([UITraitVerticalSizeClass.self]) { (page: WatchController, _) in page.sideways() }
        let roomForBack = scroll.heightAnchor.constraint(greaterThanOrEqualToConstant: 44)
        roomForBack.priority = UILayoutPriority(999)
        roomForBack.isActive = true

        // Over the bar a swipe goes to the terminal beside this one. Over the screen it
        // moves the screen, whose columns can be wider than the phone.
        for direction in [UISwipeGestureRecognizer.Direction.left, .right] {
            let swipe = UISwipeGestureRecognizer(target: self, action: #selector(swiped(_:)))
            swipe.direction = direction
            bar.addGestureRecognizer(swipe)
        }

        terminal.resized = { [weak self] size in self?.fit(size) }
        NotificationCenter.default.addObserver(
            self, selector: #selector(giveControlBack), name: UIApplication.didEnterBackgroundNotification,
            object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(cameBack), name: UIApplication.willEnterForegroundNotification,
            object: nil)
        network.pathUpdateHandler = { [weak self] path in
            DispatchQueue.main.async { self?.moved(to: path) }
        }
        network.start(queue: .main)
        NotificationCenter.default.addObserver(
            self, selector: #selector(bringDraftUp), name: UIResponder.keyboardDidShowNotification, object: nil)
        refresh()
        watch(terminal.model)
    }

    /// However the screen goes, its session thread ends with it.
    deinit {
        network.cancel()
        shared.leave()
    }

    // The host's screen, at reading size or whole.

    /// The host painted a screen of another size: it is sized for this phone again.
    private func fit(_ size: CGSize) {
        well.zoomScale = 1
        terminal.frame = CGRect(origin: .zero, size: size)
        well.contentSize = size
        painted = size
        (wellWidth, zoom, follows) = (0, .typed, true)
        view.setNeedsLayout()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        defer { if revealingOutcome { revealOutcome() } }
        if writing, draft.bounds.width > 0 {
            let tall = draft.sizeThatFits(CGSize(width: draft.bounds.width, height: .greatestFiniteMagnitude)).height
            let wanted = min(120, max(44, ceil(tall)))
            if preferredHeight.constant != wanted {
                preferredHeight.constant = wanted
                // Applied now: the terminal's room below is what this leaves, and a request
                // for another pass is lost inside this one.
                view.layoutIfNeeded()
            }
        }
        defer { reshape() }
        guard painted.width > 0 else { return }
        // First: in the page's very first pass, only this gives the well a width.
        let room = max(writing ? 88 : 160, room(for: well))
        guard well.bounds.width > 0, well.bounds.width != wellWidth || abs(room - wellRoom) > 0.5 else { return }
        (wellWidth, wellRoom) = (well.bounds.width, room)
        whole = min(1, wellWidth / painted.width)
        // Two fingers reach every size, and the whole screen where it is wider than the phone.
        well.minimumZoomScale = min(whole, TypeSize.steps.first! / typeUsed.points)
        well.maximumZoomScale = TypeSize.steps.last! / typeUsed.points
        well.zoomScale = zoom == .whole ? whole : 1
        settle()
        // As many of the rows above as this room shows.
        placeAbove()
    }

    /// A change of what the screen holds moves into place instead of jumping.
    private func glide() {
        view.setNeedsLayout()
        UIView.animate(
            withDuration: 0.3, delay: 0, usingSpringWithDamping: 0.9, initialSpringVelocity: 0,
            options: [.allowUserInteraction, .beginFromCurrentState]
        ) { self.view.layoutIfNeeded() }
    }

    /// The size of the type from now on, here and in every other terminal. The row and the
    /// column at the top left stay there.
    private func setType(_ size: TypeSize) {
        typeSize = size
        do { try store.keep(size) } catch { composing.say(machineStoreMessage(error)) }
        retype()
        UIAccessibility.post(notification: .announcement, argument: "\(Int(size.points)) points")
    }

    /// The column and the row at the top left, and how far into them. The margin around them has
    /// one size for every type.
    private var corner: CGPoint {
        let (at, cell, margin) = (well.contentOffset, terminal.model.cell, TerminalView.margin)
        return CGPoint(
            x: (at.x / well.zoomScale - margin) / cell.width, y: (at.y / well.zoomScale - margin) / cell.height)
    }

    /// Every screen that comes is painted in this size, or in the largest it can have.
    private func paint(in size: TypeSize) {
        drawing.withLock {
            terminal.model.use { Look.terminal(size.within(columns: $0, rows: $1)) as CTFont }
        }
    }

    /// Shows in the size that was set, as far as this screen can have it.
    private func retype() {
        let used = grid.map { typeSize.within(columns: $0.columns, rows: $0.rows) } ?? typeSize
        let corner = self.corner, stays = !follows
        paint(in: typeSize)
        if used != typeUsed {
            typeUsed = used
            aboveView.use(Look.terminal(used) as CTFont)
        }
        terminal.fit()
        (wellWidth, zoom, follows) = (0, .typed, !stays)
        view.setNeedsLayout()
        view.layoutIfNeeded()
        roomAbove()
        if stays {
            let (cell, margin) = (terminal.model.cell, TerminalView.margin)
            let (x, y) = (corner.x * cell.width + margin, corner.y * cell.height + margin)
            well.contentOffset = CGPoint(
                x: min(max(0, x), max(0, well.contentSize.width - well.bounds.width)),
                y: min(max(-well.contentInset.top, y), max(0, well.contentSize.height - well.bounds.height)))
            lookedAbove()
        }
        refresh()
    }

    @objc private func pressType(_ key: UIControl) {
        if let next = typeSize.stepped(key.tag) { setType(next) }
    }

    /// The keys above the command line, or beside it where the phone lies on its side.
    private func sideways() {
        let side = traitCollection.verticalSizeClass == .compact
        typing.axis = side ? .horizontal : .vertical
        typing.alignment = side ? .bottom : .fill
        // Not required: hidden, the row is to have no height at all.
        keysTall.priority = .required - 1
        keysTall.isActive = true
        keysWide.priority = .defaultHigh
        keysWide.isActive = side
    }
    private lazy var keysTall = keyRow.heightAnchor.constraint(equalToConstant: 44)
    private lazy var keysWide = keyRow.widthAnchor.constraint(equalTo: typing.widthAnchor, multiplier: 0.5)

    /// While this phone types, the terminal has the phone's shape, as it has a desktop's
    /// while that types: as many columns and rows as fill the room at the terminal's own
    /// type. Asked for once the layout rests, since every size redraws a full-screen
    /// program: a note and a taller draft cover rows for a while and change nothing.
    private func reshape() {
        guard composing.controller else { return asked = nil }
        guard shaping == nil else { return }
        shaping = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(150))
            guard let self else { return }
            shaping = nil
            guard composing.controller, composing.free, let shape, grid ?? (0, 0) != shape, asked ?? (0, 0) != shape
            else { return }
            // Not taken now, it is asked for with the next change of the screen.
            if (try? shared.act(.resize(shape.columns, shape.rows))) != nil { asked = shape }
        }
    }
    private var shaping: Task<Void, Never>?
    /// The shape last asked for with the control there is.
    private var asked: (columns: Int, rows: Int)?

    /// The phone's own columns and rows, within what a host takes.
    private var shape: (columns: Int, rows: Int)? {
        let cell = terminal.model.painter.cell, margin = 2 * TerminalView.margin
        let width = scroll.bounds.width - margin
        let height = scroll.bounds.height + preferredHeight.constant - 44 - margin
        guard cell.width > 0, cell.height > 0, width > 0, height > 0 else { return nil }
        return (min(160, max(20, Int(width / cell.width))), min(60, max(5, Int(height / cell.height))))
    }

    /// The well fills the room there is, so a tap anywhere in it types.
    private func settle() {
        guard painted.width > 0, wellRoom > 0 else { return }
        wellHeight?.constant = wellRoom
        view.layoutIfNeeded()
        // Where the well is shorter than the screen, the cursor's row is the one kept in
        // view, with the rows above it: that is where the work is.
        let rows = CGFloat(max(grid?.rows ?? 1, 1))
        let below = (TerminalView.margin + (painted.height - 2 * TerminalView.margin) * CGFloat(cursorRow + 2) / rows) * well.zoomScale
        let most = max(0, well.contentSize.height - well.bounds.height)
        if follows {
            reading = false
            if goal != nil { well.setContentOffset(well.contentOffset, animated: false) }
            goal = nil
        }
        // Once the person moved the screen, they chose where to look: only kept inside it.
        well.contentOffset = CGPoint(
            x: min(well.contentOffset.x, max(0, well.contentSize.width - well.bounds.width)),
            y: follows ? min(max(0, below - well.bounds.height), most) : min(well.contentOffset.y, most))
        columnsInView()
    }

    /// Marks which of the host's columns are in view, where some are not.
    private func columnsInView() {
        let width = painted.width * well.zoomScale
        guard width > 0 else { return }
        span.set(well.contentOffset.x / width, (well.contentOffset.x + well.bounds.width) / width)
        show(span, width > well.bounds.width + 1)
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard scrollView === well else { return }
        columnsInView()
        if well.isDragging || well.isDecelerating { lookedAbove() }
        placeAbove(moving: true)
    }

    func scrollViewDidEndScrollingAnimation(_ scrollView: UIScrollView) {
        guard scrollView === well else { return }
        // The end of a way that another key or more output has replaced is no arrival.
        if let goal, abs(goal - well.contentOffset.y) > 1 { return }
        goal = nil
        lookedAbove()
        placeAbove()
    }

    private func lookedAbove() {
        let now = well.contentOffset.y < -1
        // Back at the screen: it is followed again.
        if now { follows = false } else if reading { follows = true }
        reading = now
    }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        if scrollView === well { roomAbove() }
    }

    /// A pinch or a pan by hand: the size and the place are the person's from here.
    @objc private func handled(_ gesture: UIGestureRecognizer) {
        guard gesture.state == .began else { return }
        revealingOutcome = false
        if gesture === scroll.panGestureRecognizer { return }
        follows = false
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? {
        scrollView === well ? terminal : nil
    }

    func scrollViewDidEndZooming(_ scrollView: UIScrollView, with view: UIView?, atScale scale: CGFloat) {
        guard scrollView === well else { return }
        guard let size = TypeSize.left(
            at: scale * typeUsed.points, whole: whole < 1 ? whole * typeUsed.points : nil, fitting: fitting)
        else {
            zoom = .whole
            well.zoomScale = whole
            return settle()
        }
        // The size in use can be smaller than the one that was set: that stays set.
        if size == typeUsed { retype() } else { setType(size) }
    }

    /// The largest type in which every column of this screen is in view.
    private var fitting: TypeSize? {
        guard let columns = grid?.columns else { return nil }
        return TypeSize.steps.map(TypeSize.init).last { size in
            let cell = Painter(font: Look.terminal(size) as CTFont, scale: terminal.model.painter.scale).cell
            return CGFloat(columns) * cell.width + 2 * TerminalView.margin <= wellWidth
        }
    }

    /// A double tap: the whole screen, or reading size again where it was tapped.
    @objc private func closer(_ tap: UITapGestureRecognizer) {
        guard whole < 1 else { return }
        if well.zoomScale > whole {
            zoom = .whole
            well.setZoomScale(whole, animated: false)
            follows = true
        } else {
            let (at, size) = (tap.location(in: terminal), well.bounds.size)
            zoom = .typed
            well.zoom(to: CGRect(origin: CGPoint(x: at.x - size.width / 2, y: at.y - size.height / 2), size: size), animated: false)
            follows = false
        }
        settle()
        refresh()
    }

    /// A long press: the text of the screen as it is now, with the word under it selected.
    @objc private func held(_ press: UILongPressGestureRecognizer) {
        guard press.state == .began else { return }
        let (at, cell) = (press.location(in: terminal), terminal.model.cell)
        openText(at: .init(row: Int(((at.y - TerminalView.margin) / cell.height).rounded(.down)),
                           column: Int(((at.x - TerminalView.margin) / cell.width).rounded(.down))))
    }

    @objc private func openAllText() { openText(at: nil) }

    // A program that scrolls by itself.

    private static func typePresses() -> [Press] { presses([("A−", "Smaller text"), ("A+", "Larger text")]) }
    private static func turnPresses() -> [Press] { presses([("pg↑", "Scroll up"), ("pg↓", "Scroll down")]) }
    private static func presses(_ keys: [(shows: String, said: String)]) -> [Press] {
        keys.map { shows, said in
            let key = Press(shows, .key)
            key.said = said
            return key
        }
    }

    /// A finger that goes up or down is for the program, once the part of its screen that is
    /// out of view on that side has been reached.
    private func isForProgram(_ way: CGPoint) -> Bool {
        guard scrolls, composing.connected, abs(way.y) > abs(way.x) else { return false }
        let most = max(0, well.contentSize.height - well.bounds.height)
        return way.y > 0 ? well.contentOffset.y <= 0.5 : well.contentOffset.y >= most - 0.5
    }

    private func touchedRunway() {
        revealingOutcome = false
        turning.touched()
        let (at, cell) = (runway.panGestureRecognizer.location(in: terminal), terminal.model.cell)
        guard cell.width > 0, cell.height > 0, at.x.isFinite, at.y.isFinite else { return }
        turnedAt = (max(1, Int((at.x - TerminalView.margin) / cell.width) + 1),
                    max(1, Int((at.y - TerminalView.margin) / cell.height) + 1))
    }

    private func turned(_ points: CGFloat) {
        guard scrolls else { return }
        turning.turned(Double(points / max(1, rowHeight)))
        turn()
    }

    /// One press: a third of the screen, as many programs go three lines for each row.
    @objc private func pressTurn(_ key: UIControl) { turnPage(key.tag) }
    @discardableResult
    private func turnPage(_ way: Int) -> Bool {
        guard scrolls else { return pageAbove(way) }
        guard composing.connected, let grid else { return false }
        runway.stop()
        turning.touched()
        turnedAt = (grid.columns / 2 + 1, grid.rows / 2 + 1)
        turning.turned(Double(way * max(1, grid.rows / 3)))
        turn()
        return true
    }

    /// The rows above that can be reached: all, or without a connection those that were read
    /// where nothing is missing between them and the screen.
    private var reach: Int {
        composing.connected ? total : above.end == total ? above.rows.count : 0
    }

    private var rowHeight: CGFloat { terminal.model.cell.height * well.zoomScale }

    /// Gives the well room above the screen and shows what is in view there.
    private func roomAbove() {
        let room = CGFloat(reach) * rowHeight
        if abs(well.contentInset.top - room) > 0.5 {
            let at = well.contentOffset
            well.contentInset.top = room
            if well.contentOffset != at { well.contentOffset = at }
        }
        placeAbove()
    }

    private func placeAbove(moving: Bool = false) {
        let cell = terminal.model.cell
        let top = (well.contentOffset.y / well.zoomScale - TerminalView.margin) / cell.height
        // Only where a person has gone: UIKit moves the well for a moment too, while its
        // room or its size changes.
        guard reading, reach > 0, top < 0, let grid else { return aboveView.isHidden = true }
        let first = max(total - reach, total + Int(top.rounded(.down)))
        let last = min(total, first + Int((well.bounds.height / rowHeight).rounded(.up)) + 1)
        guard first < last else { return aboveView.isHidden = true }
        aboveView.isHidden = false
        aboveView.frame = CGRect(
            x: TerminalView.margin, y: TerminalView.margin + CGFloat(first - total) * cell.height,
            width: CGFloat(grid.columns) * cell.width, height: CGFloat(last - first) * cell.height)
        aboveView.show(
            (first..<last).map(above.row), columns: grid.columns, cell: cell, scale: terminal.model.scale)
        if moving { above.moved() }
        guard composing.connected, above.asks(from: first, of: total) else { return }
        shared.readAbove(from: max(0, first - 48), anew: above.rows.isEmpty)
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        guard scrollView === well else { return }
        goal = nil
    }

    private func pageAbove(_ way: Int) -> Bool {
        guard reach > 0 else { return false }
        let most = max(0, well.contentSize.height - well.bounds.height)
        let step = max(rowHeight, well.bounds.height - 2 * rowHeight)
        // From where the key before this one is still going: two make two pages.
        let y = min(most, max(-well.contentInset.top, (goal ?? well.contentOffset.y) + CGFloat(way) * step))
        // On the way back the rows stay until it has arrived.
        if y < -1 { (reading, follows) = (true, false) }
        head(for: y)
        return true
    }

    private func head(for y: CGFloat) {
        let moves = !UIAccessibility.isReduceMotionEnabled && abs(y - well.contentOffset.y) > 1
        goal = moves ? y : nil
        well.setContentOffset(CGPoint(x: well.contentOffset.x, y: y), animated: moves)
        // At the oldest row there is nowhere to go, but the person asked to.
        if !moves {
            lookedAbove()
            placeAbove(moving: true)
        }
    }

    /// More output puts rows above the screen. Who reads there goes on with the same ones.
    private func sawAbove(_ count: Int, sameWidth: Bool) {
        guard count != total || !sameWidth else { return }
        let grown = count - total
        total = count
        if !sameWidth || grown < 0 {
            // The host dropped its oldest rows, or the terminal was cleared: what was being
            // read is somewhere else, or gone.
            if reading {
                follows = true
                settle()
            }
        }
        let at = well.contentOffset
        roomAbove()
        if reading {
            let rows = CGFloat(grown) * rowHeight
            // A page on its way goes on, to the same rows; the way back still ends at the screen.
            let next = goal.map { $0 < -1 ? $0 - rows : $0 }
            if next != nil { well.setContentOffset(at, animated: false) }
            well.contentOffset = CGPoint(x: at.x, y: at.y - rows)
            if let next { head(for: next) }
        }
        if count == 0 || grown == count { refresh() }
    }

    private func turn() {
        let waited = composing.waiting
        composing.turn(&turning, column: turnedAt.column, row: turnedAt.row, act: shared.act)
        if composing.waiting != waited || !composing.goesWell { refresh() }
        // While control or a receipt is awaited, that event goes on with it (`take`).
        guard turning.owed != 0, composing.controller, composing.free, paying == nil else { return }
        paying = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(16))
            self?.paying = nil
            self?.turn()
        }
    }

    @discardableResult
    private func openText(at place: GridText.Place?) -> Bool {
        guard let navigation = navigationController, navigation.transitionCoordinator == nil,
              navigation.topViewController === self
        else { return false }
        let page = textPage(at: place)
        guard !page.reading.text.isEmpty else { return false }
        // As leaving the screen does, and before it slides away: nothing that waits for
        // control is sent while the terminal is out of sight. The draft stays.
        giveControlBack()
        if place != nil { UIImpactFeedbackGenerator(style: .medium).impactOccurred() }
        navigation.pushViewController(page, animated: true)
        return true
    }

    private func textPage(at place: GridText.Place?) -> TextController {
        let when = Reading.when(ended: composing.ended, old: isOld, time: (isOld ? lastLive : Date()).map(Look.time))
        // With the rows above it that were read.
        let whole = above.over(drawing.withLock { terminal.model.screen }, pressed: place?.row, of: total)
        let pressed = place.flatMap { place in whole.row.map { GridText.Place(row: $0, column: place.column) } }
        return TextController(Reading(whole.screen, at: pressed),
                              of: called, when: when, old: isOld ? oldness : nil, in: typeSize)
    }

    /// A screen from the session thread, on the main thread: its size and last lines.
    private func saw(
        columns: Int, rows: Int, cursorRow: Int, lines: [String], live: Bool, scrolls: Bool,
        above count: Int, sequence: Int
    ) {
        let sameWidth = grid?.columns == columns
        grid = (columns, rows)
        above.saw(sequence: sequence)
        sawAbove(count, sameWidth: sameWidth)
        if typeSize.within(columns: columns, rows: rows) != typeUsed {
            // It was painted in that already.
            terminal.fit()
            retype()
        }
        if scrolls != self.scrolls {
            self.scrolls = scrolls
            runway.on = scrolls
            refresh()
        }
        if cursorRow != self.cursorRow {
            self.cursorRow = cursorRow
            if follows { settle() }
        }
        // A last-seen frame need not be the last frame we painted live.
        lastLive = live ? Date() : nil
        well.accessibilityValue = Listing.tail(lines, most: 3).joined(separator: "\n")
    }

    // Leaving and coming back.

    /// The way back from the draft is the terminal; from the terminal, the screen before.
    override func wayBack() {
        guard writing else { return super.wayBack() }
        // As leaving the screen does: what waits for control is dropped, control goes
        // back and listening stops, so nothing lands in or leaves a draft out of sight.
        giveControlBack()
        writing = false
        view.endEditing(true)
        follows = true
        refresh()
        glide()
    }

    /// The page this terminal was opened from has other terminals now: which one this is,
    /// and where a swipe leads, may have changed.
    func roundChanged() {
        if isViewLoaded { refresh() }
    }

    @objc private func swiped(_ swipe: UISwipeGestureRecognizer) {
        turn(to: swipe.direction == .left ? 1 : -1)
    }

    /// Goes to the terminal `step` places on. This one is left as by its way back, so
    /// control goes back; a draft or a line on its way is not left by a swipe.
    @discardableResult
    func turn(to step: Int) -> Bool {
        guard let navigation = navigationController, navigation.transitionCoordinator == nil,
              navigation.topViewController === self
        else { return false }
        guard (draft.text ?? "").isEmpty, composing.sending == nil, !composing.needsDeliveryReview else {
            composing.say("Finish with this line before you go to another terminal.")
            refresh()
            return false
        }
        guard let stop = round().next(step, from: here) else { return false }
        let next = WatchController(stop, store: store, route: route, round: round, lost: lost)
        let slide = CATransition()
        slide.duration = 0.28
        slide.timingFunction = CAMediaTimingFunction(name: .easeOut)
        if UIAccessibility.isReduceMotionEnabled {
            slide.type = .fade
        } else {
            (slide.type, slide.subtype) = (.push, step > 0 ? .fromRight : .fromLeft)
        }
        navigation.view.layer.add(slide, forKey: nil)
        navigation.setViewControllers(navigation.viewControllers.dropLast() + [next], animated: false)
        UISelectionFeedbackGenerator().selectionChanged()
        return true
    }

    @objc private func typeHere() {
        // As anywhere on the phone, a tap on what still runs on only stops it.
        if runway.stop() { return }
        if !over { startWriting() }
    }

    @objc private func takeItOver() {
        composing.takeOver(act: shared.act)
        refresh()
    }

    @objc private func startWriting() {
        composing.takeControl(act: shared.act)
        guard !writing else {
            refresh()
            return _ = draft.becomeFirstResponder()
        }
        writing = true
        follows = true
        refresh()
        glide()
        draft.becomeFirstResponder()
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        // Another terminal can have set it meanwhile.
        let kept = store.typeSize(usual: Look.usualType)
        if kept != typeSize {
            typeSize = kept
            retype()
        }
        refresh()
    }

    /// Going back starts here, before the screen slides away: what waits for control is
    /// dropped now, so a grant that lands during the slide sends nothing. A swipe that
    /// is let go again has still dropped it, and says so.
    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        if isMovingFromParent { giveControlBack() }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        dictation.stop()
        if isMovingFromParent { shared.leave() }
    }

    /// Back in front, or "Try now": a wait before the next try to connect ends now.
    @objc private func cameBack() {
        shared.hurry()
    }

    /// Another Wi-Fi, or none and the mobile network: a connection seldom outlives that,
    /// and nothing tells it so. The first path is only the one there is.
    private func moved(to path: NWPath) {
        defer { self.path = path }
        if let before = self.path, before != path { shared.move() }
    }

    /// Closing the app or locking the phone: control goes back and listening stops. A
    /// system question over the app, or Control Center, is not leaving.
    @objc private func giveControlBack() {
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening. Read the draft before you send it.")
        }
        composing.left(act: shared.act)
        refresh()
    }

    /// Nothing can be typed into it any more, whatever is still shown of it.
    private var over: Bool { composing.ended || composing.gone }
    /// Seen once and not live now: what is shown is an old screen.
    private var isOld: Bool { !composing.connected && !composing.ended && grid != nil }
    private var oldness: String {
        guard let lastLive else { return "This screen is not live; the program may have moved on." }
        return "This is the screen as it was at \(Look.time(lastLive)); the program may have moved on."
    }

    private func refresh() {
        let role: Role = composing.controller ? .controller : .observer
        let model = terminal.model
        if model.role != role {
            let failed = drawing.withLock {
                model.role = role
                return model.paintFailed
            }
            if failed {
                shared.open(nil)
                composing.lostDisplay()
            }
            announceControl(composing.connected || composing.ended ? composing.status : "Control lost. Read only.")
        }
        // Nothing is left to type into and no draft to keep: the keyboard goes as well.
        if over, writing, (draft.text ?? "").isEmpty {
            writing = false
            follows = true
            draft.resignFirstResponder()
        }
        let live = composing.connected
        let old = isOld
        back(to: writing ? "Terminal" : backName)
        terminal.alpha = old ? 0.5 : 1
        // The bar has one line; what went wrong can take more, so it is said here whole.
        let trouble = !live && !composing.ended && (composing.again != nil || composing.gaveUp || composing.gone)
        var said = [trouble || old ? "\(composing.status)." : ""]
        if old { said.append(oldness) }
        stale.text = said.joined(separator: " ")
        show(stale, trouble || old)
        show(keyRow, writing && !over)
        show(enter, writing && !over)
        roomAbove()
        let turns = (scrolls || total > 0) && live
        (turnKeys + turnBeside).forEach { $0.isHidden = !turns }
        beside.isHidden = writing
        well.accessibilityCustomActions = [
            UIAccessibilityCustomAction(name: "Read and copy the text") { [weak self] _ in self?.openText(at: nil) ?? false }
        ] + (turns ? [("Scroll up", -1), ("Scroll down", 1)] : []).map { name, way in
            UIAccessibilityCustomAction(name: name) { [weak self] _ in self?.turnPage(way) ?? false }
        }
        // A draft outlives its terminal, so that it can be copied.
        show(typing, !over || !(draft.text ?? "").isEmpty)
        hint.isHidden = writing || !(draft.text ?? "").isEmpty
        show(retry, composing.again != nil)
        show(takeOver, composing.canTakeOver)
        // While it runs, the way to the text is among the keys, or a long press.
        show(ending, composing.ended && grid != nil)
        let warning = visit.error.map { "Could not save the last-terminal shortcut. \(machineStoreMessage($0))" }
        // Over a draft or under a finger that scrolls, what the terminal shows anyway would
        // only push it about.
        let message = (writing || composing.waiting == .control) && composing.goesWell ? "" : composing.outcome
        outcome.text = warning.map { message.isEmpty ? $0 : "\(message)\n\($0)" } ?? message
        show(outcome, !message.isEmpty || warning != nil)
        // What is shown changed, so the room for the terminal may have: measured again.
        view.setNeedsLayout()

        let empty = (draft.text ?? "").isEmpty
        type.isEnabled = composing.ready && !empty
        // While a line is on its way, Return is held for the next one (`runLine`).
        enter.isEnabled = composing.connected
        enter.said = empty ? "Press Return in the terminal" : "Run the draft"
        keyButtons.forEach { $0.isEnabled = composing.ready }
        for key in typeKeys + typeBeside { key.isEnabled = typeSize.stepped(key.tag) != nil }
        // Speaking only fills the draft, so it needs no connection and no control. Not
        // while something is on its way: its text is still in the draft.
        mic.isEnabled = dictation.isListening || (composing.sending == nil && [nil, .control].contains(composing.waiting))
        mic.text = dictation.isListening ? "stop" : "mic"
        mic.said = dictation.isListening ? "Stop listening" : "Speak into the draft"

        // The bar stays while the page scrolls under it, so it always names the terminal
        // the text goes to. Its mode, which is never shortened, says who has control,
        // also after a send that may not have arrived.
        let uncertain = composing.needsDeliveryReview
        let mode = composing.ended ? "Ended" : composing.gone ? "Gone" : old ? "Not live" : composing.gaveUp ? "Failed" : !live ? "Wait"
            : composing.controller ? "Write" : writing ? "Read only" : "Live"
        let round = self.round()
        bar.ways = [("Next terminal", 1), ("Previous terminal", -1)].filter { round.next($0.1, from: here) != nil }.map { name, step in
            UIAccessibilityCustomAction(name: name) { [weak self] _ in self?.turn(to: step) ?? false }
        }
        let words: [String]
        // What went wrong is in the note, once. The bar keeps saying which terminal this is.
        if live || trouble || old || (writing && uncertain) {
            words = Self.targets(called, on: on, place: round.place(of: here),
                                 warning: uncertain ? "Uncertain · " : composing.ready || !live ? "" : "Sending · ")
        } else if uncertain {
            words = Self.uncertainWords
        } else {
            words = [composing.ended ? "Final screen · read only" : composing.status]
        }
        bar.set(mode, firstOf: words, attention: uncertain || old || composing.gaveUp || composing.gone,
                strong: words.count > 1 ? Listing.plain(called, most: 24) : "", typing: composing.controller)
    }

    private static let uncertainWords = ["Delivery uncertain", "Uncertain"]

    /// Ways to say where the draft goes, from the fullest to the shortest. The
    /// terminal's name is never left out, nor is a warning before it.
    private static func targets(_ name: String, on address: String, place: String? = nil, warning: String = "") -> [String] {
        func short(_ text: String, _ most: Int) -> String {
            let whole = Listing.plain(text, most: most + 1)
            return whole.count > most ? whole.prefix(most - 1) + "…" : whole
        }
        var found = ["\(warning)\(short(name, 24)) on \(Listing.ends(address, most: 28))"]
        found.append("\(warning)\(short(name, 14)) on \(Listing.ends(address, most: 18))")
        // Which one of several it is, while there is room: where a swipe leads is seen there.
        if let place { found = found.map { "\($0) · \(place)" } + found }
        found += [14, 10, 7].map { "\(warning)\(short(name, $0))" }
        // The largest text on the narrowest phone: a warning takes a line of its own.
        found += [14, 10, 7, 4, 2].map { "\(warning)\(warning.isEmpty ? "" : "\n")\(short(name, $0))" }
        return found
    }

    /// Keep the start of a new receipt in view through keyboard and rotation
    /// layout changes, or the end of what was said after a warning. A pan returns
    /// control to the reader.
    private func revealOutcome() {
        guard !outcome.text.isEmpty, scroll.bounds.height > 0 else { return }
        scroll.layoutIfNeeded()
        var rect = outcome.convert(outcome.bounds, to: scroll)
        // With what can be done about it.
        if composing.canTakeOver { rect = rect.union(takeOver.convert(takeOver.bounds, to: scroll)) }
        let end = rect.maxY - scroll.bounds.height
        let y = max(0, composing.addsToWarning ? end : min(rect.minY, end))
        if !scroll.bounds.contains(rect), abs(y - scroll.contentOffset.y) > 0.5 {
            scroll.setContentOffset(CGPoint(x: 0, y: y), animated: false)
        }
    }

    private func reportOutcome() {
        guard !composing.outcome.isEmpty, composing.sending == nil, composing.waiting == nil else { return }
        revealingOutcome = !(writing && composing.goesWell)
        view.setNeedsLayout()
        UIAccessibility.post(notification: .announcement, argument: composing.outcome)
    }

    /// What the way back calls the screen before this one.
    private var backName: String {
        guard let stack = navigationController?.viewControllers, let at = stack.firstIndex(of: self), at > 0
        else { return "Kajo" }
        return (stack[at - 1] as? Page)?.name ?? "Back"
    }

    private static func freshID() -> UInt64 {
        UInt64.random(in: 1...(1 << 53))
    }

    /// One thing to send, and what follows once it is written. What is heard after it
    /// would land in the next draft unasked, so listening stops.
    private func ask(_ intent: Composing.Intent, then next: Composing.Intent? = nil) {
        guard composing.ready else { return }
        dictation.stop()
        revealingOutcome = false
        var admitted = false
        composing.ask(intent, then: next, id: WatchController.freshID()) { [shared] action in
            try shared.act(action)
            admitted = true
        }
        refresh()
        if !admitted, !composing.goesWell { reportOutcome() }
    }

    /// The keyboard is up, or the draft grew.
    @objc private func bringDraftUp() {
        guard writing else { return }
        // The command line grew or the keyboard came: the terminal takes what is left.
        view.setNeedsLayout()
    }

    /// Every change of the draft comes by here, whatever made it: a key, a paste, undo.
    func textStorage(
        _ storage: NSTextStorage, didProcessEditing edited: NSTextStorage.EditActions, range: NSRange,
        changeInLength delta: Int
    ) {
        if edited.contains(.editedCharacters) { composing.changed(from: range.location) }
    }

    func textViewDidBeginEditing(_ textView: UITextView) {
        startWriting()
    }

    func textViewDidChange(_ textView: UITextView) {
        composing.edited()
        bringDraftUp()
        // What is heard next would replace what was just typed: typing ends listening.
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening: you typed. Read the draft before you send it.")
        }
        refresh()
    }

    /// The draft and then Return, or Return alone where there is no draft.
    @objc private func runLine() {
        guard composing.ready else {
            composing.hold()
            return refresh()
        }
        let text = draft.text ?? ""
        text.isEmpty ? ask(.enter) : sendDraft(then: .enter)
    }

    /// The draft without Return: an answer of one key, or the start of a line.
    @objc private func typeText() {
        sendDraft(then: nil)
    }

    private func sendDraft(then next: Composing.Intent?) {
        let text = draft.text ?? ""
        let breaks = Composing.lineBreaks(in: text)
        guard breaks > 0 else { return ask(.text(text), then: next) }
        // A paste can hold commands nobody read: none runs unasked (docs/mobile-companion.md).
        let alert = UIAlertController(
            title: "This draft has line breaks",
            message: "It has \(breaks) line break\(breaks == 1 ? "" : "s"), and each would press Return in the "
                + "terminal. Take them out, then run it.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Edit the draft", style: .cancel))
        present(alert, animated: true)
    }

    /// Speech goes into the draft and stays there: only a tap or Return sends anything.
    @objc private func toggleMic() {
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening. Read the draft before you send it.")
            return refresh()
        }
        spokenAfter = draft.text ?? ""
        composing.say(
            Dictation.hearsEnglishInstead
                ? "Listening on this phone only, as English: it cannot recognize your language here…"
                : "Listening on this phone only…")
        dictation.start(
            heard: { [weak self] text in
                guard let self else { return }
                let gap = self.spokenAfter.isEmpty || self.spokenAfter.hasSuffix(" ") ? "" : " "
                self.draft.text = self.spokenAfter + gap + text
                self.refresh()
            },
            ended: { [weak self] refusal in self?.stoppedListening(refusal) })
        refresh()
    }

    private func stoppedListening(_ refusal: Dictation.Refusal?) {
        composing.say(refusal?.why ?? "Stopped listening. Read the draft before you send it.")
        refresh()
        // The reason can be below the keyboard, and the button alone looks broken.
        if refusal != nil { reportOutcome() }
    }

    @objc private func pressKey(_ button: UIControl) {
        let key = Composing.keys[button.tag]
        let intent = Composing.Intent.key(name: key.name, said: key.said)
        // The shell completes what it has, so it gets the draft first.
        if intent == Composing.tab, !(draft.text ?? "").isEmpty { return sendDraft(then: intent) }
        ask(intent)
    }

    /// An event from the session thread, on the main thread.
    private func take(_ event: SessionEvent) {
        if event.kind == .earlier {
            above.take(event.raw, columns: grid?.columns ?? 0)
            // What is in view decides whether to ask on, also after an answer that came too
            // late: the terminal had printed again.
            if event.raw["status"] as? String != "unavailable" { placeAbove() }
            return
        }
        let previous = composing.outcome
        let left = composing.take(
            event, draft: draft.text ?? "", inFront: UIApplication.shared.applicationState != .background,
            id: WatchController.freshID(), act: shared.act)
        if let left, left != draft.text { draft.text = left }
        if event.reason == .gone, composing.gone { lost(here) }
        // The keys go with the terminal, and the way to stop listening is one of them.
        if over, dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening: the terminal ended.")
        }
        // Opening a route is only an attempt. Remember the first usable
        // screen, not an unsuccessful visit or each automatic reattachment.
        if event.kind == .screen, composing.connected || composing.ended,
            !shared.isGone, !isMovingFromParent {
            visit.record(in: store, machine: machine, handle: handle, name: called)
        }
        // The session is over: its thread waits to hear whether to attach again.
        if event.kind == .disconnected || event.kind == .failed {
            shared.turn.decide(composing.again)
        }
        refresh()
        if composing.outcome != previous { reportOutcome() }
        if composing.takeHeld() { runLine() }
        if turning.owed != 0 { turn() }
        reshape()
    }

    /// The session thread is about to attach again.
    private func trying() {
        visit.reconnecting()
        composing.trying()
        refresh()
    }

    /// Watches the terminal until this screen is left. The session thread holds the screen
    /// only weakly, so it never keeps one alive that was left.
    private func watch(_ model: ScreenModel) {
        let (route, machine) = (self.route, self.machine)
        shared.watch(
            handle, route: { try route(machine) }, model: model, drawing: drawing,
            take: { [weak self] in self?.take($0) },
            saw: { [weak self] screen, lines in
                self?.saw(
                    columns: screen.columns, rows: screen.rows, cursorRow: screen.cursorY, lines: lines,
                    live: screen.live, scrolls: screen.scrolls, above: screen.above,
                    sequence: screen.sequence)
            },
            trying: { [weak self] in self?.trying() })
    }
}

/// The most pixels that were painted at once, seen on the painting thread.
private final class Most: @unchecked Sendable {
    private let lock = NSLock()
    private var most: CGFloat = 0
    var pixels: CGFloat { lock.withLock { most } }
    func saw(_ pixels: CGFloat) { lock.withLock { most = max(most, pixels) } }
}

/// The draft's editor. The keyboard's Return runs the line, and on an empty draft Backspace
/// is for the line in the terminal.
private final class CommandLineView: UITextView {
    var run: () -> Void = {}
    var nothingToDelete: () -> Void = {}

    /// A key comes this way and a paste does not, so a pasted line break only changes the
    /// draft. So does one that was spoken, or that ends the choice of a character.
    override func insertText(_ text: String) {
        guard text == "\n", markedTextRange == nil, textInputMode?.primaryLanguage != "dictation" else {
            return super.insertText(text)
        }
        run()
    }

    override func deleteBackward() {
        text.isEmpty ? nothingToDelete() : super.deleteBackward()
    }
}

#if targetEnvironment(simulator)
// The live regression drives this controller, not the self-test's separate
// event loop. The host presents a blank, non-echoing PTY with one cursor.
extension WatchController {
    /// For the check of the page of all work (Home.swift).
    var isLive: Bool { composing.connected }
    var hasControl: Bool { composing.controller }
    func writeForCheck() { startWriting() }
    /// For the live check: the text of the screen, with the pressed word selected, copied
    /// both ways, and back to the terminal as it was. What waited for control is not sent.
    func checkText(_ wait: (String, () -> Bool) async throws -> Void) async throws {
        // The session thread replaces both while it paints.
        let rows = { self.drawing.withLock { self.terminal.model.rows } }
        let starts = { rows().firstIndex { $0.first?.isLetter == true } }
        try await wait("some text") { starts() != nil }
        try await wait("a free line") { self.composing.ready }
        composing.ask(.text("not while reading"), id: .random(in: 1...UInt64.max), act: shared.act)
        guard composing.waiting != nil else { throw Failure(why: "Nothing waits for control: \(composing.outcome)") }
        guard let row = starts(), let line = Optional(rows()[row]),
              openText(at: .init(row: row, column: 0)), let page = navigationController?.topViewController as? TextController
        else { throw Failure(why: "The text did not open: \(rows())") }
        let unsent = "Not sent: you left before control was granted."
        guard composing.waiting == nil, composing.sending == nil, !composing.controller, composing.outcome == unsent else {
            throw Failure(why: "A line still waits behind the text: \(composing.outcome)")
        }
        try await wait("the pressed word") { page.words.selectedRange.length > 0 }
        let (shown, word) = (page.words.text as NSString, page.words.selectedRange)
        guard line.hasPrefix(shown.substring(with: word)), shown as String == page.reading.text, page.old == nil else {
            throw Failure(why: "The text is not the screen's: \(shown)")
        }
        for (part, says) in [(word, "Copy selected"), (NSRange(location: 0, length: 0), "Copy all")] {
            page.words.selectedRange = part
            try await wait("the button to say \(says)") { page.take.text == says }
            page.take.sendActions(for: .touchUpInside)
            guard UIPasteboard.general.string == page.reading.copied(part.length > 0 ? part : nil) else {
                throw Failure(why: "\(says): \(UIPasteboard.general.string ?? "")")
            }
        }
        page.wayBack()
        try await wait("the terminal again") {
            self.navigationController?.topViewController === self && self.navigationController?.transitionCoordinator == nil
        }
        guard composing.connected, composing.outcome == unsent, !rows().contains(where: { $0.contains("not while") }) else {
            throw Failure(why: "After reading the text: \(composing.outcome), \(rows())")
        }
    }

    var waysOffered: [String] { bar.ways.map(\.name) }
    var opened: String { handle }
    var draftForCheck: String {
        get { draft.text ?? "" }
        set { draft.text = newValue }
    }

    static func probe(in window: UIWindow, arguments a: [String]) {
        guard a.count == 8 else { exit(2) }
        let machine = Machine(address: a[3], user: a[4], hostKey: a[6])
        let suite = "kajo.watch.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else { exit(2) }
        let store = machineStore(defaults: defaults)
        func terminal(key: String) -> WatchController {
            let route = ["address": a[3], "user": a[4], "key_file": a[5], "host_key": key, "command": a[7]]
            let stop = Stop(machine: machine, on: Listing.machine(machine.address), handle: a[2], name: "Cursor")
            let page = WatchController(stop, store: store, route: { _ in route })
            return page
        }
        func terminal() -> WatchController { terminal(key: a[6]) }
        Task { @MainActor in
            do {
                defer { defaults.removePersistentDomain(forName: suite) }
                try store.pin(machine)
                try store.keepLast(machine, handle: "previous", name: "Previous")
                if a[1] == "--stall-probe" {
                    try await checkStalls(in: window, answers: a[5], terminal)
                    // The same machine, pinned with a key that differs in one letter.
                    var other = Array(a[6].split(separator: " ")[1])
                    other[other.count - 10] = other[other.count - 10] == "A" ? "B" : "A"
                    try await terminal(key: "ssh-ed25519 " + String(other)).checkRefusedKey(in: window)
                    fputs("stall: passed\n", stderr)
                    exit(0)
                }
                let page = terminal()
                window.rootViewController = page
                page.loadViewIfNeeded()
                // Still in the same main-thread turn: no screen could have been delivered.
                guard try store.last()?.last.handle == "previous" else {
                    throw Failure(why: "Opening a terminal replaced the shortcut before its first screen")
                }
                if a[1] == "--above-probe" {
                    try await page.checkAbove(answers: a[5])
                    fputs("above: passed\n", stderr)
                    exit(0)
                }
                if a[1] == "--scroll-probe" {
                    try await page.checkScroll(answers: a[5])
                    fputs("scroll: passed\n", stderr)
                    exit(0)
                }
                try await page.checkControl(released: a[5] + ".released")
                fputs("watch: passed\n", stderr)
            } catch {
                fputs("watch: failed \(error)\n", stderr)
                exit(1)
            }
            exit(0)
        }
    }

    /// A finger and the keys over a program that scrolls by itself, and then over the shell
    /// it leaves. The test compares what is said here with what the program got.
    private func checkScroll(answers: String) async throws {
        func wait(_ what: String, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(12))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(composing.status), \(composing.outcome)")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        func tell(_ word: String, _ more: String) async throws {
            fputs("scroll: \(word) \(more)\n", stderr)
            try await wait("the test to look at the \(word)") {
                FileManager.default.fileExists(atPath: "\(answers).\(word)")
            }
        }
        /// As UIKit tells it: a finger that comes down and goes this many rows.
        func drag(_ rows: CGFloat) {
            runway.scrollViewWillBeginDragging(runway)
            runway.contentOffset.y += rows * rowHeight
            runway.scrollViewDidEndDragging(runway, willDecelerate: false)
        }
        let (down, sideways) = (CGPoint(x: 40, y: 300), CGPoint(x: 300, y: 40))
        try await wait("the program's screen") { composing.connected && scrolls }
        view.layoutIfNeeded()
        guard isForProgram(down), !isForProgram(sideways) else {
            throw Failure(why: "Which way is the program's: \(isForProgram(down)), \(isForProgram(sideways))")
        }
        guard !beside.isHidden, (typeBeside + turnBeside).allSatisfy({ !$0.isHidden && $0.bounds.width >= 44 && $0.bounds.height >= 44 }) else {
            throw Failure(why: "No keys to scroll with beside the line: \(turnBeside.map(\.bounds))")
        }
        guard well.accessibilityCustomActions?.map(\.name) == ["Read and copy the text", "Scroll up", "Scroll down"] else {
            throw Failure(why: "VoiceOver cannot scroll")
        }
        // The finger's recognizer is on the well and still asks the runway which way is its.
        let (pan, takes) = (runway.panGestureRecognizer, runway.takes)
        var asked = 0
        for answer in [true, false] {
            runway.takes = { _ in asked += 1; return answer }
            guard pan.view === well, pan.delegate?.gestureRecognizerShouldBegin?(pan) == answer else {
                throw Failure(why: "A finger is the program's whichever way it goes")
            }
        }
        runway.takes = takes
        guard asked == 2, pan.isEnabled, runway.contentSize.width > runway.bounds.width else {
            throw Failure(why: "The runway was asked \(asked) times, or not about every way")
        }
        drag(-3.5)
        guard composing.waiting == .control, turning.owed == -3 else {
            throw Failure(why: "A finger did not ask for control: \(turning.owed) rows, \(composing.outcome)")
        }
        try await wait("the finger's rows to go") { composing.controller && turning.owed == 0 }
        guard !draft.isFirstResponder, composing.outcome.isEmpty else {
            throw Failure(why: "Scrolling opened the keyboard or said \(composing.outcome)")
        }
        try await tell("finger", "\(turnedAt.column);\(turnedAt.row)")
        try await wait("the phone's shape") { hasItsShape }
        guard let grid else { throw Failure(why: "No screen") }
        pressTurn(turnBeside[1])
        try await wait("the key's rows to go") { turning.owed == 0 }
        try await tell("key", "\(grid.columns / 2 + 1);\(grid.rows / 2 + 1);\(grid.rows / 3)")
        try await wait("the shell") { !scrolls }
        view.layoutIfNeeded()
        guard (turnBeside + turnKeys).allSatisfy(\.isHidden), !isForProgram(down), !pan.isEnabled else {
            throw Failure(why: "The ways to scroll stay for a shell")
        }
        drag(-3)
        pressTurn(turnBeside[0])
        guard turning.owed == 0 else { throw Failure(why: "A shell is owed \(turning.owed) rows") }
        ask(.key(name: "escape", said: "Escape"))
        try await wait("the key to go") { composing.free && composing.outcome.contains("Escape") }
        try await Task.sleep(for: .milliseconds(300))
    }

    /// While rows above the screen are read, `top` the first: the size of the type changes with
    /// a key and with two fingers, the next terminal has it too, and the row that was the first
    /// then, or when the fingers let go, stays that.
    private func checkType(top: () -> Int?) throws {
        let usual = typeSize
        var row = corner.y
        let first = (top() ?? 0) - Int(row.rounded(.down))
        func expect(_ size: TypeSize?, _ what: String) throws {
            view.layoutIfNeeded()
            let cell = Painter(font: Look.terminal(typeUsed) as CTFont, scale: UIScreen.main.scale).cell
            guard let size, typeSize == size, typeUsed == size, store.typeSize(usual: 1) == size,
                  terminal.model.cell == cell, well.zoomScale == 1, abs(rowHeight - cell.height) < 0.01,
                  painted.width == terminal.model.painted!.size.width + 2 * TerminalView.margin, reading,
                  // A display has no finer place than one pixel.
                  abs(corner.y - row) < 0.1, top() == first + Int(corner.y.rounded(.down))
            else {
                throw Failure(why: "\(what): \(typeSize), not \(size?.points ?? 0), at \(well.zoomScale), \(painted), "
                    + "row \(corner.y), not \(row), as \(top() ?? 0) from \(first)")
            }
        }
        pressType(typeKeys[1])
        try expect(usual.stepped(1), "A key for larger type")
        pressType(typeKeys[0])
        pressType(typeKeys[0])
        try expect(usual.stepped(-1), "A key for smaller type")
        // Two fingers let go between two steps.
        well.zoomScale = 17.8 / typeUsed.points
        row = corner.y
        scrollViewDidEndZooming(well, with: terminal, atScale: well.zoomScale)
        try expect(TypeSize(18), "Two fingers")
        // As far as all columns are in view, and as far as they go. Where a step makes them fit,
        // it is that one, and remembered. Else it is the whole width, and that is not.
        let fits = fitting != nil
        for far in [false, true] {
            setType(TypeSize(18))
            view.layoutIfNeeded()
            guard whole < 1 else { throw Failure(why: "Not wider than the phone: \(painted.width)") }
            well.zoomScale = far ? 0.01 : whole
            // The fingers hold the first row, so that no row comes into view that is not here yet.
            well.contentOffset.y = (row * terminal.model.cell.height + TerminalView.margin) * well.zoomScale
            scrollViewDidEndZooming(well, with: terminal, atScale: well.zoomScale)
            view.layoutIfNeeded()
            guard painted.width * well.zoomScale < well.bounds.width + 1,
                  fits ? well.zoomScale == 1 && typeSize.points < 18 && (!far || typeSize == TypeSize(8))
                    : typeSize == TypeSize(18) && painted.width * well.zoomScale > well.bounds.width - 1,
                  typeUsed == typeSize, store.typeSize(usual: 1) == typeSize
            else {
                throw Failure(why: "Not all columns: \(painted.width) at \(well.zoomScale) in \(well.bounds.width), "
                    + "\(typeSize), a step fits: \(fits)")
            }
            // And no larger one makes them fit.
            if fits, !far {
                setType(typeSize.stepped(1)!)
                view.layoutIfNeeded()
                guard whole < 1 else { throw Failure(why: "\(typeSize) would have done") }
            }
        }
        setType(usual)
        try expect(usual, "The size from before")
    }

    /// A shell that has printed `row 1` to `row 300`: they are read above the screen, stay
    /// where they are while it prints more, and typing goes back to the screen.
    private func checkAbove(answers: String) async throws {
        func wait(_ what: String, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(12))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(composing.status), \(total) above, \(above.start) to "
                        + "\(above.end) known, at \(well.contentOffset), in view \(aboveView.lines), then "
                        + "\(drawing.withLock { terminal.model.rows })")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        func number(_ line: String) -> Int? { line.hasPrefix("row ") ? Int(line.dropFirst(4)) : nil }
        /// What is in view above the screen: rows that follow each other, none missing.
        func whole() -> [Int]? {
            guard !aboveView.isHidden, !aboveView.lines.isEmpty else { return nil }
            let rows = aboveView.lines.compactMap(number)
            guard rows.count == aboveView.lines.count, zip(rows, rows.dropFirst()).allSatisfy({ $1 == $0 + 1 }) else { return nil }
            return rows
        }
        // A screen that comes before the page was laid out for the first time has its size
        // after that one pass: nothing asks for another.
        fit(CGSize(width: 680, height: 452))
        view.layoutIfNeeded()
        guard well.bounds.width > 0, wellWidth == well.bounds.width, self.whole == well.bounds.width / 680 else {
            throw Failure(why: "Not sized in the first pass: \(well.bounds.size), whole at \(self.whole)")
        }
        func onScreen() -> Int? { drawing.withLock { terminal.model.rows }.first.flatMap(number) }
        try await wait("the shell's rows") { composing.connected && total > 200 }
        view.layoutIfNeeded()
        guard !beside.isHidden, turnBeside.allSatisfy({ !$0.isHidden }), !scrolls, aboveView.isHidden, above.rows.isEmpty else {
            throw Failure(why: "Before anybody looks: \(above.rows.count) rows were read")
        }
        let shape = grid?.columns
        pressTurn(turnBeside[0])
        try await wait("a page above") { goal == nil && whole() != nil }
        let page = well.contentOffset.y
        // All that is in view of them belongs right above the screen's first row.
        let edge = above.row(total - 1)?.first?.text
        guard let edge, let last = number(edge), onScreen() == last + 1 else {
            throw Failure(why: "Between \(edge ?? "nothing") and \(onScreen() ?? 0) rows are missing")
        }
        // Two keys at once are two pages, and the end of the first way is not the way back.
        for _ in 0..<2 { pressTurn(turnBeside[0]) }
        try await wait("two more pages") { goal == nil && whole() != nil }
        guard whole() != nil, reading, !follows, abs(well.contentOffset.y - 3 * page) < 2 else {
            throw Failure(why: "Two more pages: at \(well.contentOffset.y) after \(page), \(aboveView.lines)")
        }
        try checkType(top: { aboveView.lines.first.flatMap(number) })
        guard let before = whole() else { throw Failure(why: "Not all rows: \(aboveView.lines)") }
        let (had, place) = (total, terminal.convert(aboveView.frame.origin, to: view))
        fputs("above: reading\n", stderr)
        try await wait("more output") { total >= had + 50 }
        try await Task.sleep(for: .milliseconds(300))
        // The same rows at the same place, then those that were still on the screen before.
        let moved = terminal.convert(aboveView.frame.origin, to: view)
        guard let now = whole(), now.starts(with: before), abs(moved.y - place.y) < 1 else {
            throw Failure(why: "Output moved \(before) at \(place) to \(aboveView.lines) at \(moved)")
        }
        // To the oldest: there is an end, and a dot is never what stays.
        for _ in 0..<60 where well.contentOffset.y > -well.contentInset.top + 1 {
            pressTurn(turnBeside[0])
            try await Task.sleep(for: .milliseconds(350))
        }
        try await wait("the oldest rows") {
            above.start == 0 && !aboveView.isHidden && !aboveView.lines.contains(AboveView.missing[0].text)
        }
        try await wait("the newest rows") { above.end == total }
        let text = textPage(at: nil).reading.text
        guard let first = text.range(of: "row 1\n"), let last = text.range(of: "row 350"), first.upperBound < last.lowerBound,
              text.components(separatedBy: "\n").compactMap(number) == Array(1...350) else {
            throw Failure(why: "The text page has other rows: \(text.prefix(300))")
        }
        let fifth = textPage(at: .init(row: 4 - total, column: 4)).reading
        guard let word = fifth.word, (fifth.text as NSString).substring(with: word) == "5" else {
            throw Failure(why: "Not the word that was pressed: \(String(describing: fifth.word))")
        }
        guard !composing.controller, composing.waiting == nil, grid?.columns == shape else {
            throw Failure(why: "Reading took control")
        }
        // So much that the host drops its oldest rows, hundreds at once: what is above then
        // still belongs there.
        fputs("above: full\n", stderr)
        try await wait("the last row") { drawing.withLock { terminal.model.rows }.contains("row 3000") }
        try await Task.sleep(for: .milliseconds(300))
        guard total < 2000 else { throw Failure(why: "The terminal is not full with \(total) rows") }
        for _ in 0..<2 { pressTurn(turnBeside[0]) }
        try await wait("the rows of a full terminal") { goal == nil && whole() != nil && above.end == total }
        guard let edge = above.row(total - 1)?.first?.text, let last = number(edge), onScreen() == last + 1 else {
            throw Failure(why: "In a full terminal, \(above.rows.suffix(2)) is above \(onScreen() ?? 0)")
        }
        // Cleared while they are read: back at the screen, not in the empty room they leave.
        fputs("above: clear\n", stderr)
        try await wait("the rows to go") { total == 0 }
        guard !reading, aboveView.isHidden, well.contentOffset.y >= -0.5 else {
            throw Failure(why: "Left at \(well.contentOffset.y) after the rows were cleared")
        }
        fputs("above: again\n", stderr)
        try await wait("rows to be printed again") { total > 60 }
        pressTurn(turnBeside[0])
        try await wait("a page of them") { goal == nil && whole() != nil }
        // A program such as `less` comes and goes. The rows are the same as before.
        fputs("above: program\n", stderr)
        try await wait("the program") { scrolls && !reading }
        fputs("above: shell\n", stderr)
        try await wait("the shell") { !scrolls && total > 60 }
        pressTurn(turnBeside[0])
        try await wait("the page again") { goal == nil && whole() != nil }
        // As many other rows are printed while these are read. Back at the screen and up
        // again, the old ones are gone.
        let count = total
        /// The page itself has taken that screen in, not only the drawing.
        func others(_ word: String) -> Bool {
            drawing.withLock { terminal.model.rows }.contains(word) && total == count
                && above.seen == drawing.withLock { terminal.model.screen.sequence }
        }
        fputs("above: mark\n", stderr)
        try await wait("the mark") { others("mark") }
        for _ in 0..<2 { pressTurn(turnBeside[1]) }
        try await wait("the way back") { goal == nil && !reading && aboveView.isHidden }
        let kept = above.rows.count
        // An answer can still come then. It is for nobody.
        take(SessionEvent(["event": "earlier", "status": "ready", "sequence": Int.max, "fresh": true, "newest": true,
                           "start": 0, "lines": ["late"], "wraps": [false]]))
        guard kept == 0, above.rows.isEmpty else {
            throw Failure(why: "After the reading: \(kept) rows, then \(above.rows.count)")
        }
        pressTurn(turnBeside[0])
        try await wait("the page once more") { goal == nil && whole().map { $0[0] > 200 } == true }
        // And again, but the person stays up there: going on shows that they are others.
        fputs("above: other\n", stderr)
        try await wait("the other rows") { others("other") }
        pressTurn(turnBeside[0])
        try await wait("the other rows above") { goal == nil && whole().map { $0[0] > 400 } == true }
        guard reading else { throw Failure(why: "Going on led back to the screen") }
        // Once more at the oldest row, from where a key can go no further.
        for _ in 0..<60 where well.contentOffset.y > -well.contentInset.top + 1 {
            pressTurn(turnBeside[0])
            try await wait("the way up") { goal == nil }
        }
        fputs("above: last\n", stderr)
        try await wait("the last rows") { others("last") }
        pressTurn(turnBeside[0])
        try await wait("the last rows above") { goal == nil && whole().map { $0[0] > 600 } == true }
        startWriting()
        try await wait("the screen again") { well.contentOffset.y >= -0.5 && aboveView.isHidden && !reading }
        fputs("above: read \(total) rows\n", stderr)
    }

    /// What iOS counts against the app, in MiB.
    private static func footprint() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let read = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return read == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : .nan
    }

    /// The host stops reading, the next connection hangs before its first screen, and the
    /// person goes Back while control is asked for. The test holds what the app sends when it
    /// reads `hold`, and answers each word with a file.
    private static func checkStalls(
        in window: UIWindow, answers: String, _ terminal: () -> WatchController
    ) async throws {
        var page: WatchController! = terminal()
        func wait(_ what: String, _ seconds: Int = 12, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(seconds))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(page?.composing.status ?? ""), \(page?.composing.outcome ?? "")")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        func tell(_ word: String) async throws {
            fputs("stall: \(word)\n", stderr)
            try await wait("the test to \(word)") { FileManager.default.fileExists(atPath: "\(answers).\(word)") }
        }
        let navigation = UINavigationController(rootViewController: UIViewController())
        navigation.setNavigationBarHidden(true, animated: false)
        window.rootViewController = navigation
        navigation.pushViewController(page, animated: false)
        try await wait("first screen") { page.composing.connected }
        page.startWriting()
        // Pressed before control is there: it goes with the grant.
        page.ask(.key(name: "tab", said: "Tab"))
        try await wait("control") { page.composing.controller && page.composing.free }
        try await wait("the phone's shape") { page.hasItsShape }
        let before = footprint()
        // How long the main thread was ever away from a timer that asks for it every 10 ms.
        var last = ContinuousClock.now, longest = Duration.zero
        let pulse = DispatchSource.makeTimerSource(queue: .main)
        pulse.schedule(deadline: .now(), repeating: .milliseconds(10), leeway: .milliseconds(1))
        pulse.setEventHandler {
            longest = max(longest, .now - last)
            last = .now
        }
        pulse.resume()
        defer { pulse.cancel() }

        try await tell("hold")
        page.draft.text = "first"
        page.ask(.text("first"))
        let sent = ContinuousClock.now
        page.draft.text = "first, then edited"
        page.textViewDidChange(page.draft)
        page.ask(.text("second"))
        var outcomes: [String] = []
        func hear() { if outcomes.last != page.composing.outcome { outcomes.append(page.composing.outcome) } }
        try await wait("an outcome", 15) { hear(); return page.composing.sending == nil }
        let settled = ContinuousClock.now - sent
        // The bar stays in sight. An uncertain send must not hide whether there is control.
        func bar(says mode: String) throws {
            guard page.bar.shown.mode == mode, page.bar.shown.text.hasPrefix("Uncertain · Cursor") else {
                throw Failure(why: "\(page.composing.status), after an uncertain send, the bar says \(page.bar.shown)")
            }
        }
        try await wait("a new connection") { hear(); return page.composing.status == "Reconnecting…" }
        try bar(says: "NOT LIVE")
        try await wait("it to give up", 15) { hear(); return page.composing.again != nil }
        guard !page.composing.status.contains("open:") else { throw Failure(why: page.composing.status) }
        try await tell("pass")
        try await wait("a live screen", 20) { hear(); return page.composing.connected }
        guard outcomes.count == 2, outcomes[0] == "Sending…", outcomes[1].hasPrefix("May have been sent: “first”.") else {
            throw Failure(why: "One send, but it said \(outcomes)")
        }
        guard page.draft.text == "first, then edited", page.composing.free, !page.composing.controller else {
            throw Failure(why: "After the stall: draft \(page.draft.text ?? ""), \(page.composing.status)")
        }
        try bar(says: "READ ONLY")
        // Where the warning and what was just said do not both fit, the end of them shows.
        page.additionalSafeAreaInsets.top = page.scroll.bounds.height - 40
        page.view.layoutIfNeeded()
        page.stoppedListening(Dictation.Refusal(why: "The microphone is off for Kajo. Turn it on in Settings."))
        page.view.layoutIfNeeded()
        let note = page.outcome.convert(page.outcome.bounds, to: page.scroll)
        guard page.scroll.bounds.height < note.height, page.scroll.bounds.maxY >= note.maxY - 1 else {
            throw Failure(why: "Dictation refusal offscreen: \(note), viewport \(page.scroll.bounds)")
        }
        page.additionalSafeAreaInsets = .zero

        try await tell("hold-again")
        page.ask(.text("late"))
        guard page.composing.waiting == .text("late") else { throw Failure(why: page.composing.outcome) }
        let left = ContinuousClock.now
        page.wayBack()
        page.wayBack()
        let isFreed = { [weak page] in page == nil }
        page = nil
        try await wait("the screen to go", 3) { isFreed() && navigation.viewControllers.count == 1 }
        let gone = ContinuousClock.now - left
        let after = footprint()
        try await tell("pass-again")
        // A screen that goes without Back does not live on in its session thread.
        page = terminal()
        page.loadViewIfNeeded()
        try await wait("a screen that is not shown to attach") { page.composing.connected }
        let isDropped = { [weak page] in page == nil }
        page = nil
        try await wait("a screen dropped without Back to go", 3) { isDropped() }
        guard longest < .milliseconds(500) else { throw Failure(why: "The main thread was away for \(longest)") }
        func ms(_ time: Duration) -> Int { Int(time / .milliseconds(1)) }
        fputs(
            "stall: an answer after \(ms(settled)) ms, Back in \(ms(gone)) ms, main thread away for at most "
                + "\(ms(longest)) ms, \(Int(before)) MiB before and \(Int(after)) after\n", stderr)
    }

    /// A machine that shows another key than the pinned one is not tried again by itself.
    /// The whole reason is on the screen, as nobody should have to guess it from the start
    /// of a line, and so is the way to try again.
    private func checkRefusedKey(in window: UIWindow) async throws {
        window.rootViewController = self
        loadViewIfNeeded()
        let deadline = ContinuousClock.now.advanced(by: .seconds(12))
        while !composing.gaveUp {
            guard ContinuousClock.now < deadline else { throw Failure(why: "Another key: \(composing.status)") }
            try await Task.sleep(for: .milliseconds(20))
        }
        view.layoutIfNeeded()
        let note = stale.convert(stale.bounds, to: view)
        guard composing.status.contains("key"), stale.text == "\(composing.status).", stale.superview?.isHidden == false,
              view.bounds.contains(note), note.height > 0, bar.shown.mode == "FAILED", composing.again == .infinity,
              retry.superview?.isHidden == false, view.bounds.contains(retry.convert(retry.bounds, to: view))
        else { throw Failure(why: "Another key: \(bar.shown), the note at \(note) says “\(stale.text)”") }
        guard bar.shown.text.contains(called) else { throw Failure(why: "The bar does not name the terminal: \(bar.shown)") }

        // One that nobody can open again: why, once, and nothing to try or to type into.
        func inSight(_ part: UIView) -> Bool { sequence(first: part, next: \.superview).allSatisfy { !$0.isHidden } }
        guard inSight(retry), inSight(hint) else { throw Failure(why: "Nothing to try or to type into before it was gone") }
        composing.trying()
        var told: [Stop] = []
        lost = { told.append($0) }
        take(SessionEvent(["event": "disconnected", "retry": "stop", "reason": "terminal-gone", "why": "its machine started again"]))
        view.layoutIfNeeded()
        guard bar.shown.mode == "GONE", bar.shown.text.contains(called), composing.again == nil, told == [here],
              stale.text == "This terminal is gone: its machine started again.", stale.superview?.isHidden == false,
              !inSight(retry), !inSight(draft), !draft.isFirstResponder
        else {
            throw Failure(why: "A terminal that is gone: \(bar.shown), “\(stale.text)”, again \(String(describing: composing.again)), "
                + "retry \(inSight(retry)), a line to type \(inSight(draft))")
        }
    }

    /// As if the machine said that this terminal is gone (Home.swift).
    func goneForCheck() {
        take(SessionEvent(["event": "disconnected", "retry": "stop", "reason": "terminal-gone", "why": "x"]))
    }

    /// Whether the terminal's columns and rows are the ones this screen has room for.
    private var hasItsShape: Bool {
        guard let shape, let grid else { return false }
        return grid == shape
    }

    private func checkControl(released: String) async throws {
        var announcements: [String] = []
        let post = announceControl
        announceControl = { announcements.append($0); post($0) }
        func wait(_ what: String, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(12))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(composing.status), \(composing.outcome)")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        // It has another size with other type.
        func area() -> Int {
            let painter = terminal.model.painter
            return Int(painter.cell.width * painter.scale * painter.cell.height * painter.scale)
        }
        // Inspect the view's layer after UIKit has had a chance to draw. A
        // correct model without an invalidation must not pass this check.
        func pixels() -> Int {
            let format = UIGraphicsImageRendererFormat()
            format.scale = terminal.model.painter.scale
            let view = UIGraphicsImageRenderer(bounds: terminal.bounds, format: format).image {
                terminal.layer.render(in: $0.cgContext)
            }
            return ink(view.cgImage)
        }
        func check(_ control: Bool, hidden: Bool = false) async throws {
            let expected = control ? "Live · You have control" : "Live · Read only"
            try await wait("cursor for \(expected), hidden=\(hidden)") {
                let count = pixels()
                return hidden ? count == 0 : (control ? count == area() : count > 0 && count < area() / 2)
            }
            let role = control ? "you have control" : "read only"
            guard !bar.isHidden, bar.accessibilityLabel?.lowercased().contains(role) == true,
                  composing.controller == control, composing.free else {
                throw Failure(why: "\(expected): \(composing.status)")
            }
            // VoiceOver stops at the way back and at the words, which say the mode too. While it
            // is off UIKit does not count a label as a stop; while it is on, every label is one.
            for case let label as UILabel in bar.subviews { label.isAccessibilityElement = true }
            refresh()
            let stops = bar.subviews.filter(\.isAccessibilityElement).count
            guard stops == 2 else { throw Failure(why: "VoiceOver stops \(stops) times in the bar") }
            // The mode is never shortened, so over a draft it says who has control.
            guard bar.shown.mode == (control ? "WRITE" : "READ ONLY") else {
                throw Failure(why: "Over a draft, \(role), the status bar says \(bar.shown)")
            }
        }
        try await wait("first screen") { composing.connected }
        guard let recent = try store.last()?.last, recent.handle == handle else {
            throw Failure(why: "First live screen did not save its shortcut")
        }
        guard terminal.model.paints.isEmpty else { throw Failure(why: "Normal use retained paint timings") }
        func rotate(landscape: Bool) async throws {
            guard let scene = view.window?.windowScene else { throw Failure(why: "No simulator scene") }
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: landscape ? .landscapeRight : .portrait))
            try await wait("simulator rotation") {
                (self.view.bounds.width > self.view.bounds.height) == landscape && self.transitionCoordinator == nil
            }
            view.layoutIfNeeded()
        }
        for (kept, words) in [(true, "kept"), (false, "")] {
            draft.text = words
            refresh()
            guard hint.isHidden == kept else { throw Failure(why: "The hint and a kept draft: \(words)") }
        }
        view.layoutIfNeeded()
        guard keyRow.isHidden, typing.bounds.height - inputRow.frame.height < 24 else {
            throw Failure(why: "Hidden keys take room: \(typing.bounds.height) for a line of \(inputRow.frame.height)")
        }
        startWriting()
        try await wait("a refusal on opening the keyboard") {
            composing.outcome == "Another device has control. You can look, but not type."
        }
        view.layoutIfNeeded()
        guard (keyButtons + [type, enter]).allSatisfy({ $0.bounds.width >= 44 && $0.bounds.height >= 44 }) else {
            throw Failure(why: "Terminal key target smaller than 44 points")
        }
        try await check(false)
        try await rotate(landscape: true)
        try await wait("landscape software keyboard (Simulator: disconnect the hardware keyboard)") {
            self.view.keyboardLayoutGuide.layoutFrame.height > self.view.safeAreaInsets.bottom + 44
        }
        func outcomeInView(_ what: String) throws {
            view.layoutIfNeeded()
            let receipt = outcome.convert(outcome.bounds, to: scroll)
            guard view.keyboardLayoutGuide.layoutFrame.height > view.safeAreaInsets.bottom + 44,
                  scroll.bounds.intersection(receipt).height >= min(20, receipt.height), receipt.height > 0 else {
                throw Failure(why: "\(what) offscreen: \(receipt), viewport \(scroll.bounds)")
            }
        }
        // Where the text will go stays in sight, however far the page is scrolled.
        guard bar.shown.text.hasPrefix(called), bar.shown.whole, !bar.isHidden,
              bar.convert(bar.bounds, to: view).maxY <= view.keyboardLayoutGuide.layoutFrame.minY + 1 else {
            throw Failure(why: "The draft does not say where it goes: \(bar.shown)")
        }
        // As on a phone with a camera cutout: the words keep clear of it.
        additionalSafeAreaInsets = UIEdgeInsets(top: 0, left: 59, bottom: 0, right: 59)
        view.layoutIfNeeded()
        let clear = bar.bounds.insetBy(dx: 59, dy: 0)
        guard bar.shown.area.minX >= clear.minX, bar.shown.area.maxX <= clear.maxX, bar.shown.whole else {
            throw Failure(why: "The status bar runs under the cutout: \(bar.shown), clear \(clear)")
        }
        additionalSafeAreaInsets = .zero
        view.layoutIfNeeded()
        scroll.setContentOffset(.zero, animated: false)
        stoppedListening(Dictation.Refusal(why: "The microphone is off for Kajo. Turn it on in Settings."))
        try outcomeInView("Dictation refusal")
        scroll.setContentOffset(.zero, animated: false)
        let tab = Composing.Intent.key(name: "tab", said: "Tab")
        ask(tab)
        try await wait("busy writer") { composing.outcome == "Another device has control. The key was not sent." }
        try outcomeInView("Control refusal")
        try await rotate(landscape: false)
        try Self.checkBarWords()
        try Self.checkSymbols()
        try await check(false)
        fputs("watch: busy\n", stderr)
        try await wait("desk release") { FileManager.default.fileExists(atPath: released) }
        // Leave in the same main-thread turn, before the grant can be processed.
        ask(tab)
        giveControlBack()
        try await wait("cancelled grant") { composing.free }
        try await check(false)
        guard announcements.isEmpty else { throw Failure(why: "Announced a cancelled grant") }
        ask(tab)
        try await wait("grant") { composing.controller }
        try await wait("the phone's shape") { self.hasItsShape }
        try await check(true)
        // Larger type leaves fewer columns, and the program gets those.
        let columns = grid?.columns ?? 0
        pressType(typeKeys[1])
        try await wait("fewer columns, which fit") {
            self.hasItsShape && (self.grid?.columns ?? .max) < columns && self.well.zoomScale == 1 && self.whole == 1
        }
        fputs("watch: shaped \(grid?.columns ?? 0) x \(grid?.rows ?? 0)\n", stderr)
        try await wait("the test to look") { FileManager.default.fileExists(atPath: released + ".shaped") }
        // The desk takes control while this phone has it, and a tap takes it back.
        func offered() -> Bool { takeOver.superview?.isHidden == false }
        guard !offered() else { throw Failure(why: "Taking over is offered to whom has control") }
        fputs("watch: holding\n", stderr)
        try await wait("the desk to take control") { !composing.controller }
        // A desktop's window has more columns than any phone. All of them are here, and where
        // the display is fine painted more coarsely, so that they do not take more memory.
        try await wait("a wide screen") { self.grid ?? (0, 0) == (251, 58) }
        view.layoutIfNeeded()
        let (fine, coarse) = (terminal.model.painter.scale, terminal.model.scale)
        let wide = terminal.bounds.width * coarse * terminal.bounds.height * coarse
        guard coarse < fine || fine < 3, terminal.contentScaleFactor == coarse, wide < 20_000_000,
              terminal.bounds.width > 240 * terminal.model.painter.cell.width, well.minimumZoomScale < well.zoomScale,
              // A press on the last column and row means these.
              abs(terminal.bounds.width - 2 * TerminalView.margin - 251 * terminal.model.cell.width) < 0.5,
              abs(terminal.bounds.height - 2 * TerminalView.margin - 58 * terminal.model.cell.height) < 0.5
        else {
            throw Failure(why: "A wide screen: \(terminal.bounds) at \(terminal.contentScaleFactor), painted at \(coarse)")
        }
        // The largest screen there is, with the largest type: it never is painted in that, not
        // even once, and what was set is kept.
        let (set, model) = (typeSize, terminal.model)
        setType(TypeSize(20))
        let most = Most()
        let told = model.changed
        drawing.withLock {
            model.changed = {
                if let (size, scale) = model.painted { most.saw(size.width * scale * size.height * scale) }
                told()
            }
        }
        fputs("watch: wide\n", stderr)
        try await wait("the largest screen") { self.grid ?? (0, 0) == (512, 256) && self.typeUsed == TypeSize(12) }
        view.layoutIfNeeded()
        drawing.withLock { model.changed = told }
        guard typeSize == TypeSize(20), most.pixels > 10_000_000, most.pixels <= 16_000_000,
              abs(terminal.bounds.width - 2 * TerminalView.margin - 512 * model.cell.width) < 0.5
        else { throw Failure(why: "The largest screen: \(most.pixels) pixels at once, \(terminal.bounds), \(typeSize)") }
        setType(set)
        fputs("watch: largest\n", stderr)
        try await wait("a usual screen") { self.grid ?? (0, 0) != (512, 256) && terminal.contentScaleFactor == fine }
        try await wait("what happened, and a way to go on") {
            composing.outcome.contains("Another device may have taken it") && offered()
        }
        view.layoutIfNeeded()
        let place = takeOver.convert(takeOver.bounds, to: scroll)
        guard place.height >= 44, scroll.bounds.contains(place) else {
            throw Failure(why: "The way to take over is not in sight: \(place) of \(scroll.bounds)")
        }
        try await check(false)
        takeOver.sendActions(for: .touchUpInside)
        try await wait("control taken back") { composing.controller }
        guard !offered() else { throw Failure(why: "Still offered with control") }
        try await check(true)
        fputs("watch: took\n", stderr)
        giveControlBack()
        try await check(false)
        ask(tab)
        try await wait("second grant") { composing.controller }
        try await check(true)
        fputs("watch: cut\n", stderr)
        try await wait("loss") { !composing.connected }
        let text = textPage(at: nil)
        guard text.when.hasPrefix("not live"), text.old != nil else {
            throw Failure(why: "The text of a lost screen looks live: \(text.when)")
        }
        try await wait("stale cursor to disappear") { pixels() == 0 }
        view.layoutIfNeeded()
        guard scroll.bounds.height >= 44, stale.text.hasPrefix("\(composing.status)."), stale.superview?.isHidden == false,
              bar.shown.mode == "NOT LIVE", bar.shown.text.contains(called) else {
            throw Failure(why: "Offline draft: \(scroll.bounds.height) pt for the note, which says \(stale.text)")
        }
        guard !composing.free, !composing.controller else {
            throw Failure(why: "stale cursor or control")
        }
        guard let old = textPage(at: nil).old, stale.text.hasSuffix(old) else {
            throw Failure(why: "The text of an old screen does not say so: \(textPage(at: nil).when)")
        }
        try await wait("reconnect") { composing.connected }
        // The network goes silent while the app is away, then because it is another one.
        // The app does not take the old screen for a live one until the connection gives
        // up by itself. What the system says of a new network cannot be made here.
        for reason in ["away", "moved"] {
            fputs("watch: silent \(reason)\n", stderr)
            try await wait("the silence") { FileManager.default.fileExists(atPath: "\(released).\(reason)") }
            guard composing.connected else { throw Failure(why: "The silence was no silence") }
            let doubt = ContinuousClock.now
            if reason == "away" {
                NotificationCenter.default.post(name: UIApplication.willEnterForegroundNotification, object: nil)
            } else {
                shared.move()
            }
            try await wait("the silence to be noticed, \(reason)") { !composing.connected }
            guard ContinuousClock.now - doubt < .seconds(6) else { throw Failure(why: "Noticed late, \(reason)") }
            fputs("watch: noticed \(reason)\n", stderr)
            try await wait("reconnect after the silence") { composing.connected }
        }
        guard try store.last()?.last == recent else { throw Failure(why: "Reconnect rewrote the shortcut") }
        try await check(false)
        // A pasted line break makes the draft taller, over no key, and runs nothing.
        draft.insertText("tw")
        UIPasteboard.general.string = "\n"
        draft.paste(nil)
        try await wait("the pasted line break") { self.draft.text == "tw\n" }
        try await wait("room for the taller draft") {
            self.keyRow.convert(self.keyRow.bounds, to: self.view).maxY
                <= self.inputRow.convert(self.inputRow.bounds, to: self.view).minY + 1
        }
        try await check(false)
        draft.deleteBackward()
        draft.insertText("o")
        // What is typed behind a line on its way stays without it.
        typeText()
        draft.insertText(" words")
        try await wait("the rest of the line") {
            composing.controller && composing.free && self.draft.text == " words"
        }
        // The keyboard's Return: the line, then Return once all of it is written. What
        // replaces the line meanwhile stays whole, although it starts the same.
        draft.insertText("\n")
        draft.selectAll(nil)
        draft.insertText(" words again")
        try await wait("Return receipt") { composing.controller && composing.free }
        guard draft.text == " words again" else { throw Failure(why: "The next draft was cut: \(draft.text ?? "")") }
        draft.text = ""
        try await check(true, hidden: true)
        giveControlBack()
        try await check(false, hidden: true)
        let grant = "Live · You have control", release = "Live · Read only"
        guard announcements == [grant, release, grant, release, grant, "Control lost. Read only.", grant, release] else {
            throw Failure(why: "Unexpected control announcements: \(announcements)")
        }
        draft.text = "not sent yet"
        textViewDidChange(draft)
        dictation.pretendToListen()
        fputs("watch: final\n", stderr)
        try await wait("terminal end") { composing.status == "ended · Read only" }
        guard bar.accessibilityLabel == "Ended. Final screen · read only",
              terminal.alpha == 1, !composing.free, composing.again == nil else {
            throw Failure(why: "Final screen: \(bar.accessibilityLabel ?? "missing"), alpha \(terminal.alpha)")
        }
        guard !dictation.isListening, composing.outcome.hasPrefix("Stopped listening: the terminal ended.") else {
            throw Failure(why: "Still listening after the end, with no way to stop it: \(composing.outcome)")
        }
        // What was not sent can still be read and copied; without it there is nothing to type into.
        func inSight() -> Bool { sequence(first: draft as UIView, next: \.superview).allSatisfy { !$0.isHidden } }
        guard inSight(), draft.text == "not sent yet" else { throw Failure(why: "The end took the draft out of sight") }
        draft.text = ""
        textViewDidChange(draft)
        guard !inSight() else { throw Failure(why: "An ended terminal still offers a command line") }
        guard !draft.isFirstResponder else { throw Failure(why: "The keyboard stays over an ended terminal") }
    }

    /// A symbol that is text by default has the colour of its text. Only a phone's fallback
    /// takes the picture for it, so this is seen here and not in the tests on a Mac.
    private static func checkSymbols() throws {
        let painter = Painter(font: Look.terminal(TypeSize(16)) as CTFont, scale: 2)
        for (text, picture) in [("⏺", false), ("⏸", false), ("ℹ", false), ("🚀", true)] {
            let screen = Screen(event: ["columns": 2, "rows": 1, "runs": [[6, 0, text, 0, 0, 0xFF0000, -1]]])
            guard let image = painter.image(screen, role: .observer), let data = image.dataProvider?.data as Data? else {
                throw Failure(why: "\(text) was not painted")
            }
            var (ink, other) = (0, 0)
            // Pixel by pixel: a row can be longer in memory than the picture is wide.
            for y in 0..<image.height {
                for x in 0..<image.width {
                    let at = y * image.bytesPerRow + x * 4
                    if data[at..<(at + 4)] == data.prefix(4) { continue }
                    // Red has no more blue or green than the dark ground under it.
                    if data[at] > data[0] + 2 || data[at + 1] > data[1] + 2 { other += 1 } else { ink += 1 }
                }
            }
            guard ink + other > 20, (other > 0) == picture else {
                throw Failure(why: "\(text) is painted with \(ink) pixels of its colour and \(other) of others")
            }
        }
    }

    /// The status bar never hides which terminal a draft goes to, whatever text size the
    /// phone is set to.
    private static func checkBarWords() throws {
        let sizes = [UIContentSizeCategory.large, .accessibilityExtraExtraExtraLarge]
            .map { UITraitCollection(preferredContentSizeCategory: $0) }
        guard Look.mono(11, for: sizes[1]).pointSize > Look.mono(11, for: sizes[0]).pointSize else {
            throw Failure(why: "The largest text was not tried")
        }
        for traits in sizes {
            if let problem = barProblem(traits) {
                throw Failure(why: "\(problem), text at \(Look.mono(11, for: traits).pointSize) points")
            }
        }
    }

    private static func barProblem(_ traits: UITraitCollection) -> String? {
        let address = String(repeating: "m", count: 60)
        // As when the phone is turned: only the width changes after the words are set.
        func line(_ mode: String, _ words: [String], attention: Bool) -> StatusLine {
            let line = StatusLine(traits: traits, top: true)
            line.frame = CGRect(x: 0, y: 0, width: 1400, height: 40)
            line.layoutIfNeeded()
            line.set(mode, firstOf: words, attention: attention)
            return line
        }
        // 320 is an iPhone SE with Display Zoom.
        let widths: [CGFloat] = [667, 375, 320]
        for (letter, warning) in [("w", ""), ("w", "Uncertain · "), ("名", ""), ("名", "Uncertain · ")] {
            let name = String(repeating: letter, count: 60)
            let bar = line("Read only", targets(name, on: address, warning: warning), attention: !warning.isEmpty)
            guard bar.shown.text.contains(" on m") else { return "A wide status bar hides the machine: \(bar.shown)" }
            for width in widths {
                bar.frame.size.width = width
                guard bar.shown.whole, bar.shown.text.hasPrefix(warning), bar.shown.text.contains(letter) else {
                    return "The status bar cuts long names at \(width) points: \(bar.shown)"
                }
            }
        }
        let bar = line("Not live", uncertainWords, attention: true)
        for width in widths {
            bar.frame.size.width = width
            guard bar.shown.whole else { return "The status bar cuts the warning at \(width) points: \(bar.shown)" }
        }
        return nil
    }
}
#endif
