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

    /// This one, or the largest that a screen of so many cells can have. All of it is painted,
    /// also what is out of view, and a phone has no memory for a wall of large type.
    func within(columns: Int, rows: Int, scale: CGFloat) -> TypeSize {
        let fits = Self.steps.last { step in
            let (wide, high) = (CGFloat(columns) * step * 0.62 * scale, CGFloat(rows) * step * 1.35 * scale)
            return step <= points && max(wide, high) <= 16_000 && wide * high <= 32_000_000
        }
        return TypeSize(fits ?? Self.steps[0])
    }
}
