//! Discord's flavour of Markdown, parsed into styled runs the chat view can draw.
//!
//! Parsing happens at draw time instead of being cached on each message: messages are
//! short, the view is only rebuilt when something changes, and a cache would cost
//! memory for every message kept in history.

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const UNDERLINE: u8 = 4;
pub const STRIKE: u8 = 8;
pub const CODE: u8 = 16;
pub const SPOILER: u8 = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: u8,
    /// Which spoiler of the message this run belongs to, so one click reveals the
    /// whole spoiler even when it spans several styled runs.
    pub spoiler: u16,
    /// A masked link, `[words](https://…)`: the run's text opens this address.
    pub link: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Line {
    Normal,
    Heading(u8),
    /// `-# small grey text`
    Sub,
    Quote,
    Bullet,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(Line, Vec<Run>),
    Code(String),
}

/// True when the text can't contain any formatting, so the caller can skip parsing.
pub fn is_plain(s: &str) -> bool {
    !s.contains(['*', '_', '~', '`', '|', '>', '#', '-', '\\', '['])
}

pub fn parse(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut spoilers = 0u16;
    let mut rest = src;
    // Code fences win over everything else, so cut them out first. An unclosed
    // fence stays as text, like in Discord.
    while let Some(open) = rest.find("```")
        && let Some(len) = rest[open + 3..].find("```")
    {
        text_lines(&rest[..open], &mut spoilers, &mut out);
        out.push(Block::Code(strip_lang(&rest[open + 3..open + 3 + len]).to_owned()));
        rest = &rest[open + 6 + len..];
    }
    text_lines(rest, &mut spoilers, &mut out);
    out
}

fn text_lines(s: &str, spoilers: &mut u16, out: &mut Vec<Block>) {
    // Blank lines next to a fence come from the fence's own line breaks.
    let s = s.trim_matches('\n');
    if s.is_empty() {
        return;
    }
    for raw in s.split('\n') {
        let (kind, body) = line_kind(raw);
        let mut runs = Vec::new();
        inline(body, 0, spoilers, 0, &mut runs);
        out.push(Block::Text(kind, runs));
    }
}

/// The text without its marks, for one-line previews (reply lines,
/// notifications). Spoilers stay hidden there, as in Discord.
pub fn plain(src: &str) -> String {
    if is_plain(src) {
        return src.replace('\n', " ");
    }
    let mut out = String::new();
    for block in parse(src) {
        if !out.is_empty() {
            out.push(' ');
        }
        match block {
            Block::Code(c) => out.push_str(&c.replace('\n', " ")),
            Block::Text(_, runs) => {
                for r in runs {
                    if r.style & SPOILER != 0 {
                        out.push_str("▒▒▒");
                    } else {
                        out.push_str(&r.text);
                    }
                }
            }
        }
    }
    out
}

/// A fence's first line names the language (```rust). Discord hides it.
fn strip_lang(code: &str) -> &str {
    let code = match code.split_once('\n') {
        Some((first, rest)) if !first.contains(char::is_whitespace) => rest,
        _ => code,
    };
    code.strip_suffix('\n').unwrap_or(code)
}

fn line_kind(l: &str) -> (Line, &str) {
    for (p, k) in [
        ("### ", Line::Heading(3)),
        ("## ", Line::Heading(2)),
        ("# ", Line::Heading(1)),
        ("-# ", Line::Sub),
        ("> ", Line::Quote),
        ("- ", Line::Bullet),
        ("* ", Line::Bullet),
    ] {
        if let Some(rest) = l.strip_prefix(p) {
            return (k, rest);
        }
    }
    (Line::Normal, l)
}

const MARKS: [(&str, u8); 6] = [("**", BOLD), ("__", UNDERLINE), ("~~", STRIKE), ("||", SPOILER), ("*", ITALIC), ("_", ITALIC)];

