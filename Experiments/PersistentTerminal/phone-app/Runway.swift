import UIKit

/// Takes a finger that moves up or down over a program which scrolls by itself, and tells
/// how far it went. Nothing of it shows: it lends the system's own feel, so what runs on
/// after the finger has left slows down and stops as everywhere on the phone.
final class Runway: UIScrollView, UIScrollViewDelegate {
    private static let middle: CGFloat = 500_000
    /// Whether a finger that moves this way is for the program.
    var takes: (CGPoint) -> Bool = { _ in false }
    var touched: () -> Void = {}
    /// Points, negative towards what came earlier.
    var moved: (CGFloat) -> Void = { _ in }
    private var last = Runway.middle
    /// Off, it holds up no other finger.
    var on = false {
        didSet {
            guard on != oldValue else { return }
            panGestureRecognizer.isEnabled = on
            if !on { rest() }
        }
    }

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 100, height: 100))
        // It has room sideways too, though that moves nothing: UIKit asks a scroll view only
        // about the ways it can go, and what waits for its answer would wait until the
        // finger has left.
        contentSize = CGSize(width: 2 * Runway.middle, height: 2 * Runway.middle)
        contentOffset = CGPoint(x: Runway.middle, y: Runway.middle)
        panGestureRecognizer.isEnabled = false
        contentInsetAdjustmentBehavior = .never
        // A tap on the clock is for the page.
        scrollsToTop = false
        isHidden = true
        delegate = self
    }

    required init?(coder: NSCoder) { nil }

    override func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        guard gesture === panGestureRecognizer else { return super.gestureRecognizerShouldBegin(gesture) }
        return takes(panGestureRecognizer.velocity(in: nil))
    }

    /// Whether it still ran on without a finger, which ends here.
    @discardableResult
    func stop() -> Bool {
        let ran = isDecelerating
        // A finger still down has to be lifted first: this ends its gesture.
        panGestureRecognizer.isEnabled = false
        panGestureRecognizer.isEnabled = on
        rest()
        return ran
    }

    /// Back to the middle, without telling: there is always as much way ahead.
    private func rest() {
        last = Runway.middle
        setContentOffset(CGPoint(x: Runway.middle, y: Runway.middle), animated: false)
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) { touched() }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        let by = contentOffset.y - last
        last = contentOffset.y
        if by != 0 { moved(by) }
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate runsOn: Bool) {
        if !runsOn { rest() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) { rest() }
}
