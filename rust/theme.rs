//! Terminal colours and the window chrome derived from them.
//!
//! Both desktops render from this one table, so a theme looks the same on
//! macOS and Linux and the frame always matches the terminal field.

use crate::preferences::{rgb, Preferences, Theme};
use serde::Serialize;

/// Brand tokens from DESIGN.md.
pub const PAPER: u32 = 0xF2E8D5;
pub const INK: u32 = 0x171717;
pub const SIGNAL: u32 = 0xE83B18;
pub const SUN: u32 = 0xF4C300;
pub const MACHINE: u32 = 0x17469E;

/// Resolved colours for the terminal field and the native frame around it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Palette {
    pub foreground: u32,
    pub background: u32,
    pub selection: u32,
    pub cursor: u32,
    pub cursor_text: u32,
    pub ansi: [u32; 16],
    pub chrome: Chrome,
}

/// Window chrome follows the terminal ground: the title bar and status line
/// share the background, and secondary marks are mixed from the two text
/// colours. Focus and attention keep their brand meaning in every theme.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Chrome {
    pub dark: bool,
    /// Title bar, tab strip and status line.
    pub ground: u32,
    /// The active tab and quiet rails.
    pub raised: u32,
    /// Hairlines between different responsibilities.
    pub rule: u32,
    pub text: u32,
    /// Secondary labels: inactive tabs, paths, hints.
    pub detail: u32,
    /// The active tab and active pane mark.
    pub focus: u32,
    /// A tool asked for the person's attention.
    pub attention: u32,
    /// Graph lanes, by tone: the terminal's blue, green, magenta, cyan,
    /// yellow and red, as `git log --graph --color` colours its lines, with
    /// blue (a data path) first and red (attention) last. Each is at least
    /// 3:1 on the rail, or the detail colour.
    pub lanes: [u32; 6],
    /// Mark tones that are not chrome roles: `good` (the terminal's green),
    /// `warn` (yellow) and `accent` (blue). Each is at least 4.5:1 on the
    /// rail, or the text colour. `bad` is attention, `quiet` is detail and
    /// `plain` is text.
    pub good: u32,
    pub warn: u32,
    pub accent: u32,
}

struct Preset {
    foreground: u32,
    background: u32,
    selection: u32,
    cursor: Option<u32>,
    ansi: [u32; 16],
}

/// Ink ground, Paper type, the red cursor block from the masthead.
const KAJO: Preset = Preset {
    foreground: PAPER,
    background: 0x191816,
    selection: MACHINE,
    cursor: Some(SIGNAL),
    ansi: [
        0x2A2825, 0xEE5232, 0x9DB868, SUN, 0x6F95E0, 0xC68AB8, 0x6FB5B0, 0xD8CFBE, 0x7A756B,
        0xFF6E4A, 0xB5CF7F, 0xFFD83D, 0x93B1F0, 0xDDA6CF, 0x8FD0CA, 0xFFF8EA,
    ],
};

/// The same identity printed on Paper.
const LIGHT: Preset = Preset {
    foreground: INK,
    background: PAPER,
    selection: 0xC9D6EE,
    cursor: Some(SIGNAL),
    ansi: [
        INK, 0xB8300F, 0x45651A, 0x7A5700, MACHINE, 0x82306E, 0x1F6467, 0x5E584D, 0x857E70,
        0xA8290B, 0x3B5A12, 0x6B4C00, 0x2350A8, 0x95377F, 0x175A5D, 0x3A362F,
    ],
};

/// A neutral, untinted dark for people who prefer no warmth.
const DARK: Preset = Preset {
    foreground: 0xEAEAEA,
    background: INK,
    selection: 0x384F70,
    cursor: None,
    ansi: [
        0x282828, 0xE87979, 0xA9C87E, 0xE1C16E, 0x8AB4F8, 0xC89ADC, 0x7AC4BF, 0xCCCCCC, 0x818181,
        0xFF9898, 0xBCDB99, 0xF3D690, 0xA8C8FF, 0xE0B7F3, 0x9AE0DA, 0xFFFFFF,
    ],
};

