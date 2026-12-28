//! Web addresses in the output. All of it can be written to deceive, so an address counts
//! only if it can be shown in full as what it opens, and only a click opens it.
use crate::engine::{Engine, Glyph};
use std::{
    collections::VecDeque,
    io::Result,
    net::{Ipv4Addr, Ipv6Addr},
    ops::RangeInclusive,
};

/// An address, and the characters that lead to it: rows from the oldest one kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub target: String,
    /// How much of the target, from its start, says whose site it is. Of a long address the
    /// end of this part must stay in sight: `https://bank.example.elsewhere.example/`.
    pub site: usize,
    pub at: [(usize, usize); 2],
}

/// Ends an address of which nobody knows the rest.
const CUT: char = '\u{2026}';

/// The longest address there is, as browsers have it.
const LONGEST: usize = 2048;

/// What the cell leads to: the address a program gave it (OSC 8), or one in the text.
pub(crate) fn at(term: &Engine, (row, column): (usize, usize)) -> Result<Option<Link>> {
    let screen = term.screen()?;
    let end = term.scrolled()?.1 + usize::from(screen.rows);
    if row >= end {
        return Ok(None);
    }
    // The whole line, or more of it than an address can take.
    let far = LONGEST / usize::from(screen.cols).max(1) + 1;
    let (glyphs, mut wraps) = term.glyphs(row)?;
    let mut line = VecDeque::from([(row, glyphs)]);
    let (mut first, mut last) = (row, row);
    while first > 0 && row - first < far {
        let (glyphs, wraps) = term.glyphs(first - 1)?;
        if !wraps {
            break;
        }
        first -= 1;
        line.push_front((first, glyphs));
    }
    while wraps && last + 1 < end && last - row < far {
        last += 1;
        let (glyphs, more) = term.glyphs(last)?;
        line.push_back((last, glyphs));
        wraps = more;
    }
    let line: Vec<(usize, Glyph)> = (line.into_iter())
        .flat_map(|(y, glyphs)| glyphs.into_iter().map(move |glyph| (y, glyph)))
        .collect();
    let Some(hit) = (line.iter())
        .position(|(y, g)| *y == row && (g.column..g.column + g.width).contains(&column))
    else {
        return Ok(None);
    };
    let (mut target, range) = if let Some(uri) = &line[hit].1.link {
        // Text that a program gave an address is never read as another one.
        let same = |(_, glyph): &&(usize, Glyph)| glyph.link.as_ref() == Some(uri);
        let before = line[..hit].iter().rev().take_while(same).count();
        let after = line[hit..].iter().take_while(same).count();
        (uri.clone(), hit - before..=hit + after - 1)
    } else {
        let mut text = Vec::with_capacity(line.len());
        for (i, (_, glyph)) in line.iter().enumerate() {
            // Text with a link of its own leads elsewhere: an address ends there, cut short.
            let own = glyph.link.as_ref().map(|_| CUT);
            text.extend((glyph.text.chars()).map(|c| (own.unwrap_or(c), i)));
        }
        let Some(found) = in_text(&text, hit) else {
            return Ok(None);
        };
        found
    };
    let Some(site) = site(&target) else {
        return Ok(None);
    };
    // A desktop may look for what opens `https` by exactly this name.
    let scheme = target.find(':').unwrap_or_default();
    target[..scheme].make_ascii_lowercase();
    let (from, to) = (&line[*range.start()], &line[*range.end()]);
    Ok(Some(Link {
        target,
        site,
        at: [
            (from.0, from.1.column),
            (to.0, to.1.column + to.1.width - 1),
        ],
    }))
}

/// The address in a line that covers a glyph. Each character comes with its glyph's place.
fn in_text(text: &[(char, usize)], hit: usize) -> Option<(String, RangeInclusive<usize>)> {
    let starts = |i: usize| {
        let begins = |scheme: &str| {
            let end = i + scheme.len();
            text.get(i..end).is_some_and(|part| {
                (part.iter().zip(scheme.chars())).all(|((a, _), b)| a.eq_ignore_ascii_case(&b))
            })
        };
        let inside = i > 0 && text[i - 1].0.is_alphanumeric();
        !inside && (begins("https://") || begins("http://"))
    };
    let mut i = 0;
    while i < text.len() && text[i].1 <= hit {
        if !starts(i) {
            i += 1;
            continue;
        }
        let part = &text[i..];
        let length = part.iter().take_while(|(c, _)| plain(*c)).count();
        let kept = trimmed(&part[..length]);
        if (part[0].1..=part[kept - 1].1).contains(&hit) {
            if part.get(length).is_some_and(|(c, _)| *c == CUT) || goes_on(part, length) {
                return None;
            }
            let target = part[..kept].iter().map(|(c, _)| c).collect();
            return Some((target, part[0].1..=part[kept - 1].1));
        }
        i += length;
    }
    None
}