/// `[words](https://address)` at the start of `s`: the words, the address
/// and how many bytes it took. Like Discord, only web addresses count, and
/// the words can't be empty or span lines.
fn masked_link(s: &str) -> Option<(&str, &str, usize)> {
    let rest = s.strip_prefix('[')?;
    let close = rest.find("](")?;
    let label = &rest[..close];
    if label.trim().is_empty() || label.contains(['\n', '[', ']']) {
        return None;
    }
    let after = &rest[close + 2..];
    let end = after.find(')')?;
    let url = &after[..end];
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(char::is_whitespace) {
        return None;
    }
    Some((label, url, 1 + close + 2 + end + 1))
}

fn inline(s: &str, style: u8, spoilers: &mut u16, spoiler: u16, out: &mut Vec<Run>) {
    let mut buf = String::new();
    let mut i = 0;
    let flush = |buf: &mut String, out: &mut Vec<Run>| {
        if !buf.is_empty() {
            out.push(Run { text: std::mem::take(buf), style, spoiler, link: None });
        }
    };
    'outer: while i < s.len() {
        let rest = &s[i..];
        // Links and <@mentions> are taken whole: their underscores and stars are not formatting.
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            buf.push_str(&rest[..end]);
            i += end;
            continue;
        }
        if rest.starts_with('<')
            && let Some(end) = rest.find('>')
            && !rest[..end].contains(char::is_whitespace)
        {
            buf.push_str(&rest[..=end]);
            i += end + 1;
            continue;
        }
        if let Some((label, url, used)) = masked_link(rest) {
            flush(&mut buf, out);
            out.push(Run { text: label.to_owned(), style, spoiler, link: Some(url.to_owned()) });
            i += used;
            continue;
        }
        if let Some(c) = rest.strip_prefix('\\').and_then(|r| r.chars().next())
            && c.is_ascii_punctuation()
        {
            buf.push(c);
            i += 1 + c.len_utf8();
            continue;
        }
        if let Some(r) = rest.strip_prefix('`') {
            let ticks = if r.starts_with('`') { 2 } else { 1 };
            let fence = &rest[..ticks];
            if let Some(end) = rest[ticks..].find(fence).filter(|e| *e > 0) {
                flush(&mut buf, out);
                out.push(Run { text: rest[ticks..ticks + end].to_owned(), style: style | CODE, spoiler, link: None });
                i += ticks * 2 + end;
                continue;
            }
        }
        for (mark, flag) in MARKS {
            if !rest.starts_with(mark) || (flag == ITALIC && !opens_italic(s, i, mark)) {
                continue;
            }
            let from = mark.len();
            if let Some(end) = find_close(&rest[from..], mark).filter(|e| *e > 0) {
                flush(&mut buf, out);
                let (sp, flags) = if flag == SPOILER {
                    *spoilers += 1;
                    (*spoilers, style | SPOILER)
                } else {
                    (spoiler, style | flag)
                };
                inline(&rest[from..from + end], flags, spoilers, sp, out);
                i += from * 2 + end;
                continue 'outer;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        buf.push(c);
        i += c.len_utf8();
    }
    flush(&mut buf, out);
}

/// `snake_case_words` and `2 * 3 * 4` must stay as typed, like in Discord.
fn opens_italic(s: &str, i: usize, mark: &str) -> bool {
    let next_is_space = s[i + 1..].starts_with(char::is_whitespace);
    let prev_is_word = s[..i].chars().next_back().is_some_and(char::is_alphanumeric);
    !next_is_space && !(mark == "_" && prev_is_word)
}