impl Palette {
    pub fn resolve(preferences: &Preferences) -> Self {
        let preset = match preferences.theme {
            Theme::Kajo => &KAJO,
            Theme::Light => &LIGHT,
            Theme::Dark => &DARK,
        };
        let custom = preferences.colors.as_ref();
        let pick =
            |value: Option<&String>, fallback: u32| value.and_then(|v| rgb(v)).unwrap_or(fallback);
        let foreground = pick(
            custom.and_then(|c| c.foreground.as_ref()),
            preset.foreground,
        );
        let background = pick(
            custom.and_then(|c| c.background.as_ref()),
            preset.background,
        );
        let selection = pick(custom.and_then(|c| c.selection.as_ref()), preset.selection);
        let mut ansi = preset.ansi;
        if let Some(overrides) = custom.and_then(|c| c.ansi.as_ref()) {
            for (slot, value) in ansi.iter_mut().zip(overrides) {
                *slot = rgb(value).unwrap_or(*slot);
            }
        }
        // A custom ground can make the preset cursor invisible; fall back to
        // the text colour, which the person chose to be legible on it.
        let cursor = preset
            .cursor
            .filter(|&cursor| contrast(cursor, background) >= 3.0)
            .unwrap_or(foreground);
        let dark = luminance(background) < luminance(foreground);
        let attention = if dark { 0xF0502A } else { 0xC2300F };
        let focus = if dark && contrast(SUN, background) >= 3.0 {
            SUN
        } else {
            foreground
        };
        let raised = mix(background, foreground, 0.07);
        // Start near the brand Neutral and darken or lighten only as far as
        // legibility on the raised rail requires.
        let detail = (64..=100)
            .map(|share| mix(background, foreground, f64::from(share) / 100.0))
            .find(|&detail| contrast(detail, raised) >= 4.5)
            .unwrap_or(foreground);
        let line = |color: u32| {
            if contrast(color, raised) >= 3.0 {
                color
            } else {
                detail
            }
        };
        let word = |color: u32| {
            if contrast(color, raised) >= 4.5 {
                color
            } else {
                foreground
            }
        };
        let lanes = [ansi[4], ansi[2], ansi[5], ansi[6], ansi[3], ansi[1]].map(line);
        Self {
            foreground,
            background,
            selection,
            cursor,
            cursor_text: background,
            ansi,
            chrome: Chrome {
                dark,
                ground: background,
                raised,
                rule: mix(background, foreground, 0.16),
                text: foreground,
                detail,
                focus,
                attention: if contrast(attention, background) >= 4.5 {
                    attention
                } else {
                    foreground
                },
                lanes,
                good: word(ansi[2]),
                warn: word(ansi[3]),
                accent: word(ansi[4]),
            },
        }
    }
}

