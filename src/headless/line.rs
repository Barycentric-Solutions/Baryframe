//! A line of the window's own console, for what no other command of this program covers. The engine answers a mistake in the
//! same way as what went well, in words, so this tells the two apart.
use super::{engine::{kept, reserve, Engine}, keep::before_asking, life::{confirmed, more}, manage::settings, pick::{self, stem, Place}, vm, Answer, Ctx, No};
use crate::{app::Vm, features, github_flow::{self, Setup, Workspace}, guest, prefs, Fail, V};
use serde_json::json;
use std::sync::Arc;

/// The lines there are, for help.
pub const LINES: &str = "Options go before the line. The lines are those of the window:
  brief [TEXT|clear]                what stays word for word in every handoff of the session
  pin [last], unpin N               your newest message, as binding across handoffs
  compaction                        the last handoff of the session
  name, link NAME, unlink NAME      the sessions of a project that may write to each other
  inbox [NAME], history NAME        what they wrote
  xlink, xinbox, xhistory           the same between projects
  allow [SETTING private|read|N]    what sessions may see and change of their own settings
  workers [status ID|result ID]     the jobs that a session gave to workers
  prompt                            the whole system prompt
  stripped [all]                    what was left out of a provider's replies
  git test, mcp test                whether the project's repository, or the MCP server, answers
  gpu                               whether the project's VM needs a hypervisor
  gh ...                            GitHub from the project's VM: status, pull, branch, diff, commit, push, pr
gh push only shows what would go out, until it is repeated with the exact commit. gh pr create needs --confirm OWNER/REPO.";
/// What has a command of its own here.
const ELSEWHERE: &[(&str, &str)] = &[("evidence", "evidence"), ("wake", "timer"), ("schedule", "timer"), ("trash", "trash"), ("claude", "doctor"), ("codex", "doctor"), ("help", "help command"),
    ("list", "config list"), ("get", "config get"), ("set", "config set"), ("reset", "config reset"), ("project", "config list"), ("session", "config list")];
/// What is about one session, which has to be there.
const OF_SESSION: [&str; 9] = ["brief", "pin", "unpin", "compaction", "name", "link", "unlink", "inbox", "history"];
const OTHERS: [&str; 10] = ["xlink", "xinbox", "xhistory", "allow", "workers", "prompt", "stripped", "git", "gpu", "gh"];