fn find_close(s: &str, mark: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = s[from..].find(mark) {
        let mut at = from + p;
        // In `***both***` the closing `**` is the last two stars, not the first two.
        if mark.len() == 2 && !mark.starts_with(['~', '|']) {
            let c = mark.as_bytes()[0];
            let run = s.as_bytes()[at..].iter().take_while(|b| **b == c).count();
            at += run - 2;
        }
        let after = &s[at + mark.len()..];
        // A lone `*` must not close on the first star of a `**`.
        let doubled = mark.len() == 1 && after.starts_with(mark);
        let before_space = s[..at].ends_with(char::is_whitespace);
        let word_after = mark == "_" && after.starts_with(char::is_alphanumeric);
        if doubled {
            from = at + 2;
            continue;
        }
        if !before_space && !word_after {
            return Some(at);
        }
        from = at + mark.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(s: &str) -> Vec<(String, u8)> {
        match &parse(s)[..] {
            [Block::Text(_, r)] => r.iter().map(|r| (r.text.clone(), r.style)).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn inline_styles() {
        assert_eq!(runs("a **b** c"), vec![("a ".into(), 0), ("b".into(), BOLD), (" c".into(), 0)]);
        assert_eq!(
            runs("*i* __u__ ~~s~~"),
            vec![("i".into(), ITALIC), (" ".into(), 0), ("u".into(), UNDERLINE), (" ".into(), 0), ("s".into(), STRIKE)]
        );
        assert_eq!(runs("***bi***"), vec![("bi".into(), BOLD | ITALIC)]);
        assert_eq!(runs("`a **b**`"), vec![("a **b**".into(), CODE)]);
        assert_eq!(runs("||x **y**||").iter().map(|r| r.1 & SPOILER).collect::<Vec<_>>(), vec![SPOILER, SPOILER]);
    }

    #[test]
    fn leaves_plain_text_alone() {
        assert_eq!(runs("snake_case_name"), vec![("snake_case_name".into(), 0)]);
        assert_eq!(runs("2 * 3 * 4"), vec![("2 * 3 * 4".into(), 0)]);
        assert_eq!(runs("https://x.y/a_b_c_d"), vec![("https://x.y/a_b_c_d".into(), 0)]);
        assert_eq!(runs("<@12_3>"), vec![("<@12_3>".into(), 0)]);
        assert_eq!(runs(r"\*no\*"), vec![("*no*".into(), 0)]);
        assert_eq!(runs("**open"), vec![("**open".into(), 0)]);
        assert!(is_plain("مرحبا يا عمر"));
    }

    #[test]
    fn arabic_inside_styles() {
        assert_eq!(runs("**مرحبا** بيك"), vec![("مرحبا".into(), BOLD), (" بيك".into(), 0)]);
    }

    #[test]
    fn plain_previews() {
        assert_eq!(plain("**hi** ||there|| `x`\n> q"), "hi ▒▒▒ x q");
        assert_eq!(plain("no marks\nhere"), "no marks here");
    }

    #[test]
    fn blocks() {
        let b = parse("# Title\n> quoted\n- item\n-# small\n```rust\nfn main() {}\n```\nafter");
        assert_eq!(
            b,
            vec![
                Block::Text(Line::Heading(1), vec![Run { text: "Title".into(), style: 0, spoiler: 0, link: None }]),
                Block::Text(Line::Quote, vec![Run { text: "quoted".into(), style: 0, spoiler: 0, link: None }]),
                Block::Text(Line::Bullet, vec![Run { text: "item".into(), style: 0, spoiler: 0, link: None }]),
                Block::Text(Line::Sub, vec![Run { text: "small".into(), style: 0, spoiler: 0, link: None }]),
                Block::Code("fn main() {}".into()),
                Block::Text(Line::Normal, vec![Run { text: "after".into(), style: 0, spoiler: 0, link: None }]),
            ]
        );
        assert_eq!(parse("```one line```"), vec![Block::Code("one line".into())]);
        // An unclosed fence is just text.
        let link = parse("see [the docs](https://docs.rs/iced) now");
        assert_eq!(
            link,
            vec![Block::Text(
                Line::Normal,
                vec![
                    Run { text: "see ".into(), style: 0, spoiler: 0, link: None },
                    Run { text: "the docs".into(), style: 0, spoiler: 0, link: Some("https://docs.rs/iced".into()) },
                    Run { text: " now".into(), style: 0, spoiler: 0, link: None },
                ]
            )]
        );
        assert!(parse("[x](javascript:alert)").iter().all(|b| matches!(b, Block::Text(_, r) if r.iter().all(|r| r.link.is_none()))));
        assert_eq!(
            parse("```oops"),
            vec![Block::Text(Line::Normal, vec![Run { text: "```oops".into(), style: 0, spoiler: 0, link: None }])]
        );
    }
}