/// Whether the site goes on after what ended the address. A browser takes `\u{3002}` for a point
/// and leaves some characters out, so the name before them is not the whole name.
fn goes_on(part: &[(char, usize)], length: usize) -> bool {
    let site = part[..length].iter().filter(|(c, _)| "/?#".contains(*c));
    // Lines and blocks are drawn around text.
    let joins = |c: char| {
        !c.is_ascii() && !plain(c) && !c.is_whitespace() && !('\u{2500}'..='\u{259f}').contains(&c)
    };
    let mut after = part[length..].iter().map(|(c, _)| *c).peekable();
    // Two of these are in `https://`.
    site.count() == 2
        && after.peek().is_some_and(|c| joins(*c))
        && after.find(|c| !joins(*c)).is_some_and(plain)
}

/// How much of it is the address, without what ends the sentence or the brackets around it.
fn trimmed(part: &[(char, usize)]) -> usize {
    let mut kept = part.len();
    while let Some((last, _)) = part[..kept].last() {
        let count = |c: char| part[..kept].iter().filter(|(at, _)| *at == c).count();
        let ends = match last {
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => ".,:;!?'*".contains(*last),
        };
        if !ends || kept == 1 {
            break;
        }
        kept -= 1;
    }
    kept
}

/// Whether a character can be part of an address. Nothing here can hide or turn around the
/// text beside it. A browser reads `\` as `/`, so what it leads to is not what it looks like.
fn plain(c: char) -> bool {
    c.is_alphanumeric() || c.is_ascii_graphic() && !"<>\"`{}|\\^".contains(c)
}

/// Where the site ends in an address that a click may open. None may if its site cannot be
/// read off it. So the site is in ASCII, and there is no name before it, as in
/// `https://bank.example@elsewhere.example`.
fn site(target: &str) -> Option<usize> {
    let (scheme, rest) = target.split_once("://")?;
    let site = rest.split(['/', '?', '#']).next()?;
    let opens = (["http", "https"].iter()).any(|web| scheme.eq_ignore_ascii_case(web))
        && target.len() <= LONGEST
        && target.chars().all(plain)
        && names_a_site(site);
    opens.then(|| target.len() - rest.len() + site.len())
}

/// Whether it is a name or a number as sites have them, with a port or without. A browser
/// takes more, and it can hide the name or read another number: a port with a thousand zeros
/// before it, or `0177.0.0.1`. So a number counts only as it would be written back.
fn names_a_site(site: &str) -> bool {
    let (named, port) = if let Some(rest) = site.strip_prefix('[') {
        let Some((number, port)) = rest.split_once(']') else {
            return false;
        };
        let own = number.parse::<Ipv6Addr>();
        let same = own.is_ok_and(|own| own.to_string().eq_ignore_ascii_case(number));
        (same, port)
    } else {
        let (name, port) = site.split_at(site.find(':').unwrap_or(site.len()));
        let letters = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let whole = name.strip_suffix('.').unwrap_or(name);
        let mut parts = whole.split('.');
        let last = whole.rsplit('.').next().unwrap_or_default();
        let hex = last.strip_prefix("0x").or(last.strip_prefix("0X"));
        let number = last.chars().all(|c| c.is_ascii_digit())
            || hex.is_some_and(|hex| hex.chars().all(|c| c.is_ascii_hexdigit()));
        let named = name.len() <= 253
            && parts.all(|part| (1..=63).contains(&part.len()) && part.chars().all(letters));
        (
            named && (!number || whole.parse::<Ipv4Addr>().is_ok()),
            port,
        )
    };
    let port = port.is_empty()
        || (port.strip_prefix(':')).is_some_and(|port| {
            let own = port.parse::<u16>();
            own.is_ok_and(|own| own.to_string() == port)
        });
    named && port
}

#[cfg(test)]
mod tests {
    use super::site;
    use crate::Direct;
    use std::{io::Result, process::Command};

    /// A terminal of 20 columns and 5 rows with this output.
    fn shows(output: &str) -> Result<(Direct, u32)> {
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(20, 5)?;
        d.engine().feed(output.as_bytes());
        let view = d.present()?.view;
        Ok((d, view))
    }

    /// What the cell leads to, and which cells do.
    fn link(output: &str, at: (usize, usize)) -> Option<(String, [(usize, usize); 2])> {
        let (mut d, view) = shows(output).unwrap();
        (d.link(view, at).unwrap()).map(|link| (link.target, link.at))
    }

    fn target(output: &str) -> Option<String> {
        // The first character of the last word.
        link(output, (0, output.rfind(' ').map_or(0, |i| i + 1))).map(|link| link.0)
    }