/// Whether the window's console has lines that begin with a word, and whether a session can be named for them.
pub fn known(first: &str) -> Option<bool> { let first = first.to_lowercase(); (OF_SESSION.contains(&first.as_str()) || OTHERS.contains(&first.as_str())).then_some(first != "gh") }
/// The first word of each line, and what it is for, as LINES has it.
pub fn all() -> impl Iterator<Item = (&'static str, &'static str)> {
    let means = |w: &str| LINES.lines().filter_map(|l| l.strip_prefix("  ")?.split_once("  ")).find(|(l, _)| l.split(|c: char| !c.is_ascii_alphanumeric()).any(|x| x == w)).map_or("", |(_, what)| what.trim());
    OF_SESSION.iter().chain(&OTHERS).map(move |w| (*w, means(w)))
}
/// Whether the engine did what the line asks.
fn good(w: &[&str], said: &str) -> bool {
    let begins = |t: &str| said.starts_with(t);
    match w {
        ["pin"] | ["brief"] | ["workers"] | ["workers", "list" | "status"] => true,
        ["pin", ..] => begins("Pinned message "),
        ["unpin", ..] => begins("Unpinned "),
        ["brief", ..] => begins("Saved active brief.") || begins("Cleared active brief."),
        ["git", ..] => begins("The Windows Git sign-in can read "),
        ["mcp", ..] => begins("Connected to "),
        ["prompt", ..] => begins("FreeHand system prompt"),
        ["workers", "result", ..] => begins("Worker "),
        ["workers", _, id] => said.to_lowercase().starts_with(id) || begins("Cancelled "),
        ["workers", ..] => false,
        _ => true,
    }
}
fn answer(place: &Place, session: Option<&str>, line: &str, text: String) -> Answer {
    Answer::new(more(place.fields(), json!({"session": session, "line": line, "text": text})), text)
}
pub fn command(ctx: &Ctx) -> Result<Answer, No> {
    let words = &ctx.p.words;
    let gh = words.first().is_some_and(|w| w.trim_start_matches('/') == "gh");
    // What the shell took for one word stays one for gh, which splits its line in the same way.
    let line = match &words[..] { [one] => one.clone(), all if gh => all.iter().map(|w| if w.contains(|c: char| c.is_whitespace() || "'\"\\".contains(c)) { guest::shlex_quote(w) } else { w.clone() }).collect::<Vec<_>>().join(" "), all => all.join(" ") };
    let line = line.trim().trim_start_matches('/').trim();
    let low = line.to_lowercase();
    let w: Vec<&str> = low.split_whitespace().collect();
    let Some(&first) = w.first() else { return Err(No::usage("There is no line.").hint("baryframe-cli help command lists them.")) };
    if first == "gh" { return github(ctx, line) }
    if first == "remote" { return Err(No::usage("The remote page belongs to the window. This program opens no port.")) }
    let test = w == ["mcp", "test"];
    if let Some((_, there)) = ELSEWHERE.iter().find(|e| e.0 == first) { return Err(No::usage(format!("{first} has a command of its own here.")).hint(format!("baryframe-cli {there}"))) }
    if !test && prefs::spec(first).is_some() { return Err(No::usage(format!("{first} is a setting.")).hint(format!("baryframe-cli config set {first} VALUE"))) }
    if !test && !OF_SESSION.contains(&first) && !OTHERS.contains(&first) { return Err(No::usage(format!("The console has no line that begins with {first}.")).hint("baryframe-cli help command lists them.")) }

    let word = ctx.p.get("session");
    let (place, chat) = if OF_SESSION.contains(&first) { let (p, c) = pick::session_or_newest(ctx, word)?; (p, Some(c)) } else { let (p, c) = pick::session(ctx, word)?; let c = c.or_else(|| pick::newest(&p)); (p, c) };
    if place.local.is_some() && (["git", "gpu"].contains(&first)) { return Err(pick::no_vm(ctx, &place)) }
    let session = chat.as_deref().map(stem);
    if word.is_none() && OF_SESSION.contains(&first) { ctx.say(&format!("Session {}", session.as_deref().unwrap_or_default())) }
    let engine = Engine::open(ctx, &place, json!({"command": ctx.command, "project": place.id, "project_name": place.name, "session": session}))?;
    let (mut engine, _) = engine.then(ctx, |e| e.app.open_chat(&place.folder, chat.as_deref()).map_err(|e| No::failed(e.msg())))?;
    ctx.feed.borrow_mut().fresh();
    let said = engine.app.command_inner(line);
    let saved = kept(ctx);
    let _ = engine.close(ctx);
    let v = || more(place.fields(), json!({"session": session, "line": line}));
    match said {
        // Reaching a server is another matter than a word that is wrong.
        Err(e) => Err(if test { No::failed(e) } else { No::usage(e) }.with(v())),
        Ok(text) if text == "Capability not installed." => Err(No::not_ready("This copy of Baryframe has no such capability.").with(v())),
        Ok(text) if !good(&w, &text) => Err(No::failed(text).with(v())),
        Ok(text) => { saved?; Ok(answer(&place, session.as_deref(), line, text)) }
    }
}
/// GitHub, by the engine's own workflow: Git runs in the project's VM, and what goes out leaves from Windows with its Git sign-in.
/// Force pushes and auto-merge are refused there. Whatever publishes needs its owner's word, exact to the commit or the repository.
fn github(ctx: &Ctx, line: &str) -> Result<Answer, No> {
    if !features::present("github_flow") { return Err(No::not_ready("This copy of Baryframe has no such capability.")) }
    if ctx.p.has("session") { return Err(No::usage("gh works on a project, so --session has no meaning here.")) }
    let (place, cfg) = (pick::with_vm(ctx)?, settings(ctx)?);
    let words = github_flow::shlex_split(line).map_err(|e| No::usage(format!("The line cannot be read: {e}.")))?;
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let w: Vec<&str> = low.iter().map(String::as_str).collect();
    let git = prefs::get_s(&cfg, "git_remote", &place.id);
    let setup = { let git = git.clone(); move |workspace| Setup { connected_url: (!git.is_empty()).then(|| git.clone()), workspace, ..Setup::default() } };
    let v = || more(place.fields(), json!({"session": V::Null, "line": line}));
    let wrong = |e: String| if e == github_flow::HELP || ["Invalid ", "Force ", "Auto-merge ", "Explicit "].iter().any(|t| e.starts_with(t)) { No::usage(e) } else { No::failed(e) }.with(v());
    let whole = |text: String, rest: Option<String>| {
        let mut a = answer(&place, None, line, text);
        a.data["github"] = V::Object(github_flow::load_state(&place.folder));
        match rest { None => Ok(a), Some(e) => Err(No::failed(format!("{}\nThe VM did not shut down cleanly. {e}", a.text)).with(a.data)) }
    };
    if w.len() == 1 || w[1] == "status" { return github_flow::admin(&place.folder, &git, line, &setup(Workspace::None)).map_err(wrong).and_then(|t| whole(t, None)) }
    let repo = github_flow::parse_repo(&git, None).map_err(|e| No::not_ready(e).hint(format!("baryframe-cli config set git_remote https://github.com/OWNER/REPO.git --project {}", place.id)).with(v()))?;
    if w[1] == "pr" {
        if w.get(2) == Some(&"create") && w.len() >= 6 { before_asking(ctx, &place.id)?; confirmed(ctx, &repo.slug, &format!("This publishes a pull request in {}, from {} to {}.", repo.slug, words[3], words[4]), v())?; }
        // These need only GitHub itself, and not the VM. They are short, and what was sent cannot be taken back, so they are not cut off.
        let _mine = reserve(ctx, &place.id, json!({"command": ctx.command, "project": place.id, "project_name": place.name}))?;
        ctx.say(&format!("Asking GitHub about {}", repo.slug));
        return github_flow::admin(&place.folder, &git, line, &setup(Workspace::None)).map_err(wrong).and_then(|t| whole(t, None));
    }
    let (folder, own) = (place.folder.clone(), line.to_string());
    let work = move |vm: &Vm| github_flow::admin(&folder, &git, &own, &setup(Workspace::Guest(Arc::new(vm.clone()))));
    let (said, rest) = vm::once(ctx, &place, move |vm, _, tell| { tell("Working with Git in the VM"); Ok::<_, Fail>(work(vm)) })?;
    said.map_err(wrong).and_then(|t| whole(t, rest))
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix.
mod tests {
    use super::*;
    use super::super::tests::Rig;
    use crate::s;
    use std::process::Command;

    fn ok(rig: &Rig, line: &[&str]) -> V { let r = rig.json(line).result(); assert_eq!(r["ok"], true, "{line:?}: {r}"); r }
    /// --json goes first, because what follows the first word of the line belongs to it.
    fn say(rig: &Rig, options: &[&str], line: &[&str]) -> V { rig.go(&[&["--json", "command"], options, line].concat()).result() }
    fn no(rig: &Rig, line: &[&str], code: i32, why: &str) -> V { let r = say(rig, &[], line); assert!(r["exit"] == code && s(&r["error"]).contains(why), "{line:?}: {r}"); r }

    #[test]
    fn a_line_of_the_console_is_answered_and_a_mistake_is_one() {
        let (rig, _model) = Rig::with_model();
        no(&rig, &["brief"], 2, "Project Alpha has no session yet.");
        let session = s(&ok(&rig, &["run", "Hello."])["session"]).to_string();
        // Between quotes or not, it is the same line.
        for line in [&["brief", "Keep", "the", "API", "stable."][..], &["brief Keep the API stable."]] {
            let r = say(&rig, &[], line);
            assert!(r["ok"] == true && r["session"] == session.as_str() && r["line"] == "brief Keep the API stable." && s(&r["text"]).starts_with("Saved active brief."), "{r}");
        }
        let done = rig.go(&["command", "/brief"]);
        assert!(done.out == "Keep the API stable.\n" && done.err.contains(&format!("Session {session}")), "{} {}", done.out, done.err);
        assert!(s(&say(&rig, &["--session", &session], &["pin", "last"])["text"]).starts_with("Pinned message "));
        assert!(s(&say(&rig, &[], &["prompt"])["text"]).contains("FreeHand system prompt"));
        assert_eq!(say(&rig, &[], &["stripped"])["ok"], true);
        // A mistake is no answer, though the engine says it in the same way.
        no(&rig, &["unpin", "99"], 1, "Not pinned.");
        no(&rig, &["pin", "first"], 1, "pin last marks your newest message");
        no(&rig, &["git", "test"], 1, "No repository is set for this project.");
        no(&rig, &["workers", "result", "nobody"], 1, "");
        no(&rig, &["link", "nobody"], 2, "Name this chat first");
        no(&rig, &["allow", "everything"], 2, "");
        // What has a command of its own is not done here in another way.
        for (line, there) in [(&["wake", "30m", "Look."][..], "baryframe-cli timer"), (&["evidence", "add", "x"], "baryframe-cli evidence"), (&["set", "vm_egress", "web"], "baryframe-cli config set"), (&["vm_egress", "web"], "baryframe-cli config set vm_egress VALUE")] {
            let r = say(&rig, &[], line);
            assert!(r["exit"] == 2 && s(&r["hint"]).starts_with(there), "{line:?}: {r}");
        }
        no(&rig, &["remote"], 2, "This program opens no port.");
        no(&rig, &["dance"], 2, "The console has no line that begins with dance.");
        assert_eq!(rig.go(&["command"]).code, 2);
        assert!(rig.settings()["project_prefs"].is_null());
        // What it changes is kept.
        ok(&rig, &["session", "rename", &session, "first"]);
        ok(&rig, &["session", "new", "--name", "second"]);
        assert_eq!(say(&rig, &["-s", "first"], &["link", "second"])["ok"], true);
        assert!(s(&say(&rig, &["-s", "second"], &["link"])["text"]).contains("first"));
    }
    #[test]
    fn nothing_is_published_without_the_exact_word_of_its_owner() {
        let (rig, _model) = Rig::with_model();
        let r = no(&rig, &["gh", "diff"], 3, "No GitHub repository is connected for this project.");
        assert!(s(&r["hint"]).starts_with("baryframe-cli config set git_remote https://github.com/"), "{r}");
        ok(&rig, &["config", "set", "git_remote", "https://github.com/acme/widget.git"]);
        assert!(s(&say(&rig, &[], &["gh"])["text"]).starts_with("Repo: acme/widget"));
        let pr = ["gh", "pr", "create", "fix", "main", "A title"];
        let r = no(&rig, &pr, 7, "This publishes a pull request in acme/widget, from fix to main.");
        assert_eq!(r["hint"], "Add --confirm \"acme/widget\" to go ahead.");
        assert_eq!(say(&rig, &["--confirm", "acme/other"], &pr)["exit"], 7);
        no(&rig, &["gh", "pr", "merge", "3", &"a".repeat(40)], 2, "Explicit owner confirmation");
        no(&rig, &["gh", "dance"], 3, "A VM cannot start here.");
        assert_eq!(say(&rig, &["-s", "x"], &["gh"])["exit"], 2);
    }
    #[cfg(unix)]
    #[test]
    fn git_works_in_the_projects_vm() {
        let (rig, _model) = Rig::with_model();
        rig.vm();
        ok(&rig, &["config", "set", "git_remote", "https://github.com/acme/widget.git"]);
        ok(&rig, &["shell", "echo one > a.txt"]);
        let git = |args: &[&str]| { let out = Command::new("git").arg("-C").arg(rig.disk()).args(args).output().unwrap(); assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr)); String::from_utf8_lossy(&out.stdout).trim().to_string() };
        git(&["init", "-q", "-b", "main"]);
        for (k, v) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] { git(&["config", k, v]); }
        git(&["remote", "add", "origin", "https://github.com/acme/widget.git"]);
        git(&["add", "-A"]); git(&["commit", "-qm", "First"]);
        let r = say(&rig, &[], &["gh", "branch", "fix", "main"]);
        assert!(r["ok"] == true && r["github"]["branch"] == "fix" && r["github"]["head_sha"] == git(&["rev-parse", "HEAD"]).as_str(), "{r}");
        ok(&rig, &["shell", "echo two >> a.txt"]);
        assert!(s(&say(&rig, &[], &["gh", "diff"])["text"]).starts_with("Branch fix ("));
        let r = say(&rig, &[], &["gh", "commit", "It's the \"second\" one"]);
        assert!(r["ok"] == true && git(&["log", "-1", "--format=%s"]) == "It's the \"second\" one", "{r}");
        // Going out is refused before anything is sent, and without a VM.
        no(&rig, &["gh", "push", "main", "main"], 1, "Direct push to protected or base branch");
        no(&rig, &["gh", "push", "fix", "main", "--force"], 2, "Force push is not allowed.");
        no(&rig, &["gh", "branch", "fix", "main"], 1, "already exists");
        assert_eq!(rig.boots(), 6);
    }
}
