//! What can stand at the end of a line that is still being typed: for Tab in a chat, and for a shell that asks completion. It goes by
//! the tables that the parser and the help go by, and looks values up in files alone, so it takes no lock and starts nothing.
use super::{args::{self, Cmd, Opt, EVERYWHERE}, chat, life, line, manage::{columns, title, written}, out::clean, pick::{self, stem, Place}, setup, timers, Answer, Ctx, No, COMMANDS, OPTIONS};
use crate::{aws, clen, cut, evidence, prefs::{self, Kind}, profile, provider, s, schedule, store, unix, V};
use serde_json::json;
use std::{fs, path::{is_separator, Path, PathBuf, MAIN_SEPARATOR}};

/// The newest sessions of each project, which are the ones that are looked at.
const NEWEST: usize = 60;
/// Rows that a list has at a console.
const ROWS: usize = 40;

/// Where the answers are looked up. The prompt of a chat is read on a thread of its own, so nothing of the engine is in here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Eyes { pub data: PathBuf,
    /// The project and the model that count where the line names none.
    pub project: Option<String>, pub model: Option<String>,
    /// The line is typed in a chat, which has words of its own. Its project may work in a folder of this computer.
    pub chat: bool, pub folder: Option<PathBuf> }
/// A word that can stand there, and what it means.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer { pub word: String, pub what: String }
impl Offer { fn new(word: &str, what: &str) -> Offer { Offer { word: word.into(), what: what.into() } } }
/// All of them. Where a file or a folder is meant, `paths` says which, and whoever asked looks there.
#[derive(Default)]
struct Found { all: Vec<Offer>, paths: Option<&'static str> }

/// The words before the one that is typed, as the parser takes them.
#[derive(Default)]
struct Before<'a> { words: Vec<&'a str>, flags: Vec<(&'static str, &'a str)>,
    /// The option that the next word is the value of.
    open: Option<&'static Opt> }
impl<'a> Before<'a> {
    /// None where nothing can be said about what follows: it belongs to a command given to shell, or is not understood.
    fn read(commands: &[&Cmd], said: &'a [String]) -> Option<Before<'a>> {
        let mut b = Before::default();
        for w in said.iter().map(String::as_str) {
            if let Some(o) = b.open.take() { b.flags.push((o.name, w)); continue }
            let word = !w.starts_with('-') || w == "-";
            if w == "--" || word && !w.contains(char::is_whitespace) && commands.iter().any(|c| args::endless(c) && c.name.split(' ').eq(b.words.iter().copied())) { return None }
            if word { b.words.push(w); continue }
            let (o, value) = if let Some(long) = w.strip_prefix("--") {
                let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
                (OPTIONS.iter().find(|o| o.name == name)?, value)
            } else {
                let short = w[1..].chars().next()?;
                (OPTIONS.iter().find(|o| o.short == Some(short))?, Some(&w[1 + short.len_utf8()..]).filter(|v| !v.is_empty()))
            };
            match value { None if !o.value.is_empty() => b.open = Some(o), v => b.flags.push((o.name, v.unwrap_or_default())) }
        }
        Some(b)
    }
    fn flag(&self, name: &str) -> Option<&'a str> { self.flags.iter().find(|f| f.0 == name).map(|f| f.1) }
}
/// The option whose value a word holds as well, as in --project=Al, and where the value begins in it.
fn value_of(part: &str) -> (Option<&'static Opt>, usize) {
    part.strip_prefix("--").and_then(|p| p.split_once('=')).and_then(|(n, _)| OPTIONS.iter().find(|o| o.name == n && !o.value.is_empty()).map(|o| (Some(o), n.len() + 3))).unwrap_or((None, 0))
}
/// The next word of every command whose name begins with these words.
fn names(commands: &[&Cmd], words: &[&str]) -> Vec<Offer> {
    let mut all: Vec<Offer> = vec![];
    for c in commands {
        let own: Vec<&str> = c.name.split(' ').collect();
        let Some([word, rest @ ..]) = own.strip_prefix(words) else { continue };
        if all.iter().any(|o| o.word == *word) { continue }
        let verbs = || commands.iter().filter_map(|c| c.name.strip_prefix(word)?.strip_prefix(' ')).collect::<Vec<_>>().join(", ");
        all.push(Offer::new(word, &if rest.is_empty() { args::brief(c).to_string() } else { verbs() }));
    }
    all
}
fn begins(word: &str, part: &str) -> bool { word.to_lowercase().starts_with(&part.to_lowercase()) }
/// Those that begin with what is typed. If none does, those that have it anywhere in them, and only then those that mean something with it.
fn fitting(mut all: Vec<Offer>, part: &str) -> Vec<Offer> {
    let low = part.to_lowercase();
    let better: [&dyn Fn(&Offer) -> bool; 2] = [&|o| begins(&o.word, part), &|o| o.word.to_lowercase().contains(&low)];
    for fits in better { if all.iter().any(fits) { all.retain(fits); return all } }
    all.retain(|o| o.what.to_lowercase().contains(&low));
    all
}

impl Eyes {
    fn cfg(&self) -> V { profile::settings(&self.data).unwrap_or_else(|_| json!({})) }
    /// The commands that a line can begin with here.
    fn commands(&self) -> Vec<&'static Cmd> {
        let here = |c: &&Cmd| !self.chat || !["run", "chat", "serve", "completion", "version", "help"].contains(&c.name);
        chat::OWN.iter().filter(|_| self.chat).chain(COMMANDS.iter().filter(here)).collect()
    }
    /// What can follow these words and begins with `part`, or is the value of an option that `part` names itself.
    fn look(&self, said: &[String], part: &str, of: Option<&'static Opt>) -> Found {
        let commands = self.commands();
        let Some(b) = Before::read(&commands, said) else { return Found::default() };
        // A new name is made up, and one that confirms something is typed on purpose.
        if let Some(o) = of.or(b.open) { return self.values(match o.name { "aws-profile" => "AWS", _ if o.value == "NAME" => "", _ => o.value }, &b, part) }
        let within = |c: &Cmd| { let n = c.name.split(' ').count(); (b.words.len() >= n && c.name.split(' ').eq(b.words[..n].iter().copied())).then_some(n) };
        if part.starts_with('-') {
            // A group alone lists what is in it.
            let list = b.words.first().map(|g| format!("{g} list"));
            let cmd = commands.iter().find(|c| within(c).is_some()).or_else(|| commands.iter().find(|c| Some(c.name) == list.as_deref()));
            return Found { all: self.options(cmd.copied(), &b, part), paths: None }
        }
        let mut found = Found { all: names(&commands, &b.words), paths: None };
        if self.chat && b.words.is_empty() { found.all.extend(line::all().map(|(w, what)| Offer::new(w, what))) }
        // Commands are written in one way only.
        found.all.retain(|o| o.word.starts_with(part));
        for c in commands.iter().filter(|c| !args::endless(c) || c.name == "command") {
            let Some(arg) = within(c).and_then(|n| c.args.split_whitespace().nth(b.words.len() - n)) else { continue };
            let more = self.values(arg, &b, part);
            found.all.extend(more.all);
            found.paths = found.paths.or(more.paths);
        }
        found
    }
    /// The options that a command takes and does not have yet.
    fn options(&self, cmd: Option<&Cmd>, b: &Before, part: &str) -> Vec<Offer> {
        let own = cmd.is_some_and(|c| chat::OWN.iter().any(|o| o.name == c.name));
        let has = |all: &str, o: &Opt| all.split(' ').any(|n| n == o.name);
        let fits = |o: &&Opt| b.flag(o.name).is_none() && match cmd {
            Some(c) if self.chat => has(c.options, o) || !own && has("json quiet wait", o),
            Some(c) => args::takes(c, o.name),
            None => has(EVERYWHERE, o) || o.name == "version",
        };
        // The short form of one stands for the long one.
        let short = part.chars().nth(1).filter(|c| *c != '-' && part.chars().count() == 2);
        OPTIONS.iter().filter(fits).filter(|o| if short.is_some() { o.short == short } else { o.name.starts_with(part.trim_start_matches('-')) }).map(|o| Offer::new(&format!("--{}", o.name), o.help)).collect()
    }
    /// The values that a word of the tables stands for, such as PROJECT.
    fn values(&self, what: &str, b: &Before, part: &str) -> Found {
        let list = |all: &[(&str, &str)]| all.iter().map(|(w, what)| Offer::new(w, what)).collect::<Vec<_>>();
        let path = |of| Found { all: vec![], paths: Some(of) };
        let all = match what.trim_matches(['[', ']', '.']) {
            "PROJECT" => self.projects(b, part),
            "SESSION" => self.sessions(b, part),
            "MODEL" => self.models(),
            "LEVEL" => self.efforts(b),
            "MODE" => list(&[("vm", "in a virtual machine of the project's own"), ("local", "in a folder of this computer")]),
            "HOW" => list(&[("ask", "each command is asked for at the console"), ("confined", "they run, because Windows holds them to the folder")]),
            "FORMAT" => store::FORMATS.iter().map(|f| Offer::new(f, "")).collect(),
            "AWS" => aws::profiles().iter().map(|p| Offer::new(p, "")).collect(),
            "PROVIDER" if b.words == ["provider", "login"] => list(&[("claude", "Claude Code"), ("codex", "Codex"), ("aws", "Bedrock")]),
            // A signed-in client takes no key, and its sign-in is its own.
            "PROVIDER" => pick::providers(&self.cfg()).iter().filter(|(_, id)| b.words == ["model", "refresh"] || !setup::plan(id)).map(|(w, id)| Offer::new(w, &setup::title(id))).collect(),
            "KEY" => setup::keys().into_iter().map(|k| Offer::new(k, setup::explained(k))).collect(),
            "VALUE" => match b.words.get(2) {
                Some(&"subagent") => { let mut all = list(&[("off", "")]); all.extend(self.models()); all }
                Some(&"writer") => list(&[("anthropic", ""), ("zen", "")]),
                Some(k) => match prefs::spec(k).map(|x| &x.kind) { Some(Kind::Choices(all)) => all.iter().map(|c| Offer::new(c, "")).collect(), _ => vec![] },
                None => vec![],
            },
            "TIMER" => self.one(b).map_or(vec![], |p| schedule::pending(&p.folder).iter().map(|t| Offer::new(&timers::id(t).to_string(), &format!("{}: {}", timers::when(t, unix()), timers::about(t)))).chain([Offer::new("all", "every timer of the project")]).collect()),
            "NAME" if b.words == ["evidence", "remove"] || b.words == ["evidence", "verify"] => self.one(b).and_then(|p| evidence::records(&p.folder).ok()).unwrap_or_default().iter().map(|r| Offer::new(s(&r["name"]), s(&r["source"]))).collect(),
            "COMMAND" | "VERB" => names(&COMMANDS.iter().collect::<Vec<_>>(), &b.words[1..]),
            "LINE" => line::all().map(|(w, what)| Offer::new(w, what)).collect(),
            "DIR" => return path("folder"),
            "FILE" | "SOURCE" => return path("file"),
            // The other way round it is a name in the VM.
            "DEST" if b.words.first() == Some(&"file") && b.words.get(1) == Some(&"get") => return path("file"),
            _ => vec![],
        };
        Found { all: fitting(all, part), paths: None }
    }
    /// The projects that the line may mean: the one it names, else the one in use, else all that are open.
    fn places(&self, b: &Before) -> Vec<Place> {
        let said = b.flag("project");
        match pick::used(&self.data, said.or(self.project.as_deref())) { Ok(p) => vec![p], Err(_) if said.is_some() => vec![], Err(_) => pick::places(&self.data).into_iter().filter(|p| !p.archived).collect() }
    }
    fn one(&self, b: &Before) -> Option<Place> { let mut all = self.places(b); if all.len() == 1 { all.pop() } else { None } }
    fn projects(&self, b: &Before, part: &str) -> Vec<Offer> {
        let kept = b.words == ["project", "restore"];
        let places = if b.words.first() == Some(&"trash") { life::gone(&self.data) } else { pick::places(&self.data).into_iter().filter(|p| p.archived == kept).collect() };
        places.iter().map(|p| {
            let name = p.name.to_lowercase();
            let by_id = places.iter().filter(|o| o.name.to_lowercase() == name).count() > 1 || !part.is_empty() && begins(&p.id, part) && !begins(&p.name, part);
            let what = p.local.as_ref().map_or("has a VM".into(), |o| format!("works in {}", o.dir.display()));
            if by_id { Offer::new(&p.id, &format!("{} · {what}", p.name)) } else { Offer::new(&p.name, &what) }
        }).collect()
    }
    /// A session goes by its name if it has one. What it is about finds it as well.
    fn sessions(&self, b: &Before, part: &str) -> Vec<Offer> {
        let (cfg, places) = (self.cfg(), self.places(b));
        places.iter().flat_map(|p| {
            let names = pick::names(&cfg, p);
            let of = if places.len() > 1 { format!("{} · ", p.name) } else { String::new() };
            profile::chats(&p.folder).iter().take(NEWEST).map(|c| {
                let id = stem(c);
                let name = names.iter().find(|n| n.0 == id && (part.is_empty() || !begins(&id, part) || begins(&n.1, part))).map(|n| n.1.clone());
                Offer::new(&name.unwrap_or(id), &format!("{of}{} · {}", written(c).1, title(c, 60)))
            }).collect::<Vec<_>>()
        }).collect()
    }
    fn models(&self) -> Vec<Offer> { let cfg = self.cfg(); pick::models(&cfg, false).iter().map(|c| Offer::new(&c.full(), &format!("{} · {}", c.label, c.billing(&cfg)))).collect() }
    /// The efforts of the model that the line names, else of the one in use, else all there are.
    fn efforts(&self, b: &Before) -> Vec<Offer> {
        let cfg = self.cfg();
        let model = b.flag("model").or(self.model.as_deref()).and_then(|m| pick::model(&cfg, m, |_| true).ok()).or_else(|| pick::saved(&cfg));
        model.map_or_else(|| vec!["default", "low", "medium", "high", "xhigh", "max"], |c| provider::efforts(&c.provider, &provider::metadata(&cfg, &c.provider, &c.id))).iter().map(|l| Offer::new(l, "")).collect()
    }
}
/// The files and folders whose path begins with what is typed. One in the network is left alone, because looking for it can take long.
fn paths(base: &Path, typed: &str, folders: bool) -> Vec<Offer> {
    let at = typed.rfind(is_separator).map_or(0, |i| i + 1);
    let (dir, name) = typed.split_at(at);
    if dir.starts_with(r"\\") || dir.starts_with("//") { return vec![] }
    let sep = dir.chars().last().unwrap_or(MAIN_SEPARATOR);
    let mut all: Vec<Offer> = fs::read_dir(base.join(dir)).into_iter().flatten().flatten().filter_map(|e| {
        let own = e.file_name().into_string().ok().filter(|n| begins(n, name) && (name.starts_with('.') || !n.starts_with('.')))?;
        let folder = e.path().is_dir();
        (folder || !folders).then(|| Offer { word: format!("{dir}{own}{}", if folder { sep.to_string() } else { String::new() }), what: String::new() })
    }).collect();
    all.sort_by_key(|o| o.word.to_lowercase());
    all
}

/// What Tab does to a line in a chat.
#[derive(Debug, PartialEq)]
pub enum Tab {
    Nothing,
    /// This follows what is typed.
    More(String),
    /// The line is this from now on.
    Instead(String),
    /// There are several ways to go on.
    Several(Vec<Offer>) }
/// What Tab does behind `line`, which is what stands before the cursor. What is typed is never taken away without something in its place.
pub fn tab(eyes: &Eyes, line: &str) -> Tab {
    let Some(rest) = line.strip_prefix('/') else {
        // A message, or a command for the project's folder. Both name files in it.
        let (Some(folder), own) = (&eyes.folder, line.starts_with('!')) else { return Tab::Nothing };
        let from = line.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(own as usize, |(i, c)| i + c.len_utf8());
        let typed = line[from..].trim_start_matches(['(', '[', '"', '\'', '`', '@']);
        let mut all = if typed.is_empty() { vec![] } else { paths(folder, typed, false) };
        // PowerShell would take a name with a space in it for two.
        if own { all.retain(|o| !o.word.contains(char::is_whitespace)) }
        return settle(all, &line[..line.len() - typed.len()], typed, Quotes::Never)
    };
    let (mut words, open) = chat::pieces(rest);
    let part = if open.is_some() { words.pop().unwrap_or_default() } else { String::new() };
    let (of, n) = value_of(&part);
    let (from, quote) = open.unwrap_or((rest.len(), None));
    // The place where the word begins that is typed, or the value in it, with the quote before it if there is one.
    let (at, quotes) = match quote {
        Some((at, q)) if at == from && n == 0 || at == from + n => (at, Quotes::Open(q)),
        Some(_) => return Tab::Nothing,
        None if rest[from..] == part => (from + n, Quotes::Needed),
        // It is between quotes, and they are closed already.
        None => (from, Quotes::Closed),
    };
    let typed = &part[if matches!(quotes, Quotes::Closed) { 0 } else { n }..];
    let found = eyes.look(&words, typed, of);
    let all = match found.paths { Some(kind) if found.all.is_empty() => paths(Path::new("."), typed, kind == "folder"), _ => found.all };
    settle(all, &line[..at + 1], typed, quotes)
}
/// How a word is written that has a space in it.
#[derive(Clone, Copy)]
enum Quotes { Never, Needed, Open(char), Closed }
/// The step from what is typed to what is offered. `head` is the line up to there.
fn settle(all: Vec<Offer>, head: &str, typed: &str, quotes: Quotes) -> Tab {
    let put = |word: &str, whole: bool| {
        // A folder is not the end of a path.
        let whole = whole && !word.ends_with(is_separator);
        let wants = matches!(quotes, Quotes::Needed | Quotes::Closed) && word.contains(char::is_whitespace);
        let end = match quotes { Quotes::Open(q) if whole => format!("{q} "), _ if whole => " ".into(), _ => String::new() };
        if begins(word, typed) && !wants && !(matches!(quotes, Quotes::Closed) && clen(word) > clen(typed)) || matches!(quotes, Quotes::Closed) && word.to_lowercase() == typed.to_lowercase() {
            return Tab::More(word.chars().skip(clen(typed)).collect::<String>() + &end)
        }
        let q = match quotes { Quotes::Open(q) => q.to_string(), _ if wants => if word.contains('"') { "'" } else { "\"" }.into(), _ => String::new() };
        Tab::Instead(format!("{head}{q}{word}{}{}", if whole { &q } else { "" }, if whole { " " } else { "" }))
    };
    match &all[..] {
        [] => Tab::Nothing,
        [one] => put(&one.word, true),
        [first, rest @ ..] => {
            let same: String = first.word.chars().enumerate().take_while(|(i, c)| rest.iter().all(|o| o.word.chars().nth(*i).is_some_and(|x| x.to_lowercase().eq(c.to_lowercase())))).map(|(_, c)| c).collect();
            if clen(&same) > clen(typed) && begins(&same, typed) { put(&same, false) } else { Tab::Several(all) }
        }
    }
}
/// A list of them for a console of this width. Names alone go beside each other.
pub fn rows(all: &[Offer], wide: usize) -> String {
    let first = all.iter().map(|o| clen(&o.word)).max().unwrap_or(0).min(48);
    let side = if all.iter().all(|o| o.what.is_empty()) { (wide.saturating_sub(1) / (first + 2)).max(1) } else { 1 };
    let mut out = String::new();
    for row in all.chunks(side).take(ROWS) {
        let text: String = row.iter().map(|o| format!("  {}{}", o.word, " ".repeat(first.saturating_sub(clen(&o.word))))).collect::<String>() + "  " + &row[0].what;
        let text = clean(&text).replace('\n', " ");
        let text = text.trim_end();
        out += &if clen(text) >= wide { format!("{}…", cut(text, wide.saturating_sub(2)).trim_end()) } else { text.to_string() };
        out.push('\n');
    }
    if all.len() > side * ROWS { out += &format!("  and {} more\n", all.len() - side * ROWS) }
    out
}

/// A text as PowerShell has it in a script. Windows PowerShell reads what a program writes in an old set of letters, so all others are
/// spelled out.
fn quoted(t: &str) -> String {
    let t = t.replace('\'', "''");
    if t.is_ascii() { return format!("'{t}'") }
    let spelled: String = t.replace('\\', r"\\").encode_utf16().map(|u| if u < 128 { (u as u8 as char).to_string() } else { format!("\\u{u:04x}") }).collect();
    format!("([regex]::Unescape('{spelled}'))")
}
/// completion: for a shell, what can stand at the end of a line. Without a line, the script that makes PowerShell ask for it.
pub fn completion(ctx: &Ctx) -> Result<Answer, No> {
    let Some((last, said)) = ctx.p.words.split_last() else {
        let exe = std::env::current_exe().map_err(|e| No::failed(format!("This program's own place could not be found. {e}")))?;
        let script = include_str!("assets/complete.ps1").replace("\r\n", "\n").replace("{NAME}", &quoted(&stem(&exe))).replace("{EXE}", &quoted(&exe.display().to_string()));
        return Ok(Answer::new(json!({"script": script}), script))
    };
    // The script puts "=" before the last word, so that an empty one is not lost on the way.
    let part = last.strip_prefix('=').unwrap_or(last);
    // The line may name another folder than this program was started with.
    let every: Vec<&Cmd> = COMMANDS.iter().collect();
    let named = Before::read(&every, said).and_then(|b| b.flag("data").map(PathBuf::from).or_else(|| b.flag("home").map(|h| Path::new(h).join("data"))));
    let eyes = Eyes { data: named.unwrap_or_else(|| ctx.world.data.clone()), project: ctx.world.var("BARYFRAME_PROJECT").map(String::from), ..Eyes::default() };
    let (of, n) = value_of(part);
    let found = eyes.look(said, &part[n..], of);
    let all: Vec<Offer> = found.all.into_iter().map(|o| Offer { word: format!("{}{}", &part[..n], o.word), what: clean(&o.what) }).collect();
    let text = columns(&all.iter().map(|o| vec![o.word.clone(), o.what.clone()]).collect::<Vec<_>>());
    Ok(Answer::new(json!({"offers": all.iter().map(|o| json!({"word": o.word, "what": o.what})).collect::<Vec<_>>(), "paths": found.paths}), text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::Rig;
    use crate::{arr, provider::MODELS};
    use std::collections::HashSet;

    /// What completion shows behind a line whose last word is still being typed.
    fn shown(rig: &Rig, line: &[&str]) -> V { let r = rig.go(&[&["completion", "--json", "--"], line].concat()).result(); assert_eq!(r["ok"], true, "{line:?}: {r}"); r }
    fn after(rig: &Rig, line: &[&str]) -> Vec<String> { arr(&shown(rig, line)["offers"]).iter().map(|o| s(&o["word"]).to_string()).collect() }

    #[test]
    fn a_line_goes_on_with_what_the_tables_know() {
        let (rig, _model) = Rig::with_model();
        let all = after(&rig, &[""]);
        assert!(["run", "chat", "project", "config", "help"].iter().all(|w| all.contains(&w.to_string())) && all.iter().collect::<HashSet<_>>().len() == all.len(), "{all:?}");
        let is = |line: &[&str], want: &[&str]| assert_eq!(after(&rig, line), want, "{line:?}");
        is(&["pro"], &["project", "provider"]);
        is(&["=pro"], &["project", "provider"]);
        is(&["project", "st"], &["status"]);
        is(&["PRO"], &[]);
        is(&["run", "--pro"], &["--project"]);
        is(&["run", "-p"], &["--project"]);
        is(&["run", "Look.", "-p", "al"], &["Alpha"]);
        is(&["run", "--project=al"], &["--project=Alpha"]);
        is(&["--ver"], &["--version"]);
        is(&["project", "--al"], &["--all"]);
        is(&["run", "-x", ""], &["vm", "local"]);
        is(&["run", "-xlocal", "--approve", "c"], &["confined"]);
        is(&["help", "project", "cr"], &["create"]);
        is(&["config", "set", "wake_timers", ""], &["both", "user", "off"]);
        is(&["config", "set", "writer", "z"], &["zen"]);
        is(&["config", "get", "wake_t"], &["wake_timers"]);
        is(&["provider", "login", ""], &["claude", "codex", "aws"]);
        is(&["provider", "set", "anth"], &["anthropic"]);
        is(&["command", "br"], &["brief"]);
        // An option is there once, and only where a command takes it.
        let left = after(&rig, &["run", "-p", "Alpha", "--json", "-"]);
        assert!(left.contains(&"--model".into()) && !["--project", "--json", "--recursive"].iter().any(|o| left.contains(&o.to_string())), "{left:?}");
        // What follows belongs to someone else, is made up, is typed on purpose, or cannot be known.
        for line in [&["run", "--", "--pro"][..], &["shell", "ls", "--js"], &["shell", "gi"], &["--nonsense", "run", "--pro"], &["project", "create", ""], &["project", "trash", "Alpha", "--confirm", ""], &["evidence", "remove", "x", "--confirm", ""],
            &["timer", "add", "daily", ""], &["run", "--max-steps", ""], &["project", "status", "Alpha", ""], &["nonsense", ""], &["config", "set", "nonsense", ""], &["file", "put", "x", ""]] { is(line, &[]) }
        is(&["shell", "--js"], &["--json"]);
        for (line, of) in [(&["file", "get", "x", ""][..], json!("file")), (&["evidence", "add", "x", ""], json!("folder")), (&["run", "-C", ""], json!("folder")), (&["run", "-f", "a"], json!("file")), (&["run", ""], V::Null)] { assert_eq!(shown(&rig, line)["paths"], of, "{line:?}") }
        // A model is found by any part of it. Its efforts are its own.
        let opus = after(&rig, &["run", "-m", "opus"]);
        assert!(opus.len() > 1 && opus.iter().all(|m| m.contains("opus")), "{opus:?}");
        is(&["run", "-m", &format!("anthropic/{}", MODELS[1].1), "-e", "d"], &["default"]);
        // A person can ask as well.
        let done = rig.go(&["completion", "--", "project", "st"]);
        assert_eq!((done.code, done.out.as_str()), (0, "status  Show what a project holds, what its VM can reach, and who is using it\n"));
    }
    #[test]
    fn names_are_found_by_what_they_stand_for() {
        let (rig, _model) = Rig::with_model();
        for name in ["My Site", "Twice", "Old"] { assert_eq!(rig.go(&["project", "create", name]).code, 0) }
        assert_eq!(rig.go(&["project", "archive", "Old"]).code, 0);
        let run = |p: &str, text: &str| rig.json(&["run", "-p", p, text]).result()["session"].as_str().unwrap().to_string();
        let (a, b, c) = (run("Alpha", "Fix the login page."), run("Alpha", "Write the summary."), run("My Site", "Elsewhere."));
        assert_eq!(rig.go(&["session", "rename", &a, "chief"]).code, 0);
        let is = |line: &[&str], want: &[&str]| assert_eq!(after(&rig, line), want, "{line:?}");
        is(&["run", "-p", "Alpha", "-s", "ch"], &["chief"]);
        is(&["run", "-p", "Alpha", "-s", &a[..5]], &[&a]);
        // Nobody knows an ID by heart, but what a session was about.
        is(&["run", "-p", "Alpha", "-s", "summary"], &[&b]);
        is(&["session", "show", "-p", "My Site", ""], &[&c]);
        is(&["session", "show", "-p", "Nowhere", ""], &[]);
        let mut every = after(&rig, &["session", "show", ""]);
        every.sort();
        let mut want = vec!["chief".to_string(), b.clone()];
        want.sort();
        // Alpha is the selected one, because it was the first.
        assert_eq!(every, want);
        is(&["project", "select", "s"], &["My Site"]);
        is(&["project", "restore", ""], &["Old"]);
        is(&["project", "archive", "Ol"], &[]);
        assert_eq!(rig.go(&["project", "trash", "Twice", "--confirm", "Twice"]).code, 0);
        is(&["trash", "restore", ""], &["Twice"]);
        is(&["project", "select", "tw"], &[]);
        assert_eq!(rig.go(&["timer", "add", "2h", "Look again.", "-p", "Alpha"]).code, 0);
        is(&["timer", "remove", ""], &["1", "all"]);
        assert!(shown(&rig, &["timer", "remove", ""])["offers"][0]["what"].as_str().unwrap().ends_with(": Look again."));
        // Two with the same name are told apart by their IDs, and another folder has its own.
        let ids: Vec<String> = pick::places(&rig.data()).iter().filter(|p| p.name == "Alpha" || p.name == "My Site").map(|p| p.id.clone()).collect();
        for id in &ids { let f = rig.data().join(id).join("project.json"); let mut v: V = serde_json::from_str(&fs::read_to_string(&f).unwrap()).unwrap(); v["name"] = json!("Same"); fs::write(&f, v.to_string()).unwrap() }
        let mut found = after(&rig, &["run", "--project", "sa"]);
        found.sort();
        let mut ids = ids;
        ids.sort();
        assert_eq!(found, ids);
        is(&["--home", &rig.home.join("nowhere").display().to_string(), "run", "--project", ""], &[]);
        // Looking changes nothing.
        assert!(!rig.data().join(".cli").join("nothing").exists() && rig.json(&["status"]).result()["runs"] == json!([]));
    }
    #[test]
    fn tab_goes_on_with_a_line_in_a_chat() {
        let (rig, _model) = Rig::with_model();
        assert_eq!(rig.go(&["project", "create", "My Site"]).code, 0);
        let id = rig.json(&["run", "-p", "Alpha", "Fix the login page."]).result()["session"].as_str().unwrap().to_string();
        let eyes = Eyes { data: rig.data(), project: Some(stem(&rig.project())), chat: true, ..Eyes::default() };
        let more = |line: &str, rest: &str| assert_eq!(tab(&eyes, line), Tab::More(rest.into()), "{line}");
        let instead = |line: &str, now: &str| assert_eq!(tab(&eyes, line), Tab::Instead(now.into()), "{line}");
        let several = |line: &str| match tab(&eyes, line) { Tab::Several(all) => all.into_iter().map(|o| o.word).collect::<Vec<_>>(), other => panic!("{line}: {other:?}") };
        let first = several("/");
        assert!(["new", "exit", "project", "shell", "brief", "gh"].iter().all(|w| first.contains(&w.to_string())) && !["run", "chat", "serve", "version"].iter().any(|w| first.contains(&w.to_string())), "{first:?}");
        assert_eq!(first.iter().collect::<HashSet<_>>().len(), first.len(), "{first:?}");
        assert_eq!(several("/pro"), ["project", "provider", "prompt"]);
        more("/proj", "ect ");
        more("/session sh", "ow ");
        more("/exit", " ");
        more("/effort h", "igh ");
        more("/new --mod", "el ");
        instead("/new -p", "/new --project ");
        assert_eq!(tab(&eyes, "/new --json"), Tab::Nothing);
        // Case does not count in a name. One with a space in it goes between quotes.
        more("/new al", "pha ");
        instead("/new my", "/new \"My Site\" ");
        instead("/new site", "/new \"My Site\" ");
        more("/new \"my", " Site\" ");
        more("/new \"My Site\"", " ");
        instead("/new --project=my", "/new --project=\"My Site\" ");
        more("/new --project=\"My S", "ite\" ");
        instead("/open login", &format!("/open {id} "));
        more(&format!("/open {}", &id[..7]), &format!("{} ", &id[7..]));
        more(&format!("/use claude/{}", &MODELS[1].1[..9]), &format!("{} ", &MODELS[1].1[9..]));
        assert!(several("/model ").starts_with(&["list".into(), "select".into(), "refresh".into()]));
        // Only as far as it is clear.
        assert_eq!(tab(&eyes, "/use anthropic/c"), Tab::More("laude-".into()));
        for line in ["", "Hello", "/nonsense x", "/new nowhere", "/shell ls -", "!ls no", " /pro", "/config set instructions x"] { assert_eq!(tab(&eyes, line), Tab::Nothing, "{line}") }
    }
    #[test]
    fn tab_goes_on_with_a_path() {
        let rig = Rig::new();
        let dir = rig.home.join("site");
        for f in ["notes.txt", "node.js", "with space.txt", "Sub/inner.txt", ".env"] { fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap(); fs::write(dir.join(f), "x").unwrap() }
        let (at, sep) = (dir.display().to_string(), MAIN_SEPARATOR);
        let eyes = Eyes { data: rig.data(), chat: true, folder: Some(dir), ..Eyes::default() };
        let is = |line: String, want: Tab| assert_eq!(tab(&eyes, &line), want, "{line}");
        let more = |t: &str| Tab::More(t.into());
        is(format!("/file put {at}{sep}not"), more("es.txt "));
        is(format!("/file put {at}{sep}su"), more(&format!("b{sep}")));
        is(format!("/file put {at}/Sub/"), more("inner.txt "));
        is(format!("/file put {at}{sep}w"), Tab::Instead(format!("/file put \"{at}{sep}with space.txt\" ")));
        is(format!("/file put \"{at}{sep}w"), more("ith space.txt\" "));
        is(format!("/project import {at}{sep}"), more(&format!("Sub{sep}")));
        is(format!("/file put {at}{sep}no"), Tab::Several(vec![Offer::new(&format!("{at}{sep}node.js"), ""), Offer::new(&format!("{at}{sep}notes.txt"), "")]));
        is(format!("/file put {at}{sep}.e"), more("nv "));
        is(format!("/file put {at}{sep}nowhere{sep}x"), Tab::Nothing);
        is("/file put //server/share/".into(), Tab::Nothing);
        // In a message and in a command for the project's folder, its files are meant.
        is("Look at not".into(), more("es.txt "));
        is("Look at (`Sub/i".into(), more("nner.txt "));
        is("What is w".into(), more("ith space.txt "));
        is("!cat no".into(), Tab::Several(vec![Offer::new("node.js", ""), Offer::new("notes.txt", "")]));
        is("!cat w".into(), Tab::Nothing);
        is("Look at ".into(), Tab::Nothing);
        // Names go beside each other, and what has more to say has a row of its own.
        let all: Vec<Offer> = (0..5).map(|i| Offer::new(&format!("file{i}"), "")).collect();
        assert_eq!(rows(&all, 20), "  file0  file1\n  file2  file3\n  file4\n");
        assert_eq!(rows(&[Offer::new("a", "one\nline \u{1b}[31mred"), Offer::new("bcd", "a text that is too long for it")], 24), "  a    one line [31mred\n  bcd  a text that is…\n");
        let many: Vec<Offer> = (0..50).map(|i| Offer::new(&format!("{i}"), "x")).collect();
        assert!(rows(&many, 80).ends_with("  39  x\n  and 10 more\n"));
    }
    #[test]
    fn the_script_for_powershell_names_this_program() {
        let rig = Rig::new();
        let r = rig.json(&["completion"]).result();
        let exe = std::env::current_exe().unwrap();
        let script = s(&r["script"]);
        assert!(script.contains(&format!("-CommandName '{0}', ('{0}' + '.exe')", stem(&exe))) && script.contains(&format!("$exe = '{}'", exe.display())) && !script.contains("{NAME}") && !script.contains("{EXE}"), "{script}");
        assert_eq!(rig.go(&["completion"]).out, script);
        assert!(script.is_ascii());
        assert_eq!((quoted(r"D:\It's").as_str(), quoted(r"D:\Grün\😀").as_str()), (r"'D:\It''s'", r"([regex]::Unescape('D:\\Gr\u00fcn\\\ud83d\ude00'))"));
    }
    /// A word of the tables that is new has to be thought of here: it has values, or it is one of those that nobody can know.
    #[test]
    fn every_word_of_the_tables_was_thought_of() {
        let known = "PROJECT SESSION MODEL LEVEL MODE HOW FORMAT PROVIDER KEY VALUE TIMER COMMAND VERB LINE DIR FILE SOURCE DEST NAME";
        let free = "- PROMPT PATH TEXT WHEN N TIME URL ID REGION LIST WORD";
        let all = COMMANDS.iter().chain(chat::OWN).flat_map(|c| c.args.split_whitespace()).chain(OPTIONS.iter().map(|o| o.value).filter(|v| !v.is_empty()));
        for w in all { let w = w.trim_matches(['[', ']', '.']); assert!(known.split(' ').chain(free.split(' ')).any(|k| k == w), "{w}") }
        for c in chat::OWN { for o in c.options.split_whitespace() { assert!(OPTIONS.iter().any(|x| x.name == o), "{o}") } }
        assert!(line::all().all(|(_, what)| !what.is_empty()));
    }
}
