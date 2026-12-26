//! Lines as mpv reports them ("Dialogue:" lines): reading them, which frame they belong to, and
//! plain text as mpv makes it.

/// a line as mpv reports it: a "Dialogue:" line of an ASS file
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Line {
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) layer: i32,
    pub(super) margins: [i32; 3],
    pub(super) style: String,
    pub(super) name: String,
    pub(super) effect: String,
    pub(super) text: String,
}

/// mpv cuts times to a hundredth of a second, so a line can really last this much longer
/// (it's shown until mpv stops reporting it)
pub(super) const CUT: i64 = 10;

/// H:MM:SS.CC in ms
pub(super) fn time(t: &str) -> Option<i64> {
    let mut p = t.trim().split(':');
    let (h, m, s) = (p.next()?.parse::<i64>().ok()?, p.next()?.parse::<i64>().ok()?, p.next()?);
    let (s, c) = s.split_once('.')?;
    Some(((h * 60 + m) * 60 + s.parse::<i64>().ok()?) * 1000 + c.parse::<i64>().ok()? * 10)
}

pub(super) fn lines(text: &str) -> Vec<Line> {
    let mut out: Vec<Line> = vec![];
    for l in text.split('\n') {
        let line = l.strip_prefix("Dialogue: ").and_then(|rest| {
            let f: Vec<&str> = rest.splitn(10, ',').collect();
            let [layer, start, end, style, name, l, r, v, effect, text] = f[..] else { return None };
            let n = |s: &str| s.trim().parse::<i32>().ok();
            Some(Line {
                start: time(start)?,
                end: time(end)?,
                layer: n(layer)?,
                margins: [n(l)?, n(r)?, n(v)?],
                style: style.into(),
                name: name.into(),
                effect: effect.into(),
                text: text.into(),
            })
        });
        match (line, out.last_mut()) {
            (Some(l), _) => out.push(l),
            // (a line break inside a line's own text)
            (None, Some(last)) if !l.is_empty() => {
                last.text.push('\n');
                last.text.push_str(l);
            }
            _ => {}
        }
    }
    out
}

/// whether `new` is what shows at `ms`, given what showed before: every line covers it, and
/// the ones that went had ended. (Otherwise it's for the next frame.)
pub(super) fn belongs(new: &[Line], old: &[Line], ms: i64, slack: i64) -> bool {
    new.iter().all(|l| l.start <= ms + slack && ms < l.end + CUT + slack) && old.iter().all(|l| new.contains(l) || !(l.start <= ms && ms < l.end))
}

/// a line's text without its styles and drawings, added to `out` (mpv's ass_to_plaintext)
pub(super) fn plain(text: &str, out: &mut String) {
    let (mut rest, mut drawing) = (text, false);
    while let Some(c) = rest.chars().next() {
        if c == '{' {
            let Some(end) = rest.find('}') else {
                // (one that never ends is text: mpv shows it, after what it took it for)
                return out.push_str(rest);
            };
            let tags = &rest[1..end];
            for (i, _) in tags.match_indices("\\p") {
                let after = &tags[i + 2..];
                if !after.starts_with('o') {
                    drawing = after.chars().take_while(|c| c.is_ascii_digit()).any(|c| c != '0');
                }
            }
            rest = &rest[end + 1..];
        } else if rest.starts_with("\\N") || rest.starts_with("\\n") {
            out.push('\n');
            rest = &rest[2..];
        } else if rest.starts_with("\\h") {
            out.push(' ');
            rest = &rest[2..];
        } else {
            if !drawing {
                out.push(c);
            }
            rest = &rest[c.len_utf8()..];
        }
    }
}

/// the lines as mpv draws them without their styles (its fill_plaintext): all in one
pub(super) fn stripped(lines: &[Line]) -> Vec<Line> {
    let mut all = String::new();
    for l in lines {
        let from = all.len();
        plain(&l.text, &mut all);
        if all[from..].chars().all(|c| c == ' ' || c == '\t') {
            all.truncate(from);
        } else {
            all.push('\n');
        }
    }
    let all = all.strip_suffix('\n').unwrap_or(&all);
    if all.is_empty() {
        return vec![];
    }
    // (nothing in it is a tag: a word joiner after each backslash)
    let text = all.replace('\\', "\\\u{2060}").replace('{', "\\{");
    vec![Line { start: 0, end: i32::MAX as i64, layer: 0, margins: [0; 3], style: String::new(), name: String::new(), effect: String::new(), text }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start: i64, end: i64, text: &str) -> Line {
        Line { start, end, layer: 0, margins: [0; 3], style: "Default".into(), name: String::new(), effect: String::new(), text: text.into() }
    }

    #[test]
    fn reads_mpvs_lines() {
        let l = lines("Dialogue: 1,0:20:44.35,0:20:46.81,Sign, A,Bob,0010,0000,0005,,{\\pos(1,2)}One, two\\Nthree\nmore\nDialogue: 0,1:00:00.00,1:00:01.00,Default,,0000,0000,0000,fx,x");
        // (a style name can't hold a comma, so the first has one field too many)
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].start, l[0].end, l[0].effect.as_str()), (3_600_000, 3_601_000, "fx"));
        let l = lines("Dialogue: 1,0:20:44.35,0:20:46.81,Sign,Bob,0010,0000,0005,,{\\pos(1,2)}One, two\\Nthree\nmore");
        assert_eq!((l[0].start, l[0].end, l[0].layer, l[0].margins), (1_244_350, 1_246_810, 1, [10, 0, 5]));
        assert_eq!(l[0].text, "{\\pos(1,2)}One, two\\Nthree\nmore");
        assert!(lines("").is_empty());
    }

    #[test]
    fn lines_find_their_frame() {
        let (a, b) = (line(1000, 2000, "a"), line(2000, 3000, "b"));
        // b's report, while a frame in a is still the newest: not yet
        assert!(!belongs(&[b.clone()], &[a.clone()], 1990, 0));
        assert!(belongs(&[b.clone()], &[a.clone()], 2000, 0));
        // a ends with nothing after it: only from its end on
        assert!(!belongs(&[], &[a.clone()], 1990, 0));
        assert!(belongs(&[], &[a.clone()], 2000, 0));
        // a second line joins at 1500
        let c = line(1500, 1800, "c");
        assert!(!belongs(&[a.clone(), c.clone()], &[a.clone()], 1400, 0));
        assert!(belongs(&[a.clone(), c], &[a], 1500, 0));
    }

    #[test]
    fn styles_are_stripped_like_mpvs() {
        let text = |t: &str| stripped(&[line(0, 1, t)]).pop().map(|l| l.text);
        assert_eq!(text("{\\i1}One{\\i0}\\Ntwo\\hthree").as_deref(), Some("One\ntwo three"));
        // (a drawing goes, and what's after it stays; \pos isn't one)
        assert_eq!(text("{\\pos(1,2)\\p1}m 0 0 l 5 5{\\p0}sign").as_deref(), Some("sign"));
        assert_eq!(text("{\\p1}m 0 0 l 5 5"), None);
        // (what looks like a tag but isn't)
        assert_eq!(text("a\\b {never closed").as_deref(), Some("a\\\u{2060}b \\{never closed"));
        let l = stripped(&[line(0, 1, "a"), line(0, 1, "{\\an8} "), line(0, 1, "b")]);
        assert_eq!((l.len(), l[0].text.as_str()), (1, "a\nb"));
    }
}