/// Mix two sRGB colours channel by channel; `amount` is the share of `to`.
pub fn mix(from: u32, to: u32, amount: f64) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (((from >> shift) & 255) as f64, ((to >> shift) & 255) as f64);
        ((a + (b - a) * amount).round() as u32).min(255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// WCAG relative luminance.
pub fn luminance(color: u32) -> f64 {
    let linear = |shift: u32| {
        let value = ((color >> shift) & 255) as f64 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

/// WCAG contrast ratio, from 1 to 21.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::Colors;

    fn palette(theme: Theme) -> Palette {
        Palette::resolve(&Preferences {
            theme,
            ..Preferences::default()
        })
    }

    #[test]
    fn every_preset_keeps_text_and_ansi_colours_legible_on_its_ground() {
        for theme in [Theme::Kajo, Theme::Light, Theme::Dark] {
            let p = palette(theme);
            assert!(
                contrast(p.foreground, p.background) >= 7.0,
                "{theme:?} text"
            );
            assert!(
                contrast(p.foreground, p.selection) >= 4.5,
                "{theme:?} selection"
            );
            assert!(contrast(p.cursor, p.background) >= 3.0, "{theme:?} cursor");
            for (index, &color) in p.ansi.iter().enumerate() {
                let minimum = match index {
                    // Black on a dark ground (and its pair) is invisible by convention.
                    0 if p.chrome.dark => continue,
                    15 if !p.chrome.dark => continue,
                    // Bright black carries dim text such as shell suggestions.
                    8 => 3.0,
                    _ => 4.5,
                };
                assert!(
                    contrast(color, p.background) >= minimum,
                    "{theme:?} ANSI {index}: {:.2}",
                    contrast(color, p.background)
                );
            }
        }
    }

    #[test]
    fn chrome_follows_the_terminal_ground_and_keeps_its_labels_readable() {
        for theme in [Theme::Kajo, Theme::Light, Theme::Dark] {
            let p = palette(theme);
            let c = &p.chrome;
            assert_eq!(c.ground, p.background, "{theme:?}");
            assert_eq!(c.text, p.foreground, "{theme:?}");
            assert_eq!(c.dark, theme != Theme::Light, "{theme:?}");
            assert!(contrast(c.detail, c.ground) >= 4.5, "{theme:?} detail");
            assert!(
                contrast(c.detail, c.raised) >= 4.5,
                "{theme:?} detail on raised"
            );
            assert!(
                contrast(c.attention, c.ground) >= 4.5,
                "{theme:?} attention"
            );
            assert!(contrast(c.focus, c.ground) >= 3.0, "{theme:?} focus");
        }
        assert_eq!(palette(Theme::Kajo).chrome.focus, SUN);
        assert_eq!(palette(Theme::Kajo).cursor, SIGNAL);
        // Secondary labels in the default theme land on the brand Neutral.
        assert!(contrast(palette(Theme::Kajo).chrome.detail, 0xA49E91) < 1.05);
    }

    #[test]
    fn graph_lanes_and_marks_take_the_terminal_colours_and_stay_legible_on_the_rail() {
        for theme in [Theme::Kajo, Theme::Light, Theme::Dark] {
            let p = palette(theme);
            let c = &p.chrome;
            // Lines are graphics: 3:1 on the rail the plugin pane draws on.
            for (tone, &lane) in c.lanes.iter().enumerate() {
                assert!(contrast(lane, c.raised) >= 3.0, "{theme:?} lane {tone}");
            }
            // Marks are words: 4.5:1.
            for (name, mark) in [("good", c.good), ("warn", c.warn), ("accent", c.accent)] {
                assert!(contrast(mark, c.raised) >= 4.5, "{theme:?} {name}");
            }
        }
        // In the default theme the lanes are the terminal's own colours,
        // blue first (a data path) and red, the attention colour, last.
        let p = palette(Theme::Kajo);
        let ansi = p.ansi;
        assert_eq!(
            p.chrome.lanes,
            [ansi[4], ansi[2], ansi[5], ansi[6], ansi[3], ansi[1]]
        );
        assert_eq!(p.chrome.good, ansi[2]);
        assert_eq!(p.chrome.accent, ansi[4]);
        // A custom colour too faint on the rail falls back to a legible one.
        let mut ansi: [String; 16] = std::array::from_fn(|_| "#F2E8D5".to_string());
        ansi[2] = "#1A1917".into(); // green, all but invisible on Ink
        let faint = Palette::resolve(&Preferences {
            colors: Some(Colors {
                foreground: None,
                background: None,
                selection: None,
                ansi: Some(ansi),
            }),
            ..Preferences::default()
        });
        assert_eq!(faint.chrome.good, faint.chrome.text);
        assert_eq!(faint.chrome.lanes[1], faint.chrome.detail);
    }

    #[test]
    fn custom_colours_override_the_preset_and_carry_the_chrome_with_them() {
        let p = Palette::resolve(&Preferences {
            theme: Theme::Kajo,
            colors: Some(Colors {
                foreground: Some("#202020".into()),
                background: Some("#FAFAFA".into()),
                selection: None,
                ansi: Some(std::array::from_fn(|i| {
                    if i == 4 {
                        "#0000AA".into()
                    } else {
                        "not a colour".into()
                    }
                })),
            }),
            ..Preferences::default()
        });
        assert_eq!((p.foreground, p.background), (0x202020, 0xFAFAFA));
        assert_eq!(p.selection, MACHINE);
        assert_eq!(p.ansi[4], 0x0000AA);
        assert_eq!(
            p.ansi[1], KAJO.ansi[1],
            "an unparsable entry keeps the preset"
        );
        assert!(!p.chrome.dark);
        assert_eq!(p.chrome.ground, 0xFAFAFA);
        assert_eq!(
            p.chrome.focus, 0x202020,
            "Sun is too faint on a light ground"
        );
        assert!(contrast(p.cursor, p.background) >= 3.0);
    }

    #[test]
    fn an_invisible_preset_cursor_falls_back_to_the_text_colour() {
        let p = Palette::resolve(&Preferences {
            colors: Some(Colors {
                background: Some("#E83B18".into()),
                foreground: Some("#FFFFFF".into()),
                ..Colors::default()
            }),
            ..Preferences::default()
        });
        assert_eq!(p.cursor, 0xFFFFFF);
    }

    #[test]
    fn mixing_is_linear_in_srgb_and_clamped() {
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.5), 0x808080);
        assert_eq!(mix(0x102030, 0x102030, 0.7), 0x102030);
        assert_eq!(mix(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert!((contrast(0xFFFFFF, 0x000000) - 21.0).abs() < 1e-9);
    }
}
