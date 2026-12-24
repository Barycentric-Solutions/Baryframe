//! How a reply looks at a console with colors: headings and what stands between ** are bold, code has a color of its own, and the marks
//! step back. Only colors are added. What is on the screen, and what is copied from it, is the text as the model wrote it.
//! And how help looks there: what can be typed has the color of code, and long lines go on below their own beginning.
use crate::clen;

/// A block of code: the mark that began it and how often it stood there, how far in, and whether it shows what changed in a file.
#[derive(Clone, Copy)]
struct Block { mark: char, n: usize, indent: usize, changes: bool }
/// What a line is, which its beginning says. All of a line can have one look.
#[derive(Clone, Copy, Default, PartialEq)]
enum Line { #[default] New, Text, Heading, All(&'static str) }
const BOLD: &str = "1";
const DIM: &str = "2";
const CODE: &str = "36";
/// Code in what is bold.
const BOTH: &str = "1;36";
/// Lines that were taken out of a file, and those that came in.
const GONE: &str = "31";
const CAME: &str = "32";

/// Follows a text that comes in pieces, which end anywhere.
#[derive(Default)]
pub struct Shade {
    /// The beginning of a line or of a mark, whose meaning the next piece decides.
    held: String,
    block: Option<Block>, line: Line,
    /// Within the line: between two **, the length of the mark that began code, and the letter before.
    bold: bool, code: usize, last: char,
    /// The text is a record of a session, with commands and what they wrote, set in by four spaces. And whether this is within one.
    pub record: bool, command: bool }
impl Shade {
    /// The text with its colors, as far as it is clear what it is, or all of it. No color is left on at its end.
    pub fn take(&mut self, piece: &str, all: bool) -> String {
        let text = std::mem::take(&mut self.held) + piece;
        let (mut out, mut at, mut on) = (String::new(), 0, "");
        let mut put = |t: &str, look: &'static str| {
            if on != look && !on.is_empty() { out += "\x1b[0m" }
            if on != look && !look.is_empty() { out += &format!("\x1b[{look}m") }
            out += t;
            on = look;
        };
        while at < text.len() {
            let rest = &text[at..];
            let (mut now, ends) = rest.split_once('\n').map_or((rest, false), |(l, _)| (l, true));
            if self.line == Line::New {
                let Some(line) = self.begins(now, ends || all) else { break };
                (self.line, self.bold, self.code, self.last) = (line, false, 0, ' ');
                if line == Line::Heading {
                    let title = now.trim_start().trim_start_matches('#');
                    put(&now[..now.len() - title.len()], DIM);
                    (at, now) = (at + now.len() - title.len(), title);
                }
            }
            let n = if let Line::All(look) = self.line { put(now, look); now.len() } else { self.within(now, ends || all, &mut put) };
            at += n;
            if n < now.len() { break }
            if ends { put("\n", ""); (at, self.line) = (at + 1, Line::New) }
        }
        put("", "");
        self.held = text[at..].into();
        out
    }
    /// What a line is that begins like this. `whole` says that nothing more of it is waited for. None: that is not clear yet.
    fn begins(&mut self, l: &str, whole: bool) -> Option<Line> {
        let body = l.trim_start();
        let first = body.chars().next().unwrap_or(' ');
        let n = body.chars().take_while(|c| *c == first).count();
        let after = body.trim_start_matches(first);
        let open = !whole && after.trim().is_empty();
        if body.is_empty() && open { return None }
        if let Some(b) = self.block {
            if first == b.mark {
                if open { return None }
                if n >= b.n && after.trim().is_empty() { self.block = None; return Some(Line::All(DIM)) }
            }
            let own = l.char_indices().find(|(i, c)| *i >= b.indent || *c != ' ').map(|(_, c)| c);
            return Some(Line::All(match own { _ if !b.changes => CODE, Some('+') => CAME, Some('-') => GONE, Some('@') => CODE, _ => "" }))
        }
        if self.record {
            let said = l.starts_with("    $ ");
            self.command = said || self.command && (body.is_empty() || l.starts_with("    "));
            if self.command { return Some(Line::All(if said { "" } else { DIM })) }
        }
        match first {
            '`' | '~' if open => None,
            // Within a line, the same mark can stand around code.
            '`' | '~' if n >= 3 && !(first == '`' && after.contains('`')) => {
                if !whole { return None }
                let kind = after.trim().to_lowercase();
                self.block = Some(Block { mark: first, n, indent: l.len() - body.len(), changes: kind.starts_with("diff") || kind.starts_with("patch") });
                Some(Line::All(DIM))
            }
            '#' if n <= 6 && open => None,
            '#' if n <= 6 && (after.is_empty() || after.starts_with(' ')) => Some(Line::Heading),
            _ => Some(Line::Text),
        }
    }
    /// The marks within a line. Gives how much of it was clear. A mark at its end may go on, or wait for what makes it one.
    fn within(&mut self, t: &str, whole: bool, put: &mut impl FnMut(&str, &'static str)) -> usize {
        let mut at = 0;
        while let Some(c) = t[at..].chars().next() {
            let look = match (self.code > 0, self.bold || self.line == Line::Heading) { (true, true) => BOTH, (true, false) => CODE, (false, true) => BOLD, _ => "" };
            if !matches!(c, '`' | '*') {
                let words = &t[at..at + t[at..].find(['`', '*']).unwrap_or(t.len() - at)];
                put(words, look);
                self.last = words.chars().last().unwrap_or(' ');
                at += words.len();
                continue
            }
            let n = t[at..].bytes().take_while(|b| *b == c as u8).count();
            let next = t[at + n..].chars().next();
            if next.is_none() && !whole { return at }
            let is = if c == '`' {
                let is = if self.code == 0 { self.last != '\\' } else { self.code == n };
                if is { self.code = if self.code == 0 { n } else { 0 } }
                is
            } else {
                // Two stars are a power in "2**3" and any number of folders in "**/*.rs".
                let is = self.code == 0 && matches!(n, 2 | 3) && if self.bold { !self.last.is_whitespace() }
                    else { !self.last.is_ascii_alphanumeric() && self.last != '\\' && next.is_some_and(|c| c.is_alphanumeric() || "`\"'([{<$@#“‘„«".contains(c)) };
                if is { self.bold = !self.bold }
                is
            };
            put(&t[at..at + n], if is { DIM } else { look });
            (self.last, at) = (c, at + n);
        }
        t.len()
    }
}
/// A whole text.
pub fn shaded(t: &str, record: bool) -> String { Shade { record, ..Shade::default() }.take(t, true) }

/// Help for a console of this width, or of an unknown one. A line of it that is set in has what can be typed, and behind a gap what that does.
pub fn help(t: &str, wide: usize, color: bool) -> String {
    let put = |t: &str, look: &str| if color && !t.is_empty() { format!("\x1b[{look}m{t}\x1b[0m") } else { t.to_string() };
    t.split('\n').map(|l| {
        let from = l.len() - l.trim_start().len();
        if from < 2 {
            if let Some(line) = l.strip_prefix("Usage: ") { return format!("{} {}", put("Usage:", BOLD), put(line, CODE)) }
            if l.ends_with(':') && clen(l) < 40 { return put(l, BOLD) }
        }
        let gap = l[from..].find("  ").map_or(l.len(), |i| from + i);
        let (typed, text) = if from < 2 { ("", l) } else { l.split_at(l.len() - l[gap..].trim_start().len()) };
        let (at, mut rows) = (clen(typed), vec![String::new()]);
        let room = wide.saturating_sub(at + 1);
        for word in text.split(' ') {
            let row = rows.last_mut().expect("there is one");
            if room >= 24 && !row.is_empty() && clen(row) + 1 + clen(word) > room { rows.push(word.into()) } else { if !row.is_empty() { row.push(' ') } row.push_str(word) }
        }
        put(typed, CODE) + &rows.join(&format!("\n{}", " ".repeat(at)))
    }).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Each letter on the screen, with the look it has there.
    fn seen(t: &str) -> Vec<(char, String)> {
        let (mut all, mut look, mut rest) = (vec![], String::new(), t);
        while let Some(c) = rest.chars().next() {
            if let Some(code) = rest.strip_prefix("\x1b[") {
                let (code, more) = code.split_once('m').unwrap();
                look = if code == "0" { String::new() } else { code.into() };
                rest = more;
                continue
            }
            all.push((c, look.clone()));
            rest = &rest[c.len_utf8()..];
        }
        assert!(look.is_empty(), "a color is left on: {t:?}");
        all
    }
    /// The parts of a text that look alike, with the marks left out that step back.
    fn parts(t: &str) -> Vec<(String, String)> {
        let mut all: Vec<(String, String)> = vec![];
        let mut new = true;
        for (c, look) in seen(&shaded(t, false)) {
            if c == '\n' { new = true; continue }
            match all.last_mut() { Some(l) if l.1 == look && !new => l.0.push(c), _ => all.push((c.into(), look)) }
            new = false;
        }
        all.into_iter().filter(|p| p.1 != DIM).collect()
    }
    fn is(t: &str, want: &[(&str, &str)]) { assert_eq!(parts(t).iter().map(|p| (p.0.as_str(), p.1.as_str())).collect::<Vec<_>>(), want, "{t:?}") }

    const REPLY: &str = "# Title with `code`\n\nSome **bold *and* `code`** text, `a ** b`, ``a ` b``, 2**3 and **/*.rs.\n* one\n  * two **three**\n\n```rust\nfn main() { \"**no**\" }\n    # not a heading\n``\n````\nAfter ```it```.\n\n1. Do this:\n   ```diff\n   @@ -1 +1 @@\n   -old **x**\n   +new\n    same\n   ```\n~~~\n```\n~~~ \n#hash ####### seven\n### \n***\n\\**not** 这是**重点**内容 **open\nnext `open\nnext\n   \n```sh\nlast";

    #[test]
    fn a_reply_has_colors_and_every_letter_of_it() {
        is("# Title with `code`\nplain", &[(" Title with ", BOLD), ("code", BOTH), ("plain", "")]);
        is("a **b** c", &[("a ", ""), ("b", BOLD), (" c", "")]);
        is("- **Note:** x `y` z", &[("- ", ""), ("Note:", BOLD), (" x ", ""), ("y", CODE), (" z", "")]);
        is("``a ` b``", &[("a ` b", CODE)]);
        for plain in ["2**3 = 8", "src/**/*.rs", "**/*.rs", "* one", "***", "a \\*\\*b** c", "#hash", "####### seven", "snake_case __init__", "5 * 3 ** 2"] { is(plain, &[(plain, "")]) }
        // Nothing goes on into the next line but a block of code.
        is("**open\nnext", &[("open", BOLD), ("next", "")]);
        is("`open\nnext", &[("open", CODE), ("next", "")]);
        is("```py\nx = \"**y**\"\n# z\n```\nafter", &[("x = \"**y**\"", CODE), ("# z", CODE), ("after", "")]);
        is("````\n```\n````\nafter", &[("```", CODE), ("after", "")]);
        is("```one```\nafter", &[("one", CODE), ("after", "")]);
        is("  ```diff\n  @@ -1 @@\n  -a\n  +b\n   c\n  ```\nd", &[("  @@ -1 @@", CODE), ("  -a", GONE), ("  +b", CAME), ("   c", ""), ("d", "")]);
        is("这是**重点**内容", &[("这是", ""), ("重点", BOLD), ("内容", "")]);
    }
    /// Pieces end anywhere: within a mark, at the beginning of a line, before the letter that decides.
    #[test]
    fn it_looks_the_same_in_pieces_of_any_size() {
        let (want, letters) = (seen(&shaded(REPLY, false)), REPLY.chars().collect::<Vec<_>>());
        assert_eq!(want.iter().map(|w| w.0).collect::<String>(), REPLY);
        for size in 1..letters.len() {
            let mut s = Shade::default();
            let mut out: String = letters.chunks(size).map(|c| s.take(&c.iter().collect::<String>(), false)).collect();
            out += &s.take("", true);
            assert_eq!(seen(&out), want, "{size}");
        }
        // What is asked for early is given, and the rest of the line goes on from there.
        for cut in 1..letters.len() {
            let mut s = Shade::default();
            let (a, b): (String, String) = (letters[..cut].iter().collect(), letters[cut..].iter().collect());
            let first = s.take(&a, true);
            assert_eq!(seen(&first).iter().map(|w| w.0).collect::<String>(), a);
            assert_eq!(seen(&(first + &s.take(&b, true))).iter().map(|w| w.0).collect::<String>(), REPLY);
        }
    }
    #[test]
    fn little_waits_for_the_next_piece() {
        let mut s = Shade::default();
        for (piece, shown) in [("Hel", "Hel"), ("lo ", "lo "), ("*", ""), ("*", ""), ("W", "**W"), ("orld**", "orld"), (".", "**."), ("\n", "\n"), ("#", ""), ("# ", ""), ("T", "## T"), ("\n``", "\n"), ("`", ""), ("sh", ""), ("\n", "```sh\n"), ("ls", "ls"), ("\n  ", "\n"), ("x", "  x")] {
            assert_eq!(seen(&s.take(piece, false)).iter().map(|w| w.0).collect::<String>(), shown, "{piece:?}");
        }
    }
    #[test]
    fn help_fits_the_console() {
        let t = "Usage: x run [PROMPT]\n\nGive a model one prompt and wait for the end of its turn, however long it takes.\n\nOptions:\n  -p, --project PROJECT  The project: its ID, the start of its ID, or its name.\n      --create           Make it.\n\nLike this:\n  git diff | x run \"Look.\" -\n";
        assert_eq!(help(t, 200, false), t);
        assert_eq!(help(t, 0, false), t);
        assert_eq!(seen(&help(t, 0, true)).iter().map(|w| w.0).collect::<String>(), t);
        let narrow = help(t, 60, false);
        assert!(narrow.lines().all(|l| clen(l) < 60), "{narrow}");
        assert_eq!(narrow.split_whitespace().collect::<Vec<_>>(), t.split_whitespace().collect::<Vec<_>>());
        assert!(narrow.contains("  -p, --project PROJECT  The project: its ID, the start of\n                         its ID, or its name.\n      --create           Make it.\n"), "{narrow}");
        let got = seen(&help(t, 0, true));
        let look = |of: &str| got[t[..t.find(of).unwrap()].chars().count()].1.as_str();
        assert_eq!(["Usage", "x run", "Give", "Options", "--project", "The project", "Like", "git"].map(look), [BOLD, CODE, "", BOLD, CODE, "", BOLD, CODE]);
        // Where a text would have next to no room, the console wraps it.
        assert_eq!(help(t, 40, false).lines().find(|l| l.contains("--project")).unwrap(), "  -p, --project PROJECT  The project: its ID, the start of its ID, or its name.");
    }
    #[test]
    fn a_record_tells_commands_from_what_was_said() {
        let t = "## You\n\nLook.\n\n    $ grep '**a' x\n      y\n    # **b**\n\n    more `c\n\nIt is **so**:\n\n    - four in\n";
        let got = seen(&shaded(t, true));
        assert_eq!(got.iter().map(|w| w.0).collect::<String>(), t);
        let look = |of: &str| { let at = t[..t.find(of).unwrap()].chars().count(); got[at].1.as_str() };
        assert_eq!(["You", "Look", "$ grep", "**a", "y\n", "# **b", "more", "c\n", "so", "- four"].map(look), [BOLD, "", "", "", DIM, DIM, DIM, DIM, BOLD, ""]);
    }
}
