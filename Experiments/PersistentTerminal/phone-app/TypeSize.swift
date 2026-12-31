import CoreGraphics

/// How large the type of a terminal is on this phone, in points. The person sets it once for
/// every terminal. It has steps, so that few shapes are asked of a host.
struct TypeSize: Equatable {
    static let steps: [CGFloat] = [8, 9, 10, 11, 12, 13, 14, 16, 18, 20]
    let points: CGFloat

    /// The step nearest to this.
    init(_ points: CGFloat) {
        let wanted = points.isFinite ? points : 12
        self.points = Self.steps.min { abs($0 - wanted) < abs($1 - wanted) }!
    }

    /// The next step up or down; nil at the last.
    func stepped(_ way: Int) -> TypeSize? {
        let at = Self.steps.firstIndex(of: points)! + way
        return Self.steps.indices.contains(at) ? TypeSize(Self.steps[at]) : nil
    }

    /// What two fingers mean that let go at so many points, where at `whole` points every
    /// column of a wider screen is in view. A step at which they are, if there is one, and it
    /// is remembered like any other. Nil for the whole width of a screen that no step makes fit.
    static func left(at points: CGFloat, whole: CGFloat?) -> TypeSize? {
        let least = steps[0]
        guard let whole else { return TypeSize(points) }
        // No step is between the smallest and the whole of it.
        if whole < least { return points - whole < least - points ? nil : TypeSize(points) }
        return points > whole ? TypeSize(points) : TypeSize(steps.last { $0 <= points } ?? least)
    }

    /// This one, or the largest that a screen of so many cells can have. All of it is painted,
    /// also what is out of view, and a phone has no memory for a wall of large type. A large
    /// screen is painted more coarsely first, down to one pixel for each point.
    func within(columns: Int, rows: Int) -> TypeSize {
        let fits = Self.steps.last { step in
            step <= points && CGFloat(columns) * step * 0.62 * CGFloat(rows) * step * 1.35 <= 16_000_000
        }
        return TypeSize(fits ?? Self.steps[0])
    }
}
