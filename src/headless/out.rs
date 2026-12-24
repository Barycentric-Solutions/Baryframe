//! What this program prints. The answer goes to standard output and everything about how it came to be goes to standard
//! error, or, with --json, all of it goes to standard output as JSON Lines whose last one is the result.
use super::shade::{help, shaded, Shade};
use crate::{clen, cut, printable_char, V};
use serde_json::json;
use std::{io::Write, sync::{atomic::{AtomicBool, Ordering}, Arc}, time::Instant};

/// How a text looks at a console. A reply is Markdown, a record has commands and their output beside replies.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Look { #[default] Plain, Dim, Bold, Bad, Good, Reply, Record, Help }

pub struct Out {
    pub json: bool, pub quiet: bool,
    main: Box<dyn Write + Send>, side: Box<dyn Write + Send>,
    /// Standard output is a console: a reply is shown there while it is being written.
    pub live: bool,
    side_live: bool,
    /// Colors, for each of the two.
    pub color: (bool, bool),
    /// How many letters a line of the console has. 0: that is not known.
    pub wide: Box<dyn Fn() -> usize>,
    /// The reply that is being written, as far as its colors are known.
    shade: Shade,
    /// Nobody reads standard output any more, as a write to it has shown, or as another program says whose command this does.
    broken: bool, pub gone: Option<Arc<AtomicBool>>,
    /// The exit code of a command that another program did, which has said all there was to say.
    pub handed: Option<i32>,
    /// When this program started, or the request it is at work on.
    pub began: Instant,
    /// The id of that request, which every line of its answer has.
    request: Option<V>,
    /// Whether the last thing shown ended its line.
    whole: bool,
    /// Whether pulse() has a line on the console, which the next thing written replaces.
    drawn: bool,
    /// What a command in the VM writes to standard output and to standard error, as far as it is not text yet.
    pieces: [Pieces; 2],
}
/// Text, from a program that writes it in pieces. The end of a piece that the next one may complete is held back: a character
/// that is not whole and, for a console, a carriage return that may belong to the end of a line.
#[derive(Default)]
pub struct Pieces { rest: Vec<u8> }
impl Pieces {
    /// The text up to here, and with `last` all that is left. For a console a carriage return alone begins a new line too.
    pub fn take(&mut self, raw: &[u8], last: bool, console: bool) -> String {
        self.rest.extend_from_slice(raw);
        let back = if last { 0 } else if console && self.rest.ends_with(b"\r") { 1 } else { begun(&self.rest) };
        let text = String::from_utf8_lossy(&self.rest[..self.rest.len() - back]).into_owned();
        self.rest.drain(..self.rest.len() - back);
        if console { text.replace("\r\n", "\n").replace('\r', "\n") } else { text }
    }
}
/// How many bytes at the end begin a character of UTF-8 that is not whole.
fn begun(b: &[u8]) -> usize {
    for (i, c) in b.iter().rev().take(3).enumerate() {
        let whole = match c { 0xC2..=0xDF => 2, 0xE0..=0xEF => 3, 0xF0..=0xF4 => 4, 0x80..=0xBF => continue, _ => 1 };
        return if whole > i + 1 { i + 1 } else { 0 }
    }
    0
}
/// One JSON line. Characters outside ASCII are escaped, so the line survives a reader that expects another encoding, as Windows
/// PowerShell 5.1 does with what it takes from a pipe.
pub fn line(v: &V) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() { out.push(c) } else { let mut b = [0u16; 2]; for u in c.encode_utf16(&mut b) { out += &format!("\\u{u:04x}") } }
    }
    out
}
/// Text from a model or a program, for a console: without the characters that move the cursor, set colors or hide text.
pub fn clean(t: &str) -> String { t.replace("\r\n", "\n").chars().filter(|c| matches!(c, '\n' | '\t') || printable_char(*c) || c.is_whitespace() && !c.is_control()).collect() }
/// At most `lines` lines and `chars` characters of a text, and how many lines were left out.
pub fn short(t: &str, lines: usize, chars: usize) -> (String, usize) {
    let all: Vec<&str> = t.trim_end().lines().collect();
    let mut kept: Vec<String> = vec![];
    let mut left = chars;
    for l in all.iter().take(lines) {
        if left == 0 { break }
        let n = crate::clen(l);
        kept.push(if n > left { crate::cut(l, left) + "…" } else { l.to_string() });
        left = left.saturating_sub(n);
    }
    let gone = all.len() - kept.len();
    (kept.join("\n"), gone)
}