    #[test]
    fn an_address_in_the_text_ends_where_the_sentence_goes_on() {
        let plain = Some("https://a.example".to_owned());
        for text in [
            "https://a.example",
            "https://a.example.",
            "https://a.example,",
            "https://a.example'",
            "https://a.example?!",
            "https://a.example)",
            "https://a.example]",
            "https://a.example\"x",
            "https://a.example>x",
            "https://a.example\u{2502}x",
        ] {
            assert_eq!(target(text), plain, "{text}");
        }
        assert_eq!(
            target("http://a.b/x_(y)").as_deref(),
            Some("http://a.b/x_(y)")
        );
        // Not every desktop knows what opens `HTTPS`.
        assert_eq!(
            target("HTTPS://a.B:80/#C").as_deref(),
            Some("https://a.B:80/#C")
        );
        let own = link("(see https://a.b/c)", (0, 9)).unwrap();
        assert_eq!(own, ("https://a.b/c".into(), [(0, 5), (0, 17)]));
        // Beside it there is none.
        assert_eq!(link("(see https://a.b/c)", (0, 4)), None);
        assert_eq!(link("(see https://a.b/c)", (0, 18)), None);
        assert_eq!(link("https://a.b", (3, 0)), None);
        // An address in an address is a part of it.
        let whole = link("http://a.b/http://c", (0, 13)).unwrap();
        assert_eq!(whole.0, "http://a.b/http://c");
    }

    #[test]
    fn a_wrapped_address_is_whole_also_where_it_is_out_of_view() -> Result<()> {
        let long = format!("https://a.example/{}/end", "x".repeat(60));
        let output = format!("one\r\n{long} two\r\n3\r\n4");
        // Its first rows went up out of the view: 83 characters in five rows of 20.
        let (mut d, view) = shows(&output)?;
        let found = d.link(view, (0, 3))?.unwrap();
        assert_eq!(found.target, long);
        assert_eq!(found.at[0], (0, 0), "from the first cell in view");
        assert_eq!(d.link(view, (2, 5))?, None, "the word after it");
        assert_eq!(found.at[1], (2, 1));
        // A view that is gone answers nothing.
        assert_eq!(d.link(view + 9, (0, 3))?, None);
        Ok(())
    }

    #[test]
    fn text_with_an_address_of_its_own_leads_there_and_nowhere_else() {
        let link_to = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        let shown = format!("a {} b", link_to("https://a.example/1", "here now"));
        let to = ("https://a.example/1".to_owned(), [(0, 2), (0, 9)]);
        assert_eq!(link(&shown, (0, 2)), Some(to.clone()));
        assert_eq!(link(&shown, (0, 6)), Some(to));
        assert_eq!(link(&shown, (0, 1)), None);
        assert_eq!(link(&shown, (0, 11)), None);
        // The text can look like another address. What it leads to is told.
        let other = link_to("https://b.example", "https://a.example");
        assert_eq!(link(&other, (0, 3)).unwrap().0, "https://b.example");
        // It leads nowhere if that cannot be opened, not to what the text says.
        for uri in ["file:///etc/passwd", "javascript:1", "x"] {
            assert_eq!(link(&link_to(uri, "https://a.example"), (0, 3)), None);
        }
        // Two links side by side are two.
        let two = link_to("https://a.b/1", "one") + &link_to("https://a.b/2", "two");
        assert_eq!(link(&two, (0, 2)).unwrap().1, [(0, 0), (0, 2)]);
        // Text that runs into a link of its own is no address: a part of it leads elsewhere.
        for uri in ["https://b.example", "file:///etc/passwd"] {
            let mixed = format!("https://a.ex{}", link_to(uri, "ample/x"));
            assert_eq!(link(&mixed, (0, 3)), None, "{uri}");
            let own = link(&mixed, (0, 14)).map(|link| link.0);
            assert_eq!(
                own.as_deref(),
                Some(uri).filter(|uri| uri.starts_with("https"))
            );
        }
        let beside = format!("https://a.b {}", link_to("https://a.b/2", "two"));
        assert_eq!(link(&beside, (0, 3)).unwrap().0, "https://a.b");
        // What is concealed leads nowhere.
        let hidden = format!("\x1b[8m{}", link_to("https://a.b", "here"));
        assert_eq!(link(&hidden, (0, 1)), None);
        assert_eq!(link("\x1b[8mhttps://a.b", (0, 1)), None);
    }

    #[test]
    fn a_wide_character_counts_as_both_of_its_cells() {
        let found = link("日本 http://a.b/日本", (0, 17)).unwrap();
        assert_eq!(found, ("http://a.b/日本".into(), [(0, 5), (0, 19)]));
        assert_eq!(link("日本 http://a.b/日本", (0, 1)), None);
    }

