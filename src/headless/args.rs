//! The command line. The two tables, of options and of commands, are the only place either is described: parsing, the help
//! text and `help --json` all read them.
use super::{Act, No, COMMANDS, OPTIONS};
use crate::{prefs, V};
use serde_json::json;
use std::time::Duration;

/// An option means the same with every command that takes it. A `value` of "" makes it a switch.
pub struct Opt { pub name: &'static str, pub short: Option<char>, pub value: &'static str, pub help: &'static str }
#[derive(Clone, Copy)]
pub struct Cmd {
    /// "run", or a group and a verb: "project list".
    pub name: &'static str,
    /// What follows the name: "[PROMPT]". A word in brackets may be left out, and "..." is any number of words. At the end of a
    /// line it takes all that is left as it is, options too.
    pub args: &'static str,
    pub help: &'static str,
    /// The options it takes besides EVERYWHERE, by name.
    pub options: &'static str,
    /// Shown under the options.
    pub more: &'static str,
    /// What its result line has beside the fields of every result, with a question mark after one that is there only when it
    /// applies. The tests hold every command to it.
    pub gives: &'static str,
    pub act: Act,
}
/// Every command takes these.
pub const EVERYWHERE: &str = "json quiet home data wait help";

#[derive(Debug, Default, Clone)]
pub struct Parsed { flags: Vec<(&'static str, String)>, pub words: Vec<String> }
impl Parsed {
    /// Only words, for a command that another one runs.
    pub fn of(words: Vec<String>) -> Parsed { Parsed { words, ..Parsed::default() } }
    pub fn has(&self, name: &str) -> bool { self.flags.iter().any(|f| f.0 == name) }
    pub fn get(&self, name: &str) -> Option<&str> { self.flags.iter().find(|f| f.0 == name).map(|f| f.1.as_str()) }
    pub fn word(&self, i: usize) -> Option<&str> { self.words.get(i).map(String::as_str) }
    pub fn time(&self, name: &str) -> Result<Option<Duration>, No> {
        self.get(name).map(|t| time(t).ok_or_else(|| No::usage(format!("--{name} needs a time such as 90, 90s, 10m or 1h30m.")))).transpose()
    }
    pub fn number(&self, name: &str) -> Result<Option<i64>, No> {
        self.get(name).map(|t| t.trim().parse().map_err(|_| No::usage(format!("--{name} needs a whole number.")))).transpose()
    }
    /// A copy with one option given, for a command that is another one with something decided.
    pub fn with(mut self, name: &'static str, value: &str) -> Parsed { self.flags.retain(|f| f.0 != name); self.flags.push((name, value.into())); self }
    /// A copy with the options of another line as well. Where both have one, the other line's counts.
    pub fn and(mut self, more: &Parsed) -> Parsed { for (name, value) in &more.flags { self = self.with(name, value) } self }
    /// A copy without some options, or with no others.
    pub fn without(mut self, names: &[&str]) -> Parsed { self.flags.retain(|f| !names.contains(&f.0)); self }
    pub fn only(mut self, names: &str) -> Parsed { self.flags.retain(|f| names.split(' ').any(|n| n == f.0)); self }
}

/// Seconds, or a number before each of h, m and s. A day at most, and never nothing.
pub fn time(t: &str) -> Option<Duration> {
    let t = t.trim().to_lowercase();
    let mut total = 0u64;
    let mut digits = String::new();
    let mut units = "hms";
    for c in t.chars() {
        if c.is_ascii_digit() { digits.push(c); continue }
        let at = units.find(c)?;
        units = &units[at + 1..];
        total += digits.parse::<u64>().ok()?.checked_mul(match c { 'h' => 3600, 'm' => 60, _ => 1 })?;
        digits.clear();
    }
    if !digits.is_empty() { if units != "hms" { return None } total = digits.parse().ok()? }
    (1..=86400).contains(&total).then(|| Duration::from_secs(total))
}

fn near(word: &str, all: &[&str]) -> String { prefs::close_match(word, all).map_or(String::new(), |n| format!(" Did you mean {n}?")) }

/// Where this program's own part of a line ends, and where the words begin that are taken as they are: after a --, and from the
/// first word of a command for the VM on. Such a command has options of its own, as one given to ssh has. A first word with a
/// space in it is a whole script, and options may follow it as they follow a prompt. The third is the first word of the line.
fn reach(argv: &[String]) -> (usize, usize, Option<&str>) {
    let (mut words, mut i): (Vec<&str>, usize) = (vec![], 0);
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" { return (i, i + 1, words.first().copied()) }
        if !a.starts_with('-') || a == "-" {
            if !a.contains(char::is_whitespace) && COMMANDS.iter().any(|c| endless(c) && c.name.split(' ').eq(words.iter().copied())) { return (i, i, words.first().copied()) }
            words.push(a);
        } else {
            let opt = match a.strip_prefix("--") { Some(long) => OPTIONS.iter().find(|o| o.name == long), None => OPTIONS.iter().find(|o| a.chars().nth(1) == o.short && a.chars().count() == 2) };
            // Its value is no word, whatever it looks like.
            if opt.is_some_and(|o| !o.value.is_empty()) { i += 1 }
        }
        i += 1;
    }
    (argv.len(), argv.len(), words.first().copied())
}
pub fn endless(cmd: &Cmd) -> bool { cmd.args.ends_with("...") }
/// What it does, in a few words.
pub fn brief(cmd: &Cmd) -> &'static str { cmd.help.split(". ").next().unwrap_or(cmd.help).trim_end_matches('.') }
/// Whether the caller reads JSON Lines. Asked before parsing, so that a mistake in the command line is reported that way too.
pub fn wants_json(argv: &[String]) -> bool {
    let (end, _, first) = reach(argv);
    let has = |all: &[&str]| argv[..end].iter().any(|a| all.contains(&a.as_str()));
    has(&["--json"]) || first == Some("serve") && !has(&["--help", "-h"])
}

/// The commands that the first words of a line mean, and how many words that took: one, all of a group named alone, or all.
pub fn find(words: &[String], commands: &'static [Cmd]) -> Result<(Vec<&'static Cmd>, usize), No> {
    let Some(first) = words.first() else { return Ok((commands.iter().collect(), 0)) };
    if let Some(one) = commands.iter().find(|c| c.name == first) { return Ok((vec![one], 1)) }
    let group: Vec<(&'static Cmd, &str)> = commands.iter().filter_map(|c| c.name.split_once(' ').filter(|(g, _)| g == first).map(|(_, v)| (c, v))).collect();
    if group.is_empty() {
        let mut names: Vec<&str> = commands.iter().map(|c| c.name.split(' ').next().unwrap_or(c.name)).collect();
        names.dedup();
        return Err(No::usage(format!("There is no command {}.{}", crate::cut(first, 40), near(first, &names))).hint("baryframe-cli help lists the commands. A prompt goes after run."))
    }
    let Some(verb) = words.get(1) else { return Ok((group.into_iter().map(|g| g.0).collect(), 1)) };
    match group.iter().find(|(_, v)| v == verb) {
        Some((one, _)) => Ok((vec![one], 2)),
        None => Err(No::usage(format!("{first} has no command {}. It has {}.", crate::cut(verb, 40), group.iter().map(|g| g.1).collect::<Vec<_>>().join(", ")))),
    }
}
/// What was asked for, or None for the command when only help or the version is wanted.
pub fn parse(argv: &[String]) -> Result<(Option<&'static Cmd>, Parsed), No> {
    let (options, commands) = (OPTIONS, COMMANDS);
    let mut p = Parsed::default();
    let (end, rest, _) = reach(argv);
    let mut it = argv[..end].iter();
    while let Some(a) = it.next() {
        // "-" alone is standard input.
        if !a.starts_with('-') || a == "-" { p.words.push(a.clone()); continue }
        let (opt, given) = if let Some(long) = a.strip_prefix("--") {
            let (name, given) = match long.split_once('=') { Some((n, v)) => (n, Some(v.to_string())), None => (long, None) };
            let opt = options.iter().find(|o| o.name == name).ok_or_else(|| {
                let names: Vec<&str> = options.iter().map(|o| o.name).collect();
                No::usage(format!("There is no option --{}.{}", crate::cut(name, 40), near(name, &names).replace("mean ", "mean --")))
            })?;
            (opt, given)
        } else {
            let mut c = a[1..].chars();
            let short = c.next().unwrap_or('-');
            let rest = c.as_str();
            let opt = options.iter().find(|o| o.short == Some(short)).ok_or_else(|| No::usage(format!("There is no option -{short}. A prompt that starts with a dash goes after --.")))?;
            if opt.value.is_empty() && !rest.is_empty() { return Err(No::usage(format!("Write -{short} and what follows it as separate options."))) }
            (opt, (!rest.is_empty()).then(|| rest.strip_prefix('=').unwrap_or(rest).to_string()))
        };
        if p.has(opt.name) { return Err(No::usage(format!("--{} was given twice.", opt.name))) }
        let value = match (opt.value.is_empty(), given) {
            (true, None) => String::new(),
            (true, Some(_)) => return Err(No::usage(format!("--{} takes no value.", opt.name))),
            (false, Some(v)) => v,
            (false, None) => it.next().cloned().ok_or_else(|| No::usage(format!("--{} needs a value: {}.", opt.name, opt.value)))?,
        };
        p.flags.push((opt.name, value));
    }
    p.words.extend(argv[rest..].iter().cloned());
    if p.words.is_empty() || p.has("help") || p.has("version") { return Ok((None, p)) }
    let (found, n) = find(&p.words, commands)?;
    // A group by itself lists what is in it.
    let cmd = if let [one] = found[..] { one } else { found.iter().find(|c| c.name.ends_with(" list")).copied().ok_or_else(|| No::usage(format!("{} needs a command.", p.words[0])))? };
    p.words.drain(..n);
    if let Some((name, _)) = p.flags.iter().find(|(n, _)| !takes(cmd, n)) {
        return Err(No::usage(format!("{} does not take --{name}.", cmd.name)).hint(format!("baryframe-cli help {} lists its options.", cmd.name)))
    }
    let wanted: Vec<&str> = cmd.args.split_whitespace().collect();
    let least = wanted.iter().filter(|w| !w.starts_with('[')).count();
    if p.words.len() < least { return Err(No::usage(format!("{} needs {}.", cmd.name, wanted.iter().filter(|w| !w.starts_with('[')).nth(p.words.len()).unwrap_or(&"more"))).hint(usage(cmd))) }
    if p.words.len() > wanted.len() && !cmd.args.contains("...") {
        return Err(No::usage(format!("{} takes {}, and was given {}.", cmd.name, if wanted.is_empty() { "no words".into() } else { cmd.args.to_string() }, super::manage::count(p.words.len(), "word", "words")))
            .hint(if cmd.name == "provider set" { "A key does not go on the command line, where others can see it. It is asked for, or read from standard input.".to_string() }
                else if wanted.is_empty() && takes(cmd, "project") { format!("A project is named with an option: baryframe-cli {} --project {}", cmd.name, p.words[0]) }
                else { "Put text with spaces between quotes.".into() }))
    }
    Ok((Some(cmd), p))
}
pub fn takes(cmd: &Cmd, name: &str) -> bool { cmd.options.split_whitespace().chain(EVERYWHERE.split_whitespace()).any(|o| o == name) }

fn usage(cmd: &Cmd) -> String { format!("Usage: baryframe-cli {}{}{} [OPTIONS]", cmd.name, if cmd.args.is_empty() { "" } else { " " }, cmd.args) }
fn option_rows(names: &str, options: &[Opt]) -> String {
    let rows: Vec<(String, &str)> = names.split_whitespace().filter_map(|n| options.iter().find(|o| o.name == n)).map(|o| {
        let short = o.short.map_or("    ".to_string(), |c| format!("-{c}, "));
        (format!("  {short}--{}{}{}", o.name, if o.value.is_empty() { "" } else { " " }, o.value), o.help)
    }).collect();
    let wide = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
    rows.iter().map(|(l, r)| format!("{l:wide$}  {r}\n")).collect()
}
/// The help for one command.
pub fn describe(cmd: &Cmd, options: &[Opt]) -> String {
    let own = option_rows(cmd.options, options);
    format!("{}\n\n{}\n{}{}\nOptions of every command:\n{}", usage(cmd), cmd.help, if own.is_empty() { String::new() } else { format!("\nOptions:\n{own}") },
        if cmd.more.is_empty() { String::new() } else { format!("\n{}\n", cmd.more) }, option_rows(EVERYWHERE, options))
}
/// The list of commands, a paragraph for each group.
pub fn overview(commands: &[Cmd]) -> String {
    let wide = commands.iter().map(|c| c.name.len() + 1 + c.args.len()).max().unwrap_or(0).min(34);
    let mut out = String::new();
    let mut last = "";
    for c in commands {
        let (group, one) = c.name.split_once(' ').map_or((c.name, true), |(g, _)| (g, false));
        if !last.is_empty() && group != last && !(one && commands.iter().any(|o| o.name == last)) { out.push('\n') }
        last = group;
        out += &format!("  {:wide$}  {}\n", format!("{} {}", c.name, c.args), brief(c));
    }
    out
}
/// Both tables as data, for a program that wants to know what it can call.
pub fn table(options: &[Opt], commands: &[Cmd]) -> V {
    let opt = |o: &Opt| json!({"name": o.name, "short": o.short.map(String::from), "value": (!o.value.is_empty()).then_some(o.value), "help": o.help});
    json!({"options": options.iter().map(opt).collect::<Vec<_>>(), "everywhere": EVERYWHERE.split_whitespace().collect::<Vec<_>>(),
        "commands": commands.iter().map(|c| json!({"name": c.name, "args": c.args, "help": c.help, "options": c.options.split_whitespace().collect::<Vec<_>>(), "result": c.gives.split_whitespace().collect::<Vec<_>>()})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn go(line: &[&str]) -> Result<(Option<&'static Cmd>, Parsed), No> { parse(&line.iter().map(|s| s.to_string()).collect::<Vec<_>>()) }
    fn said(line: &[&str]) -> String { match go(line) { Ok(_) => panic!("accepted {line:?}"), Err(e) => { assert_eq!(e.status, "usage", "{line:?}"); e.error } } }

    #[test]
    fn options_go_anywhere_and_a_prompt_may_look_like_one() {
        let (cmd, p) = go(&["--json", "run", "-p", "abcd", "fix it", "--max-steps=12", "-mopus"]).unwrap();
        assert_eq!((cmd.unwrap().name, p.words.as_slice()), ("run", &["fix it".to_string()][..]));
        assert_eq!((p.get("project"), p.get("max-steps"), p.get("model"), p.has("json"), p.has("quiet")), (Some("abcd"), Some("12"), Some("opus"), true, false));
        assert_eq!(p.number("max-steps").ok().flatten(), Some(12));
        assert_eq!(go(&["run", "--", "--json"]).unwrap().1.words, ["--json"]);
        assert!(!wants_json(&["run".into(), "--".into(), "--json".into()]) && wants_json(&["nonsense".into(), "--json".into()]));
        assert_eq!(go(&["run", "-"]).unwrap().1.words, ["-"]);
        // A value may start with a dash.
        assert_eq!(go(&["run", "x", "--model", "-odd"]).unwrap().1.get("model"), Some("-odd"));
    }
    /// From its first word on, a command for the VM is taken as it is, also what looks like an option of this program.
    #[test]
    fn a_command_for_the_vm_keeps_its_own_options() {
        let all = |line: &[&str]| { let (cmd, p) = go(line).unwrap(); assert_eq!(cmd.unwrap().name, "shell", "{line:?}"); (p.words.join("|"), p.has("json"), p.get("project").map(String::from), p.get("timeout").map(String::from)) };
        assert_eq!(all(&["shell", "-p", "Alpha", "ls", "-la", "--json", "-p", "x"]), ("ls|-la|--json|-p|x".into(), false, Some("Alpha".into()), None));
        assert_eq!(all(&["--json", "shell", "--timeout", "90", "ls", "--", "-x"]), ("ls|--|-x".into(), true, None, Some("90".into())));
        // A whole script in quotes is one word, and options may follow it.
        assert_eq!(all(&["shell", "cargo test", "--json", "-t", "10m"]), ("cargo test".into(), true, None, Some("10m".into())));
        assert_eq!(all(&["shell", "--", "--json"]), ("--json".into(), false, None, None));
        assert_eq!(all(&["shell", "--json"]), (String::new(), true, None, None));
        assert_eq!(all(&["shell", "-"]), ("-".into(), false, None, None));
        let json = |line: &[&str]| wants_json(&line.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(json(&["shell", "--json", "ls"]) && json(&["shell", "ls -la", "--json"]) && !json(&["shell", "ls", "--json"]) && !json(&["shell", "-p", "x", "ls", "--json"]));
        // The value of an option is no command, and other commands take options anywhere.
        assert!(json(&["shell", "-p", "run", "--json", "ls"]) && json(&["project", "create", "shell", "--json"]) && json(&["run", "shell", "--json"]));
        assert_eq!(said(&["shell", "--jsn", "ls"]), "There is no option --jsn. Did you mean --json?");
    }
    #[test]
    fn a_group_alone_lists_and_mistakes_are_named() {
        assert_eq!(go(&["project"]).unwrap().0.unwrap().name, "project list");
        assert!(go(&[]).unwrap().0.is_none());
        assert_eq!(said(&["rnu", "x"]), "There is no command rnu. Did you mean run?");
        assert_eq!(said(&["run", "x", "--modle", "y"]), "There is no option --modle. Did you mean --model?");
        assert_eq!(said(&["run", "x", "--model"]), "--model needs a value: MODEL.");
        assert_eq!(said(&["run", "x", "--json=1"]), "--json takes no value.");
        assert_eq!(said(&["run", "x", "-m", "a", "--model", "b"]), "--model was given twice.");
        assert!(said(&["project", "crate", "x"]).starts_with("project has no command crate. It has list, "));
        assert!(said(&["run", "fix", "the", "bug"]).starts_with("run takes [PROMPT] [-], and was given 3 words."));
        assert_eq!(said(&["project", "list", "Alpha"]), "project list takes no words, and was given 1 word.");
        assert!(said(&["project", "create"]).starts_with("project create needs NAME."));
        assert_eq!(said(&["project", "list", "--deltas"]), "project list does not take --deltas.");
        assert!(said(&["run", "-z"]).starts_with("There is no option -z."));
    }
    #[test]
    fn times_are_read_one_way() {
        for (t, want) in [("90", Some(90)), ("90s", Some(90)), ("10m", Some(600)), ("1h30m", Some(5400)), ("1H", Some(3600)), ("24h", Some(86400)),
                          ("0", None), ("", None), ("25h", None), ("1m1h", None), ("5m30", None), ("-5", None), ("1.5h", None), ("m", None), ("99999999999999999999h", None)] {
            assert_eq!(time(t).map(|d| d.as_secs()), want, "{t}");
        }
    }
    /// The tables name only what exists, once, and every command is explained.
    #[test]
    fn the_tables_agree_with_each_other() {
        for (i, o) in OPTIONS.iter().enumerate() {
            assert!(OPTIONS[..i].iter().all(|b| b.name != o.name && (o.short.is_none() || b.short != o.short)), "{} is there twice", o.name);
            assert!(o.help.ends_with('.'), "{}", o.name);
        }
        for (i, c) in COMMANDS.iter().enumerate() {
            assert!(COMMANDS[..i].iter().all(|b| b.name != c.name), "{} is there twice", c.name);
            for name in c.options.split_whitespace() { assert!(OPTIONS.iter().any(|o| o.name == name), "{}: no option {name}", c.name) }
            assert!(c.help.ends_with('.') && describe(c, OPTIONS).contains(c.help), "{}", c.name);
        }
        for c in COMMANDS { if let Some((g, _)) = c.name.split_once(' ') { assert!(COMMANDS.iter().any(|o| o.name == format!("{g} list")), "{g} alone means nothing") } }
        for name in EVERYWHERE.split_whitespace() { assert!(OPTIONS.iter().any(|o| o.name == name), "no option {name}") }
        // Every option is taken by some command.
        for o in OPTIONS { assert!(o.name == "version" || COMMANDS.iter().any(|c| takes(c, o.name)), "--{} is taken by nothing", o.name) }
        assert_eq!(table(OPTIONS, COMMANDS)["commands"].as_array().unwrap().len(), COMMANDS.len());
    }
}
