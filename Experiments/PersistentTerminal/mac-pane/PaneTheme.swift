extension Theme {
    /// The colours a pane draws in, from the theme in the settings.
    init(_ palette: CorePalette, shape: CursorShape) {
        self.init(ground: RGB(packed: Int(palette.background))!, text: RGB(packed: Int(palette.foreground))!,
                  cursor: RGB(packed: Int(palette.cursor))!, ansi: palette.ansi.compactMap { RGB(packed: Int($0)) },
                  shape: shape)
    }
}