    #[test]
    fn a_link_in_a_row_that_is_partly_in_view_is_whole() -> Result<()> {
        let lines: String = (10..40).map(|i| format!("https://a.b/{i}\r\n")).collect();
        let (mut d, _) = shows(&lines)?;
        d.scroll(-3 * crate::ROW - crate::ROW / 2)?;
        let shown = d.present()?;
        let (view, more) = (shown.view, shown.below.is_some());
        assert!(more, "a sixth row, half of it");
        let last = d.link(view, (5, 3))?.unwrap();
        assert_eq!(last.at, [(5, 0), (5, 13)]);
        Ok(())
    }

    #[test]
    fn a_site_goes_on_after_what_a_browser_takes_for_a_point_or_leaves_out() {
        for between in [
            "\u{3002}",
            "\u{ff0e}",
            "\u{ff61}",
            "\u{ad}",
            "\u{ad}\u{2060}",
        ] {
            let text = format!("https://a.b{between}c.d/");
            assert_eq!(link(&text, (0, 3)), None, "{between:?}");
            let text = format!("https://a.b{between}\u{ff41}\u{ff44}");
            assert_eq!(link(&text, (0, 3)), None, "{between:?}, not in ASCII");
        }
        // Where the site is over, they end the address, as they end a sentence.
        for text in [
            "https://a.b\u{3002}",
            "https://a.b\u{3002} c",
            "https://a.b\u{2502}c",
        ] {
            assert_eq!(link(text, (0, 3)).unwrap().0, "https://a.b", "{text}");
        }
        let path = link("https://a.b/c\u{3002}d", (0, 3)).unwrap();
        assert_eq!(path.0, "https://a.b/c");
    }

    #[test]
    fn an_address_that_does_not_say_where_it_leads_is_none() {
        for text in [
            "https://",
            "https://a.b/c\u{2026}",
            "https://bank.example@b.example",
            "https://b\u{430}nk.example",
            "ftp://a.example",
            "xhttps://a.example",
            "https://.",
        ] {
            // Not from any of its characters.
            for x in 0..20 {
                assert_eq!(link(text, (0, x)), None, "{text} at {x}");
            }
        }
        for uri in [
            "https://a.b/\u{202e}moc",
            "https://a.b\\@c.d",
            "https://a.b/c\\d",
            "https://a.b/ c",
            "https://a.b/\u{7}",
            "https:///a",
            "https://%61.b",
            "https:a.b",
        ] {
            assert_eq!(site(uri), None, "{uri:?}");
        }
        // Nothing can push the name of the site out of sight.
        let names = |n: usize| format!("{}b.example", "a.".repeat((n - 9) / 2));
        for name in [
            format!("a.example:{}443", "0".repeat(300)),
            "a.example:000443".into(),
            "a.example:".into(),
            "a.example:80:80".into(),
            "a.example:x".into(),
            "a.example:+80".into(),
            "a.example:65536".into(),
            "a.example..".into(),
            "a..example".into(),
            format!("{}.example", "a".repeat(64)),
            names(255),
            "[::1".into(),
            "[::1]x".into(),
            "[]".into(),
            "[a.example]".into(),
            "[ab]".into(),
            // A number that a browser reads as another one.
            "0177.0.0.1".into(),
            "127.1".into(),
            "2130706433".into(),
            "0x7f000001".into(),
            "a.0x1".into(),
            "1.2.3.4.5".into(),
            "a.example:080".into(),
            "[0:0:0:0:0:0:0:1]".into(),
            format!("[{}1]", "0:".repeat(30)),
        ] {
            assert_eq!(site(&format!("https://{name}/")), None, "{name}");
        }
        for name in [
            "a.example:65535".into(),
            "a.example.".into(),
            "localhost:3000".into(),
            "my_host-1".into(),
            "10.0.0.a".into(),
            "192.168.0.1:8".into(),
            "[::ffff:10.0.0.1]:80".into(),
            format!("{}.example", "a".repeat(63)),
            names(253),
        ] {
            let end = 8 + name.len();
            assert_eq!(site(&format!("https://{name}/")), Some(end), "{name}");
        }
        let long = |n: usize| format!("https://a.b/{}", "x".repeat(n - 12));
        assert_eq!(site(&long(2048)), Some(11));
        assert_eq!(site(&long(2049)), None);
        for (start, rest) in [
            ("https://[::1]:8080", "/a?b=c#d"),
            ("http://a.example", ""),
            ("https://bank.example.b.example", "?https://bank.example/"),
            ("https://b.example", "#bank.example"),
        ] {
            assert_eq!(site(&format!("{start}{rest}")), Some(start.len()));
        }
    }
}