impl Out {
    pub fn new(json: bool, quiet: bool, main: (Box<dyn Write + Send>, bool), side: (Box<dyn Write + Send>, bool), color: bool) -> Out {
        Out { json, quiet, color: (color && main.1, color && side.1), live: main.1, side_live: side.1, main: main.0, side: side.0, wide: Box::new(|| 0), shade: Shade::default(), broken: false, gone: None, handed: None, began: Instant::now(), request: None, whole: true, drawn: false, pieces: Default::default() }
    }
    /// For the next request of serve, or the next line of chat.
    pub fn renew(&mut self, request: Option<V>, quiet: bool) { (self.request, self.quiet, self.began, self.pieces) = (request, quiet, Instant::now(), Default::default()) }
    /// A line that says the work goes on, for a person who is watching. Each one takes the place of the last.
    pub fn pulse(&mut self, what: &str, time: &str) {
        if self.json || self.quiet || !self.color.1 || !self.whole { return }
        self.drawn = true;
        // In two rows, only the second one could be written over.
        let (what, room) = (clean(what), match (self.wide)() { 0 => usize::MAX, n => n.saturating_sub(clen(time) + 5) });
        let what = if clen(&what) > room { cut(&what, room) + "…" } else { what };
        let text = format!("\r{}\x1b[K", self.paint(&format!("{what} · {time}"), Look::Dim, false));
        let _ = self.side.write_all(text.as_bytes()).and_then(|_| self.side.flush());
    }
    /// Takes the line of pulse() away.
    pub fn lift(&mut self) { if std::mem::take(&mut self.drawn) { let _ = self.side.write_all(b"\r\x1b[K").and_then(|_| self.side.flush()); } }
    /// Leaves the console as a prompt needs it, at the beginning of a line.
    pub fn rest(&mut self) {
        self.reply("", true);
        self.lift();
        if !std::mem::replace(&mut self.whole, true) { let _ = self.side.write_all(b"\n").and_then(|_| self.side.flush()); }
    }
    fn put(&mut self, t: &str) {
        self.lift();
        // A reader that has gone away is noted. The caller decides what that means for its work.
        if self.main.write_all(t.as_bytes()).and_then(|_| self.main.flush()).is_err() { self.broken = true }
    }
    /// A text as it goes to standard output (`main`) or to standard error.
    fn paint(&self, t: &str, look: Look, main: bool) -> String {
        let (live, color) = if main { (self.live, self.color.0) } else { (self.side_live, self.color.1) };
        if look == Look::Help { return help(t, if live { (self.wide)() } else { 0 }, color) }
        if !color || t.trim().is_empty() { return t.into() }
        let code = match look {
            Look::Plain | Look::Help => return t.into(),
            Look::Reply | Look::Record => return shaded(t, look == Look::Record),
            Look::Dim => "2", Look::Bold => "1", Look::Bad => "31", Look::Good => "32",
        };
        let body = t.trim_end_matches('\n');
        format!("\x1b[{code}m{body}\x1b[0m{}", &t[body.len()..])
    }
    /// One event of a run, for a program. `at` is seconds since it began. With --quiet there is only the result.
    pub fn event(&mut self, kind: &str, fields: V) {
        if !self.json || self.quiet && kind != "result" { return }
        let mut all = json!({"type": kind, "at": self.at()});
        if let Some(id) = &self.request { all["request"] = id.clone() }
        if let (Some(all), V::Object(fields)) = (all.as_object_mut(), fields) { all.extend(fields) }
        let text = line(&all) + "\n";
        self.put(&text);
    }
    pub fn at(&self) -> f64 { (self.began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0 }
    /// Progress for a person, on standard error.
    pub fn say(&mut self, t: &str, look: Look) {
        if self.json || self.quiet { return }
        self.tell(t, look);
    }
    /// Like say(), and said with --quiet as well: something went wrong, or needs an answer.
    pub fn tell(&mut self, t: &str, look: Look) {
        if self.json || t.is_empty() { return }
        self.reply("", true);
        self.lift();
        let lead = if self.whole { "" } else { "\n" };
        self.whole = true;
        let end = if t.ends_with('\n') { "" } else { "\n" };
        let text = format!("{lead}{}{end}", self.paint(&clean(t), look, false));
        let _ = self.side.write_all(text.as_bytes()).and_then(|_| self.side.flush());
    }
    /// A piece of a reply while it is being written. On a console that is the answer itself. Otherwise it is progress.
    pub fn stream(&mut self, t: &str) {
        if !self.json && !self.quiet { self.reply(&clean(t), false) }
    }
    /// The next piece, with the colors that are clear by now. With `all`, whatever is still held back for the piece after it as well.
    fn reply(&mut self, t: &str, all: bool) {
        let t = if self.live && self.color.0 { self.shade.take(t, all) } else { t.to_string() };
        if t.is_empty() { return }
        self.lift();
        self.whole = t.ends_with('\n');
        if self.live { self.put(&t) } else { let _ = self.side.write_all(t.as_bytes()).and_then(|_| self.side.flush()); }
    }
    /// Ends a line that stream() left open, and with it the reply.
    pub fn end_line(&mut self) {
        self.reply("", true);
        if !self.whole { self.reply("\n", true) }
        self.shade = Shade::default();
    }
    /// The answer, on standard output. A console gets it without control characters. A file or a program gets it as it is.
    pub fn answer(&mut self, t: &str, look: Look) {
        if self.json || t.is_empty() { return }
        self.end_line();
        let mut text = if self.live { self.paint(&clean(t), look, true) } else { t.to_string() };
        if !text.ends_with('\n') { text.push('\n') }
        self.put(&text);
    }
    /// What a command in the VM writes, while it writes it: to standard output, or with `side` to standard error. A file and a
    /// program get every byte as it is, a console gets text, and a reader of JSON gets events. The end of it comes with `last`.
    pub fn pass(&mut self, side: bool, raw: &[u8], last: bool) {
        let live = if side { self.side_live } else { self.live };
        let text = if self.json || live { self.pieces[side as usize].take(raw, last, !self.json) } else { String::new() };
        if self.json { if !text.is_empty() { self.event("output", json!({"stream": if side { "stderr" } else { "stdout" }, "text": text})) } return }
        let text = clean(&text);
        let raw = if live { text.as_bytes() } else { raw };
        if raw.is_empty() { return }
        self.lift();
        // Where this program's own lines go as well, they begin on a line of their own.
        if live || side { self.whole = raw.ends_with(b"\n") }
        let to = if side { &mut self.side } else { &mut self.main };
        if to.write_all(raw).and_then(|_| to.flush()).is_err() && !side { self.broken = true }
    }
    /// What another program writes for a command of this one, just as it comes.
    pub fn raw(&mut self, side: bool, raw: &[u8]) {
        if side || self.live { self.whole = raw.ends_with(b"\n") }
        let to = if side { &mut self.side } else { &mut self.main };
        if to.write_all(raw).and_then(|_| to.flush()).is_err() && !side { self.broken = true }
    }
    /// Whether nobody reads standard output any more.
    pub fn unread(&self) -> bool { self.broken || self.gone.as_ref().is_some_and(|g| g.load(Ordering::SeqCst)) }
    /// Whether standard output and standard error are consoles.
    pub fn consoles(&self) -> (bool, bool) { (self.live, self.side_live) }
    /// Whether a person is watching standard error.
    pub fn watched(&self) -> bool { self.side_live && !self.json }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{io, sync::{Arc, Mutex}};
    /// A writer whose text the test reads. `gone` makes it fail as a closed pipe does.
    #[derive(Clone, Default)]
    pub struct Tap { pub text: Arc<Mutex<Vec<u8>>>, pub gone: Arc<std::sync::atomic::AtomicBool> }
    impl Tap { pub fn read(&self) -> String { String::from_utf8(self.text.lock().unwrap().clone()).unwrap() } }
    impl Write for Tap {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if self.gone.load(std::sync::atomic::Ordering::SeqCst) { return Err(io::ErrorKind::BrokenPipe.into()) }
            self.text.lock().unwrap().extend_from_slice(b); Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    pub fn pair(json: bool, quiet: bool, live: bool) -> (Out, Tap, Tap) {
        let (a, b) = (Tap::default(), Tap::default());
        (Out::new(json, quiet, (Box::new(a.clone()), live), (Box::new(b.clone()), live), true), a, b)
    }

    #[test]
    fn a_line_is_ascii_and_reads_back_the_same() {
        let v = json!({"type": "x", "text": "naïve “quote” 日本 🚀\n\u{1b}[31m"});
        let l = line(&v);
        assert!(l.is_ascii() && !l.contains('\n') && !l.contains('\u{1b}'), "{l}");
        assert_eq!(serde_json::from_str::<V>(&l).unwrap(), v);
        let (mut o, main, side) = pair(true, false, false);
        o.event("start", json!({"schema": 1}));
        o.say("progress", Look::Dim); o.stream("piece"); o.answer("answer", Look::Reply); o.tell("bad", Look::Bad);
        assert!(side.read().is_empty());
        let got = main.read();
        assert!(got.starts_with(r#"{"type":"start","at":"#) && got.ends_with("\"schema\":1}\n") && got.lines().count() == 1, "{got}");
        let (mut o, main, _) = pair(true, true, false);
        o.event("start", json!({})); o.event("result", json!({}));
        assert!(main.read().lines().count() == 1 && main.read().contains("result"));
    }
    #[test]
    fn the_answer_and_the_progress_are_apart() {
        let (mut o, main, side) = pair(false, false, false);
        o.say("Project", Look::Bold); o.stream("half a "); o.stream("reply"); o.say("$ ls", Look::Dim); o.answer("done", Look::Reply);
        assert_eq!((main.read().as_str(), side.read().as_str()), ("done\n", "Project\nhalf a reply\n$ ls\n"));
        // Quiet keeps the answer and what went wrong.
        let (mut o, main, side) = pair(false, true, false);
        o.say("Project", Look::Bold); o.stream("reply"); o.answer("done", Look::Plain); o.tell("no", Look::Bad);
        assert_eq!((main.read().as_str(), side.read().as_str()), ("done\n", "no\n"));
        // On a console the reply is the answer, and colors are used.
        let (mut o, main, side) = pair(false, false, true);
        o.stream("reply"); o.say("later", Look::Dim);
        assert_eq!((main.read().as_str(), side.read().as_str()), ("reply", "\n\u{1b}[2mlater\u{1b}[0m\n"));
    }
    /// Whatever comes between two pieces of a reply finds the line as a person sees it, and nothing of the reply is kept back for long.
    #[test]
    fn a_reply_has_colors_only_at_a_console_that_has_them() {
        let (mut o, main, side) = pair(false, false, true);
        o.stream("# "); o.pulse("Thinking", "2 s"); o.stream("Ti"); o.stream("tle\n\nso **"); o.tell("no", Look::Bad); o.stream("bold** `x"); o.end_line(); o.stream("next"); o.rest(); o.answer("`a`", Look::Reply); o.answer("**b**", Look::Plain);
        let plain = |t: &str| { let mut t = t.to_string(); for c in ["0", "1", "2", "36"] { t = t.replace(&format!("\u{1b}[{c}m"), "") } t };
        assert_eq!(plain(&main.read()), "# Title\n\nso **bold** `x\nnext`a`\n**b**\n");
        assert!(main.read().starts_with("\u{1b}[2m#\u{1b}[0m\u{1b}[1m Ti\u{1b}[0m\u{1b}[1mtle\u{1b}[0m\n\nso ") && main.read().ends_with("`\u{1b}[0m\n**b**\n"), "{:?}", main.read());
        assert_eq!(side.read(), "\r\u{1b}[2mThinking · 2 s\u{1b}[0m\u{1b}[K\r\u{1b}[K\n\u{1b}[31mno\u{1b}[0m\n\n");
        // With NO_COLOR, and for a file, it is only the text.
        let (mut o, main, _) = pair(false, false, true);
        o.color = (false, false);
        o.stream("# T"); o.end_line(); o.answer("**b**", Look::Reply);
        assert_eq!(main.read(), "# T\n**b**\n");
        // Help keeps to the width of the console, also without colors.
        o.wide = Box::new(|| 32);
        o.answer("  -x  a text that is too long for it", Look::Help);
        assert!(main.read().ends_with("\n  -x  a text that is too long\n      for it\n"), "{}", main.read());
        let (mut o, main, _) = pair(false, false, false);
        o.wide = Box::new(|| 32);
        o.answer("  -x  a text that is too long for it", Look::Help);
        assert_eq!(main.read(), "  -x  a text that is too long for it\n");
    }
    #[test]
    fn a_line_that_shows_time_passing_leaves_nothing_behind() {
        let (mut o, main, side) = pair(false, false, true);
        o.pulse("Thinking", "2 s"); o.pulse("Thinking", "3 s"); o.stream("Hel");
        // Not into the middle of a reply.
        o.pulse("Thinking", "4 s"); o.stream("lo\n"); o.pulse("Running", "2 s"); o.say("done", Look::Plain);
        assert_eq!(main.read(), "Hello\n");
        let dim = |t: &str| format!("\r\u{1b}[2m{t}\u{1b}[0m\u{1b}[K");
        assert_eq!(side.read(), format!("{}{}\r\u{1b}[K{}\r\u{1b}[Kdone\n", dim("Thinking · 2 s"), dim("Thinking · 3 s"), dim("Running · 2 s")));
        // Nobody watches a file, and a program reads events.
        for (json, live) in [(false, false), (true, true)] { let (mut o, main, side) = pair(json, false, live); o.pulse("x", "2 s"); assert!(main.read().is_empty() && side.read().is_empty()) }
        // It stays within one row.
        let (mut o, _, side) = pair(false, false, true);
        o.wide = Box::new(|| 20);
        o.pulse("Everything is made ready", "1:02");
        assert_eq!(side.read(), format!("\r\u{1b}[2m{}\u{1b}[0m\u{1b}[K", "Everything … · 1:02"));
    }
    #[test]
    fn a_console_is_not_steered_by_what_a_model_writes() {
        let (mut o, main, _) = pair(false, false, true);
        o.stream("a\u{1b}[2J\u{1b}]0;title\u{7}b\r\nc\u{202e}d\te\u{9b}31m");
        assert_eq!(main.read(), "a[2J]0;titleb\ncd\te31m");
        let (mut o, main, _) = pair(false, false, false);
        o.answer("kept \u{1b}[31m **as** it is", Look::Reply);
        assert_eq!(main.read(), "kept \u{1b}[31m **as** it is\n");
    }
    /// What a command writes arrives in pieces that end anywhere.
    #[test]
    fn what_a_command_writes_goes_through_whole() {
        let raw = "naïve 日本 🚀\r\n10%\r20%\r\n".as_bytes();
        for size in 1..raw.len() {
            let send = |o: &mut Out| { for c in raw.chunks(size) { o.pass(false, c, false) } o.pass(false, b"", true) };
            let (mut o, main, side) = pair(false, false, false);
            send(&mut o);
            assert!(main.text.lock().unwrap().as_slice() == raw && side.read().is_empty(), "{size}");
            let (mut o, main, _) = pair(false, false, true);
            send(&mut o);
            assert_eq!(main.read(), "naïve 日本 🚀\n10%\n20%\n", "{size}");
            let (mut o, main, _) = pair(true, false, false);
            send(&mut o);
            let all: Vec<V> = main.read().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            assert!(all.iter().all(|e| e["type"] == "output" && e["stream"] == "stdout"));
            assert_eq!(all.iter().map(|e| crate::s(&e["text"])).collect::<String>().as_bytes(), raw, "{size}");
        }
        // The two streams do not mix, not even within a character, and bytes that are no text do no harm.
        let (mut o, main, _) = pair(true, false, false);
        o.pass(false, &[0xE6, 0x97], false); o.pass(true, b"x", false); o.pass(false, &[0xA5, 0xFF], false); o.pass(false, &[0xC3], true); o.pass(true, b"", true);
        let all: Vec<(String, String)> = main.read().lines().map(|l| { let e: V = serde_json::from_str(l).unwrap(); (crate::s(&e["stream"]).into(), crate::s(&e["text"]).into()) }).collect();
        assert_eq!(all, [("stderr".to_string(), "x".to_string()), ("stdout".into(), "日\u{fffd}".into()), ("stdout".into(), "\u{fffd}".into())]);
        // What this program says itself does not run into it, and with --quiet the command is still heard.
        let (mut o, main, side) = pair(false, true, false);
        o.pass(false, b"out", false); o.pass(true, b"err", false); o.tell("It failed.", Look::Bad);
        assert_eq!((main.read().as_str(), side.read().as_str()), ("out", "err\nIt failed.\n"));
    }
    #[test]
    fn a_reader_that_left_is_noticed_and_long_output_is_cut() {
        let (mut o, main, _) = pair(true, false, false);
        main.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!o.broken);
        o.event("step", json!({}));
        assert!(o.broken);
        assert_eq!(short("a\nb\nc\nd\n", 2, 100), ("a\nb".into(), 2));
        assert_eq!(short("abcdef\ng", 5, 3), ("abc…".into(), 1));
        assert_eq!(short("one", 5, 100), ("one".into(), 0));
        assert_eq!(short("", 5, 100), (String::new(), 0));
    }
}
