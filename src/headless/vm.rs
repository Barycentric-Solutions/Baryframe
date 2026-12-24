//! A project's VM at work without a model: shell, and what the import, export, evidence and file commands share. Each command
//! starts the VM and shuts it down cleanly before it ends. For a project without one, shell runs in the folder it works in.
use super::{engine::{clean, Cut, Engine}, local, pick::Place, run::{read_file, read_input, Aim}, Answer, Ctx, No, World};
use crate::{app::{Msg, Vm}, egress, err, features, gitrelay, guest::{self, Guest, Machine}, prompt::SCRIPT_BYTES, Fail, Stop, V};
use serde_json::json;
use std::{io::{self, Read, Write}, path::PathBuf, process::{ChildStderr, ChildStdin, ChildStdout, Stdio}, sync::mpsc, thread, time::{Duration, Instant}};

/// What a VM starts from and is not in the Baryframe folder, or not in Windows.
pub fn missing(w: &World) -> Vec<String> {
    let needs = [(&w.paths.ssh, "ssh.exe"), (&w.paths.ssh, "ssh-keygen.exe"), (&w.paths.runtime, "qemu-system-x86_64.exe"), (&w.paths.runtime, "vmlinuz-virt"), (&w.paths.runtime, "init.gz"), (&w.paths.runtime, "share")];
    needs.iter().map(|(folder, name)| folder.join(name)).filter(|p| !p.exists()).map(|p| p.display().to_string()).collect()
}
pub const RUNTIME: &str = "--home or BARYFRAME_HOME names the Baryframe folder that holds runtime.";
/// Whether QEMU could open what is in the data folder. A path with a letter outside ASCII is too much for it, unless that letter is
/// in a folder that runtime is in as well, or runtime can be named from there without one.
pub fn unreachable(w: &World) -> Option<String> {
    let disk = w.data.join("p").join("project.raw");
    guest::qemu_folder(&w.paths.runtime, &[&disk]).is_none().then(|| format!("QEMU opens no path with letters outside ASCII, and both {} and {} have some.", w.paths.runtime.display(), w.data.display()))
}
pub const REACH: &str = "Put the data folder beside runtime, or where its path has only ASCII letters. --data or BARYFRAME_DATA names it.";
/// Refuses a command that needs a VM where none could start, before anything is made for it.
pub fn able(ctx: &Ctx) -> Result<(), No> {
    let gone = missing(&ctx.world);
    if !gone.is_empty() { return Err(No::not_ready(format!("A VM cannot start here. Not there: {}", gone.join(", "))).hint(RUNTIME)) }
    unreachable(&ctx.world).map_or(Ok(()), |why| Err(No::not_ready(format!("A VM cannot start here. {why}")).hint(REACH)))
}
/// This program's own folders, out of which nothing is copied into a VM and into which nothing comes from one. The same ones as
/// App::protected, for a command that has no App yet.
pub fn shielded(w: &World) -> Vec<PathBuf> { vec![w.data.clone(), w.paths.runtime.clone(), w.data.parent().map(PathBuf::from).unwrap_or_default().join("aws_runtime")] }

/// The engine on a project and its VM, which starts when the work first needs it.
pub struct Bay { pub engine: Engine, pub vm: Vm }
impl Bay {
    pub fn open(ctx: &Ctx, place: &Place) -> Result<Bay, No> {
        if place.local.is_some() { return Err(No::usage(format!("Project {} works in a folder of this computer, so it has no VM.", place.name))) }
        able(ctx)?;
        let engine = Engine::open(ctx, place, json!({"command": ctx.command, "project": place.id, "project_name": place.name}))?;
        let (engine, vm) = engine.then(ctx, |e| {
            e.app.open_beside(&place.folder);
            e.app.machine.clone().ok_or_else(|| No::failed("The project's VM could not be prepared."))
        })?;
        Ok(Bay { engine, vm })
    }
    /// Engine::work(), with the VM.
    fn work<T: Send + 'static>(&mut self, ctx: &Ctx, stop: Option<Stop>, limit: Option<Duration>, each: &mut dyn FnMut(Option<Cut>), f: impl FnOnce(&Vm, &dyn Fn(&str)) -> crate::Result<T> + Send + 'static) -> (Option<Cut>, crate::Result<T>) {
        let vm = self.vm.clone();
        self.engine.work(ctx, stop, limit, each, move |tell| f(&vm, tell))
    }
}
/// Work with steps that cannot be interrupted, in a project's VM. It is given a Stop to look at between them, and what is stopped
/// leaves nothing behind. Returns what it made, and what did not end as it should when the VM was shut down.
pub fn once<T: Send + 'static>(ctx: &Ctx, place: &Place, f: impl FnOnce(&Vm, &Stop, &dyn Fn(&str)) -> crate::Result<T> + Send + 'static) -> Result<(T, Option<String>), No> {
    let mut bay = Bay::open(ctx, place)?;
    let stop = Stop::new();
    let heard = stop.clone();
    let (cut, r) = bay.work(ctx, None, None, &mut |cut| if cut.is_some() { stop.set() }, move |vm, tell| f(vm, &heard, tell));
    let wrong = bay.engine.close(ctx);
    match r { Ok(t) => Ok((t, wrong)), Err(e) => Err(broken_off(cut, &e, wrong)) }
}
/// Work in a project's VM, which is started for it. All of it can be interrupted, and with a limit it is when that is over.
pub fn visit<T: Send + 'static>(ctx: &Ctx, place: &Place, limit: Option<Duration>, f: impl FnOnce(&mut Machine, &Stop) -> crate::Result<T> + Send + 'static) -> Result<(T, Option<String>), No> {
    let mut bay = Bay::open(ctx, place)?;
    let stop = Stop::new();
    let heard = stop.clone();
    let (cut, r) = bay.work(ctx, Some(stop), limit, &mut |_| {}, move |vm, _| vm.run_cli(&heard, |m| { m.start()?; if heard.is_set() { Err(Fail::Stopped) } else { f(m, &heard) } }));
    let wrong = bay.engine.close(ctx);
    match r { Ok(t) => Ok((t, wrong)), Err(e) => Err(broken_off(cut, &e, wrong)) }
}
/// Why work did not come to its end, as the result says it.
pub fn broken_off(cut: Option<Cut>, e: &Fail, wrong: Option<String>) -> No {
    let (status, text) = match cut { Some(Cut::Timeout) => ("timeout", "Stopped, because the time was up."), Some(Cut::Unread) => ("stopped", "Stopped, because nobody read the output any more."), Some(Cut::Stopped) => ("stopped", "Stopped."), None => ("failed", "") };
    let all: Vec<String> = [text, &e.msg(), &wrong.unwrap_or_default()].iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    No::new(status, if all.is_empty() { "The work broke off.".into() } else { all.join(" ") }).hint(spoiled(&e.msg()))
}
/// What to do about a set of evidence that is not what it was. The engine looks at that whenever the VM starts, and then starts none.
/// Empty for every other error.
pub fn spoiled(error: &str) -> String {
    let after = |e: &str| [" no longer matches ", " failed verification", " FAILED "].iter().find_map(|w| e.split_once(w)).map(|(name, _)| name.to_string());
    let Some(name) = error.strip_prefix("Evidence set ").and_then(after) else { return String::new() };
    format!("baryframe-cli evidence remove {name} deletes the set, and evidence add makes it anew from its folder. Until then the project's VM does not start.")
}

/// What fills the standard input of a command in the VM.
pub type Fill = Box<dyn FnOnce(ChildStdin) + Send>;
/// Runs one command in the VM, which is started already, with a thread for each of its streams, and returns its exit code and what
/// the two readers made of its output. What is stopped takes the VM down with it, as in the engine: the command would go on in
/// there. A reader that fails ends the command.
pub fn talk<A: Send + 'static, B: Send + 'static>(m: &mut Machine, cmd: &str, input: Stdio, fill: Option<Fill>, out: impl FnOnce(ChildStdout) -> crate::Result<A> + Send + 'static, er: impl FnOnce(ChildStderr) -> B + Send + 'static, stop: &Stop) -> crate::Result<(i32, A, B)> {
    let Some(vm) = m.vm.as_ref() else { return err("The VM is not running.") };
    let mut p = vm.ssh(cmd).stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let (Some(fill), Some(to)) = (fill, p.stdin.take()) { thread::spawn(move || fill(to)); }
    let (tx, rx) = mpsc::channel::<bool>();
    let (o, e, also) = (p.stdout.take().expect("a pipe"), p.stderr.take().expect("a pipe"), tx.clone());
    let out = thread::spawn(move || { let r = out(o); let _ = tx.send(r.is_ok()); r });
    let er = thread::spawn(move || { let r = er(e); let _ = also.send(true); r });
    let mut closed = 0;
    loop {
        // One that has ended was not stopped.
        if stop.is_set() && matches!(p.try_wait(), Ok(None)) {
            let _ = p.kill(); let _ = p.wait();
            // What a reader had begun here is taken back by it.
            while closed < 2 && rx.recv_timeout(Duration::from_secs(5)).is_ok() { closed += 1 }
            return Err(m.close().err().unwrap_or(Fail::Stopped));
        }
        match rx.recv_timeout(Duration::from_millis(250)) { Ok(good) => { closed += 1; if !good { let _ = p.kill(); } } Err(mpsc::RecvTimeoutError::Disconnected) => closed = 2, Err(mpsc::RecvTimeoutError::Timeout) => {} }
        if closed >= 2 && guest::wait_for(&mut p, Duration::from_millis(250)).is_some() { break }
        // A connection to a VM that is gone may not notice it.
        if m.vm.as_mut().is_none_or(|vm| vm.exit_code().is_some()) && matches!(p.try_wait(), Ok(None)) {
            if guest::wait_for(&mut p, Duration::from_secs(1)).is_none() { let _ = p.kill(); }
            break;
        }
    }
    let rc = p.wait().map_or(-1, guest::code);
    let broke = |_| Fail::Error("What the VM sent could not be read.".into());
    Ok((rc, out.join().map_err(broke)??, er.join().map_err(broke)?))
}
/// What a command is given of what its owner opened to the VM, as the engine's own shell calls have it.
pub fn around(vm: &Guest) -> String {
    let mut all = String::new();
    if features::present("egress") && vm.egress { all += egress::ENV }
    if features::present("gitrelay") && !vm.git.is_empty() { all += &gitrelay::environment(&vm.git) }
    all
}

// ---- shell ----
/// It has to fit into one argument in the VM, which holds 128 KiB.
const LONGEST: usize = 100_000;
/// The guest's side of shell. The script comes first on standard input, so that nothing of it is on a command line or takes part
/// in one, and what follows it is the script's own input. The script runs in a Bash of its own: this one turns the end by a signal
/// into an exit code, which the connection could not carry, and leaves a mark if 255 was the script's, since the connection uses
/// that for its own failures.
const RELAY: &str = r#"LC_ALL=C IFS= read -rN "$1" s || exit 255
exec 3>&2 2>/dev/null
ulimit -f $(($2 * 1024))
/bin/bash -c "$s" bash 2>&3 3>&-
rc=$?
[ $rc = 255 ] && : > /tmp/.bf-255
exit $rc"#;
/// How much of each stream the result line holds. All of it is in the output events.
const KEPT: usize = 1 << 20;

/// The end of what a command wrote, where a log says how it went.
#[derive(Default)]
struct Tail { raw: Vec<u8>, cut: bool }
impl Tail {
    fn add(&mut self, raw: &[u8]) { self.raw.extend_from_slice(raw); if self.raw.len() > 2 * KEPT { self.trim() } }
    fn trim(&mut self) {
        if self.raw.len() <= KEPT { return }
        self.cut = true;
        let from = self.raw.len() - KEPT;
        // Not from the middle of a character.
        let from = from + self.raw[from..].iter().take(3).take_while(|b| **b & 0xC0 == 0x80).count();
        self.raw.drain(..from);
    }
    fn text(&mut self) -> String { self.trim(); String::from_utf8_lossy(&self.raw).into_owned() }
}
/// One word of a command that was given in several. It stays one word, whatever is in it. Only what stands for names is left to
/// Bash: *.rs, ~ and $HOME.
fn word(w: &str) -> String {
    let plain = w.chars().all(|c| c.is_alphanumeric() || "_@%+=:,./-^*?[]~{}$".contains(c)) && w.split('$').skip(1).all(|r| r.is_empty() || r.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '{'));
    if plain && !w.is_empty() { w.into() } else { guest::shlex_quote(w) }
}
/// What the command line gives Bash to do, and what goes into its standard input.
struct Job { script: String, input: Option<Box<dyn Read + Send>> }
/// None if a person at a console wants a session. `here` says that it is for PowerShell in a folder of this computer, where a command
/// has no standard input and there are no sessions.
fn job(ctx: &Ctx, here: bool) -> Result<Option<Job>, No> {
    let (words, file) = (&ctx.p.words[..], ctx.p.get("file"));
    let none = || No::usage("There is no command.").hint("baryframe-cli shell ls -la\nIt can also come from --file FILE or from standard input.");
    let mut own = true;
    let script = match (words, file) {
        ([], Some("-")) => return Err(No::usage("--file needs a file. Without one, standard input is the script.")),
        ([], Some(f)) => read_file(f)?,
        (_, Some(_)) => return Err(No::usage("Give the command once: on the command line or with --file.")),
        ([], None) if ctx.world.typed => {
            if here { return Err(none()) }
            if ctx.p.has("json") { return Err(No::usage("A Bash session is for a person at a console, so it has no JSON output. Give a command.")) }
            return if ctx.feed.borrow().out.live { Ok(None) } else { Err(none()) }
        }
        ([], None) => { own = false; read_input(ctx)? }
        ([one], None) if one == "-" => { own = false; read_input(ctx)? }
        ([one], None) => one.clone(),
        ([first, _, ..], None) if !here && first.contains(char::is_whitespace) && turned(words) == Some(first) => return Err(No::usage(format!("{} is a path of Windows, and the command is for the VM.", crate::cut(first, 120))).hint(BETWEEN)),
        ([first, ..], None) if first.contains(char::is_whitespace) => return Err(No::usage("Put all of the command between one pair of quotes, or none of it.")
            .hint("Windows PowerShell 5.1 drops double quotes inside an argument. Use single quotes there, or send the script through standard input:\n  'echo \"a  b\"' | baryframe-cli shell")),
        (all, None) if here => local::line(all),
        (all, None) => all.iter().map(|w| word(w)).collect::<Vec<_>>().join(" "),
    };
    // PowerShell and Windows editors end lines in a way that Bash takes for a part of the command.
    let script = script.replace("\r\n", "\n");
    if script.trim().is_empty() { return Err(none()) }
    if here && script.len() > SCRIPT_BYTES { return Err(No::usage("The script is longer than 256 KiB.")) }
    if !here && script.len() > LONGEST { return Err(No::usage("The script is longer than 100 KB.").hint("Put it into the project and run it from there:\n  baryframe-cli file put build.sh\n  baryframe-cli shell bash build.sh")) }
    // What a person types is for this program. Everything else that is piped in belongs to the command.
    let input = if own && !here && !ctx.world.typed { ctx.world.input.borrow_mut().take() } else { None };
    Ok(Some(Job { script, input }))
}

/// What the two streams of a command bring: shown as it comes, and the end of it kept for the result line.
struct Heard { rx: mpsc::Receiver<(bool, Vec<u8>)>, tails: [Tail; 2], began: Instant }
type Sender = mpsc::SyncSender<(bool, Vec<u8>)>;
/// This many pieces can be waiting to be shown.
const WAITING: usize = 64;
impl Heard {
    fn new() -> (Sender, Heard) { let (tx, rx) = mpsc::sync_channel(WAITING); (tx, Heard { rx, tails: Default::default(), began: Instant::now() }) }
    /// As many at a time as can be waiting, so that a command that writes without end does not keep Ctrl-C from being seen.
    fn show(&mut self, ctx: &Ctx) {
        for (side, raw) in self.rx.try_iter().take(WAITING) { if ctx.p.has("json") { self.tails[side as usize].add(&raw) } ctx.feed.borrow_mut().out.pass(side, &raw, raw.is_empty()) }
    }
    /// How the command ended. `file_mb` is the VM's limit for a file, and None without a VM.
    fn answer(mut self, ctx: &Ctx, place: &Place, (cut, r): (Option<Cut>, crate::Result<i32>), wrong: Option<String>, file_mb: Option<i64>) -> Result<Answer, No> {
        let mut v = place.fields();
        let more = json!({"exit_code": r.as_ref().ok(), "stdout": self.tails[0].text(), "stderr": self.tails[1].text(), "cut": self.tails[0].cut || self.tails[1].cut, "seconds": (self.began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0, "vm_clean": file_mb.map(|_| clean(ctx, &wrong))});
        if let (Some(v), V::Object(more)) = (v.as_object_mut(), more) { v.extend(more) }
        if file_mb.is_none() { v["confined"] = json!(true) }
        let what = if file_mb.is_some() { "the VM did not shut down cleanly" } else { "it did not end cleanly" };
        match (r, wrong) {
            (Err(e), wrong) => Err(broken_off(cut, &e, wrong).with(v)),
            (Ok(0), None) => Ok(Answer::new(v, "")),
            (Ok(0), Some(e)) => Err(No::failed(format!("The command completed, but {what}. {e}")).hint("Check that the last file changes are there.").with(v)),
            (Ok(rc), wrong) => {
                let mut no = No::failed(format!("The command ended with exit code {rc}.{}", wrong.map_or(String::new(), |e| format!(" Besides, {what}. {e}")))).with(v);
                no.hint = why(&ctx.p.words, rc, file_mb);
                Err(no)
            }
        }
    }
}
/// One command where the project's commands run, as ssh would run it there: its output as it comes, its input as it comes, and its
/// exit code.
pub fn shell(ctx: &Ctx) -> Result<Answer, No> {
    let limit = ctx.p.time("timeout")?;
    // Which project it is says how the command is read, but a mistake in the command is told first.
    let aim = Aim::take(ctx);
    let job = job(ctx, aim.as_ref().is_ok_and(Aim::here))?;
    let aim = aim?;
    if aim.here() { return aside(ctx, aim, job.map_or(String::new(), |j| j.script), limit) }
    let (place, _) = aim.settle(ctx)?;
    let Some(Job { script, input }) = job else { return session(ctx, &place) };
    let mut bay = Bay::open(ctx, &place)?;
    let stop = Stop::new();
    let (tx, mut out) = Heard::new();
    let (tell, heard) = (bay.engine.app.teller(None), stop.clone());
    let done = bay.work(ctx, Some(stop), limit, &mut |_| out.show(ctx), move |vm, _| vm.run_cli(&heard, |m| {
        m.start()?;
        if heard.is_set() { return Err(Fail::Stopped) }
        let cmd = format!("cd /data/project || exit 1; {}exec /bin/bash -c {} bash {} {}", m.vm.as_ref().map(around).unwrap_or_default(), guest::shlex_quote(RELAY), script.len(), m.file_mb);
        let fill: Fill = Box::new(move |mut to| if to.write_all(script.as_bytes()).is_ok() { if let Some(mut from) = input { let _ = io::copy(&mut from, &mut to); } });
        let (also, tell2) = (tx.clone(), tell.clone());
        let (rc, _, _) = talk(m, &cmd, Stdio::piped(), Some(fill), move |o| { pour(o, false, &tx, &tell); Ok(()) }, move |e| pour(e, true, &also, &tell2), &heard)?;
        let Some(vm) = m.vm.as_mut() else { return err("The VM is not running.") };
        if vm.exit_code().is_some() { return err("The VM ended while the command was running, so nobody knows how far it got.") }
        if rc == 255 && !matches!(vm.run("rm /tmp/.bf-255", Duration::from_secs(8)), Ok((0, _, _))) { return err("The connection to the VM broke while the command was running, so nobody knows how far it got.") }
        Ok(rc)
    }));
    let file_mb = bay.vm.tune().file_mb;
    let wrong = bay.engine.close(ctx);
    out.answer(ctx, &place, done, wrong, Some(file_mb))
}
/// The same in a folder of this computer, for a project that has no VM. Windows holds the command to the folder, and nobody is asked,
/// because the owner typed it.
fn aside(ctx: &Ctx, aim: Aim, script: String, limit: Option<Duration>) -> Result<Answer, No> {
    aim.fine(ctx)?;
    let (place, _) = aim.settle(ctx)?;
    let engine = Engine::open(ctx, &place, json!({"command": ctx.command, "project": place.id, "project_name": place.name}))?;
    let (mut engine, site) = engine.then(ctx, |e| {
        e.app.open_beside(&place.folder);
        e.bench.as_ref().map(|b| b.site.clone()).ok_or_else(|| No::failed("The folder could not be prepared."))
    })?;
    let stop = Stop::new();
    let (tx, mut out) = Heard::new();
    let (tell, heard) = (engine.app.teller(None), stop.clone());
    let done = engine.work(ctx, Some(stop), limit, &mut |_| out.show(ctx), move |_| {
        // It says nothing here, and wakes the loop.
        let mut pass = |side: bool, raw: Vec<u8>| { let _ = tx.send((side, raw)); tell(Msg::Mail) };
        let r = site.typed(&script, &heard, &mut pass);
        for side in [false, true] { pass(side, vec![]) }
        r
    });
    let wrong = engine.close(ctx);
    out.answer(ctx, &place, done, wrong, None)
}
/// A word that a shell of this computer has made a path of Windows out of, before this program saw it.
fn turned(words: &[String]) -> Option<&String> {
    let path = |w: &str| { let b = w.as_bytes(); b.len() > 2 && b[0].is_ascii_alphabetic() && &b[1..3] == b":/" };
    words.iter().find(|w| path(w) || w.split_once('=').is_some_and(|(_, v)| path(v)))
}
const BETWEEN: &str = "Git Bash makes one out of whatever begins with a slash. Put the whole command between quotes, with a name first:\n  baryframe-cli shell \"ls /data/project/src\"";
/// What may be behind an exit code that the command itself does not explain.
fn why(words: &[String], rc: i32, file_mb: Option<i64>) -> String {
    if let (153, Some(file_mb)) = (rc, file_mb) { return format!("A file reached {file_mb} MB, the limit that shell_file_mb sets. baryframe-cli config set shell_file_mb 256 raises it.") }
    let [first, rest @ ..] = words else { return String::new() };
    if let (Some(w), Some(_)) = (turned(words), file_mb) { return format!("{} is a path of Windows, and the command ran in the VM. {BETWEEN}", crate::cut(w, 120)) }
    if first.contains(char::is_whitespace) { return String::new() }
    if let Some(o) = rest.iter().find(|w| super::OPTIONS.iter().any(|o| w.strip_prefix("--") == Some(o.name)) && !["--help", "--version", "--all", "--quiet", "--verbose", "--name", "--output"].contains(&w.as_str())) { return format!("{o} went to the command. An option for baryframe-cli goes before it.") }
    if let Some(o) = rest.iter().find(|w| ["&&", "||", "|", ";", "&", ">", ">>", "<", "2>&1"].contains(&w.as_str())) { return format!("{o} was a word like the others. To use it, put the whole command between quotes.") }
    String::new()
}
/// Hands on what a stream of the command brings, and with nothing in it, its end.
fn pour(mut from: impl Read, side: bool, to: &mpsc::SyncSender<(bool, Vec<u8>)>, tell: &impl Fn(Msg)) {
    let mut b = vec![0; 1 << 15];
    loop {
        let n = match from.read(&mut b) { Ok(n) => n, Err(e) if e.kind() == io::ErrorKind::Interrupted => continue, Err(_) => 0 };
        let gone = to.send((side, b[..n].to_vec())).is_err();
        // It says nothing here, and wakes the loop.
        tell(Msg::Mail);
        if n == 0 || gone { return }
    }
}
/// Bash in the VM for the person at the console. Its client has the console to itself, Ctrl-C included, until Bash ends.
fn session(ctx: &Ctx, place: &Place) -> Result<Answer, No> {
    ctx.alone();
    let mut bay = Bay::open(ctx, place)?;
    let (began, stop) = (Instant::now(), Stop::new());
    let heard = stop.clone();
    let (cut, r) = bay.work(ctx, Some(stop.clone()), None, &mut |_| {}, move |vm, _| vm.run_cli(&heard, |m| { m.start()?; if heard.is_set() { Err(Fail::Stopped) } else { Ok(()) } }));
    if let Err(e) = r { let wrong = bay.engine.close(ctx); return Err(broken_off(cut, &e, wrong)) }
    ctx.say(&format!("Bash in the VM of {}. exit ends it.", place.name));
    let quiet = std::mem::replace(&mut ctx.feed.borrow_mut().out.quiet, true);
    let heard = stop.clone();
    let (cut, r) = bay.work(ctx, Some(stop), None, &mut |_| {}, move |vm, _| vm.run_cli(&heard, |m| {
        let file_mb = m.file_mb;
        let Some(vm) = m.vm.as_mut() else { return err("The VM is not running.") };
        let cmd = format!("cd /data/project || exit 1; {}ulimit -f $(({file_mb} * 1024)); unset HISTFILE; export PS1={}; exec /bin/bash --norc -i", around(vm), guest::shlex_quote("vm:\\w\\$ "));
        let mut c = vm.ssh_with(&["-tt".into()], &cmd);
        c.env("TERM", "xterm-256color").stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        // Every other client is started without a console. This one gets ours.
        #[cfg(windows)]
        { use std::os::windows::process::CommandExt; c.creation_flags(0); }
        let mut p = c.spawn()?;
        let rc = loop {
            if let Some(st) = guest::wait_for(&mut p, Duration::from_millis(100)) { break guest::code(st) }
            if heard.is_set() { let _ = p.kill(); let _ = p.wait(); return Err(Fail::Stopped) }
        };
        if vm.exit_code().is_some() || rc == 255 && !matches!(vm.run("true", Duration::from_secs(8)), Ok((0, _, _))) { return err("The connection to the VM broke.") }
        Ok(rc)
    }));
    ctx.feed.borrow_mut().out.quiet = quiet;
    let wrong = bay.engine.close(ctx);
    let rc = r.map_err(|e| broken_off(cut, &e, wrong.clone()))?;
    if let Some(e) = wrong { return Err(No::failed(format!("The session ended, but the VM did not shut down cleanly. {e}")).hint("Check that the last file changes are there.")) }
    let mut v = place.fields();
    let more = json!({"exit_code": rc, "stdout": "", "stderr": "", "cut": false, "seconds": (began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0, "vm_clean": clean(ctx, &None)});
    if let (Some(v), V::Object(more)) = (v.as_object_mut(), more) { v.extend(more) }
    Ok(Answer::new(v, ""))
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))] // The VM's stand-in needs Unix, and most of these need the VM.
mod tests {
    use super::*;
    use super::super::{fixture::{has_disk, until}, pick, state, tests::{files, Rig}, Halt};
    use crate::{profile, s};
    use std::{fs, sync::{atomic::Ordering, Arc}};

    #[test]
    fn a_word_stays_one_word_and_names_are_left_to_bash() {
        for (w, want) in [("ls", "ls"), ("*.rs", "*.rs"), ("$HOME/x", "$HOME/x"), ("~", "~"), ("{a,b}", "{a,b}"), ("a b", "'a b'"), ("", "''"), ("foo|bar", "'foo|bar'"), ("print(1)", "'print(1)'"), ("it's", "'it'\"'\"'s'"),
                          ("\\.rs$", "'\\.rs$'"), ("{print$1}", "'{print$1}'"), ("end$", "end$"), ("&&", "'&&'"), ("#x", "'#x'"), ("日本", "日本")] { assert_eq!(word(w), want, "{w}") }
    }
    #[test]
    fn the_end_of_long_output_is_kept_and_begins_with_a_whole_character() {
        let mut t = Tail::default();
        for _ in 0..3 { t.add("日".repeat(KEPT / 3).as_bytes()) }
        t.add(b"end");
        let text = t.text();
        assert!(t.cut && text.len() <= KEPT && text.len() > KEPT - 4 && text.starts_with('日') && text.ends_with("日end"));
        let mut t = Tail::default();
        t.add(b"all"); t.add(b"");
        assert_eq!((t.text().as_str(), t.cut), ("all", false));
    }
    /// The folders that nothing is copied out of are the ones the window keeps from an import.
    #[test]
    fn its_own_folders_are_the_ones_of_the_window() {
        let rig = Rig::new();
        let app = crate::app::App::start(Box::new(super::super::feed::Screen(std::rc::Rc::new(std::cell::RefCell::new(super::super::feed::Feed::new(super::super::out::tests::pair(false, true, false).0, false, false))))),
            crate::app::Host { data: rig.data(), seal: Arc::new(super::super::tests::TestSeal), paths: rig.world("").paths, endpoint: None }, { fs::create_dir_all(rig.data()).unwrap(); crate::app::lock(&rig.data().join("desktop.lock")).unwrap() }, true).unwrap();
        assert_eq!(shielded(&rig.world("")), app.protected());
    }
    /// QEMU for Windows cannot open a path with a letter outside ASCII, so it runs in a folder from which it needs none.
    #[test]
    fn a_data_folder_that_is_not_beside_runtime_may_have_any_name() {
        use std::path::Path;
        let at = |runtime: &str, files: &[&str]| guest::qemu_folder(Path::new(runtime), &files.iter().map(Path::new).collect::<Vec<_>>()).map(|p| p.display().to_string());
        // Where all is ASCII, and in the window, whose data is always beside it.
        for (runtime, files) in [("/bf/runtime", ["/data/a/project.raw", "/tmp/x/boot.log"]), ("/Zoë/bf/runtime", ["/Zoë/bf/data/a/project.raw", "/Zoë/bf/data/a/x/boot.log"]), ("/Zoë/bf/runtime", ["/data/a/project.raw", "/tmp/x/boot.log"])] {
            assert_eq!(at(runtime, &files).as_deref(), Some(runtime));
        }
        // Elsewhere: in the project's folder, from which runtime can be named, too.
        for (runtime, files) in [("/bf/runtime", ["/Größe/a/project.raw", "/tmp/x/boot.log"]), ("/Zoë/bf/runtime", ["/Zoë/Größe/a/project.raw", "/Zoë/Größe/a/x/boot.log"])] {
            assert_eq!(at(runtime, &files).as_deref(), Path::new(files[0]).parent().unwrap().to_str());
        }
        // Both have such a letter where the other does not lie. Then nothing is started that could only fail.
        assert_eq!(at("/Zoë/bf/runtime", &["/Größe/a/project.raw"]), None);
        let rig = Rig::new();
        let w = |runtime: &str, data: &str| World { data: rig.home.join(data), paths: guest::Paths { runtime: rig.home.join(runtime), ..rig.world("").paths }, ..rig.world("") };
        assert!(unreachable(&w("runtime", "data")).is_none() && unreachable(&w("Zoë/runtime", "data")).is_none() && unreachable(&w("runtime", "Größe")).is_none());
        let why = unreachable(&w("Zoë/runtime", "Größe")).unwrap();
        assert!(why.starts_with("QEMU opens no path with letters outside ASCII, and both ") && why.contains("Größe"), "{why}");
    }
    #[test]
    fn a_command_line_that_cannot_run_starts_nothing() {
        let rig = Rig::new();
        rig.go(&["project", "create", "Alpha"]);
        let no = |line: &[&str], input: &str, code: i32, why: &str| { let mut all = line.to_vec(); all.insert(1, "--json"); let done = rig.go_with(&all, input); let r = done.result(); assert!(done.code == code && s(&r["error"]).contains(why), "{line:?}: {r}"); r };
        no(&["shell"], "", 2, "There is no command.");
        no(&["shell"], " \r\n ", 2, "There is no command.");
        no(&["shell", "a b", "c"], "", 2, "between one pair of quotes");
        let r = no(&["shell", "C:/Program Files/Git/usr/bin/ls", "x"], "", 2, "C:/Program Files/Git/usr/bin/ls is a path of Windows");
        assert!(s(&r["hint"]).starts_with("Git Bash makes one out of"), "{r}");
        no(&["shell", "--file", "x.sh", "ls"], "", 2, "Give the command once");
        no(&["shell", "--file", "-"], "", 2, "--file needs a file.");
        no(&["shell", "--file", "no-such.sh"], "", 2, "no-such.sh could not be read");
        no(&["shell"], &"x".repeat(LONGEST + 1), 2, "longer than 100 KB");
        no(&["shell"], "a\0b", 2, "is not text");
        no(&["shell", "--timeout", "never", "ls"], "", 2, "--timeout needs a time");
        no(&["shell", "-p", "Beta", "ls"], "", 2, "Beta");
        let r = no(&["shell", "ls"], "", 3, "A VM cannot start here.");
        assert!(s(&r["error"]).contains("qemu-system-x86_64.exe") && s(&r["hint"]).contains("BARYFRAME_HOME"), "{r}");
        // A person without a command gets a session, which no program can have.
        let world = || super::super::World { typed: true, ..rig.world("") };
        assert!(rig.go_in(&["shell", "--json"], world()).result()["error"].as_str().unwrap().contains("for a person at a console"));
        assert_eq!(rig.go_in(&["shell"], world()).code, 2);
        assert!(files(&rig.project()) == ["project.json"], "{:?}", files(&rig.project()));
    }

    #[cfg(unix)]
    fn ready() -> Rig { let rig = Rig::new(); assert_eq!(rig.go(&["project", "create", "Alpha"]).code, 0); rig.vm(); rig }
    #[cfg(unix)]
    #[test]
    fn a_command_runs_in_the_vm_and_its_output_comes_through() {
        let rig = ready();
        let done = rig.go(&["shell", "echo one > a.txt; cat a.txt; echo two >&2; pwd"]);
        assert_eq!((done.code, done.out.as_str(), done.err.as_str()), (0, format!("one\n{}\n", rig.disk().display()).as_str(), "Starting the private VM\ntwo\n"));
        assert_eq!((fs::read_to_string(rig.disk().join("a.txt")).unwrap().as_str(), rig.boots(), has_disk(&rig.project())), ("one\n", 1, true));
        // It is no session, and no model had any part in it.
        assert!(profile::chats(&rig.project()).is_empty());
        // Of several words each stays one.
        assert_eq!(rig.go(&["shell", "-q", "printf", "%s|", "a b", "it's", "*.txt", "$NOTHING", "(1)", "", "-p"]).out, "a b|it's|a.txt|(1)||-p|");
        // What is piped in belongs to the command, and begins where the script ends.
        assert_eq!(rig.go_with(&["shell", "echo 日本; cat; echo end"], "über\r\nzwei").out, "日本\nüber\r\nzweiend\n");
        assert_eq!(rig.go_with(&["shell", "head", "-n", "1"], "first\nsecond\n").out, "first\n");
        // Without a command it is the script. Lines may end as Windows ends them.
        assert_eq!(rig.go_with(&["shell"], "echo naïve\r\nif true; then\r\n  echo \"a  b\"\r\nfi\r\n").out, "naïve\na  b\n");
        fs::write(rig.home.join("s.sh"), "\u{feff}read x\r\necho \"got $x\"\r\n").unwrap();
        assert_eq!(rig.go_with(&["shell", "--file", rig.home.join("s.sh").to_str().unwrap()], "this\n").out, "got this\n");
        // A script may hold a key, as a prompt may.
        assert_eq!(rig.go(&["shell", "echo sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz | wc -c"]).out.trim(), "50");
        assert!(files(&rig.home.join("runtime").join("disks")).len() == 1 && files(&rig.disk()) == ["a.txt"]);
    }
    #[cfg(unix)]
    #[test]
    fn a_program_gets_the_exit_code_and_the_end_of_the_output() {
        let rig = ready();
        let done = rig.json(&["shell", "echo out; echo err >&2; exit 3"]);
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), &r["exit_code"], s(&r["stdout"]), s(&r["stderr"]), &r["cut"], &r["vm_clean"]), (1, "failed", &json!(3), "out\n", "err\n", &json!(false), &json!(true)), "{r}");
        assert_eq!((s(&r["error"]), r.get("hint")), ("The command ended with exit code 3.", None));
        let kinds = done.kinds();
        assert!(kinds[..2] == ["vm", "vm"] && kinds[2..kinds.len() - 1].iter().all(|k| k == "output") && kinds.len() == 5, "{kinds:?}");
        // 255 is also what a broken connection gives, and a signal gives none.
        for (script, rc) in [("exit 255", 255), ("kill -9 $$", 137), ("exit 0", 0), ("no-such-program x", 127)] {
            let done = rig.json(&["shell", script]);
            assert_eq!((done.result()["exit_code"].as_i64(), done.code), (Some(rc), (rc != 0) as i32), "{script}: {}", done.out);
        }
        // Long output is all there. The result line has the end of it.
        let done = rig.json(&["shell", "head -c 3000000 /dev/zero | tr '\\0' x; echo end"]);
        let r = done.result();
        let all: String = done.lines().iter().filter(|e| e["type"] == "output").map(|e| s(&e["text"]).to_string()).collect();
        assert!(all.len() == 3_000_004 && r["cut"] == true && s(&r["stdout"]).len() == KEPT && s(&r["stdout"]).ends_with("xend\n") && r["exit_code"] == 0);
        assert_eq!(rig.go(&["shell", "head -c 3000000 /dev/zero | tr '\\0' x"]).out.len(), 3_000_000);
        // An option of this program that went to the command is noticed when the command did not like it.
        let done = rig.go(&["shell", "ls", "--json"]);
        assert!(done.code == 1 && done.err.contains("--json went to the command."), "{}", done.err);
        let done = rig.go(&["shell", "ls", "C:/Program Files/Git/data/project/src"]);
        assert!(done.code == 1 && done.err.contains("C:/Program Files/Git/data/project/src is a path of Windows") && done.err.contains("\n  baryframe-cli shell \"ls /data/project/src\""), "{}", done.err);
        assert!(rig.go(&["shell", "C:/Program Files/Git/usr/bin/ls /tmp"]).err.contains("Git Bash makes one out of whatever begins with a slash."));
        assert!(!rig.go(&["shell", "ls", "http://example.com/x", "a:b", "x=y"]).err.contains("Windows") && turned(&["--file=D:/x".to_string()]).is_some());
        let done = rig.go(&["shell", "ls", "|", "wc"]);
        assert!(done.code == 1 && done.err.contains("| was a word like the others."), "{}", done.err);
    }
    /// Ctrl-C, a time limit, a stop from elsewhere and a reader that left all end the command, and the VM still shuts down cleanly.
    #[cfg(unix)]
    #[test]
    fn a_command_can_be_stopped() {
        let mut rig = ready();
        let begun = |rig: &Rig, name: &str| { let p = rig.disk().join(name); move || until("the command", || p.exists()) };
        let (halt, when) = (rig.halt.clone(), begun(&rig, "one"));
        let t = thread::spawn(move || { when(); halt.ask(); });
        let done = rig.json(&["shell", "echo begun; touch one; sleep 4; touch late"]);
        t.join().unwrap();
        let r = done.result();
        assert_eq!((done.code, s(&r["status"]), s(&r["error"]), &r["exit_code"], s(&r["stdout"]), &r["vm_clean"]), (130, "stopped", "Stopped.", &V::Null, "begun\n", &json!(true)), "{r}");
        rig.halt = Halt::default();
        let r = rig.json(&["shell", "sleep 4", "--timeout", "1s"]).result();
        assert_eq!((s(&r["status"]), s(&r["error"])), ("timeout", "Stopped, because the time was up."), "{r}");
        let (home, when) = (rig.home.clone(), begun(&rig, "two"));
        let id = pick::stem(&rig.project());
        let t = thread::spawn(move || { when(); let data = home.join("data"); let by = state::holder(&data, &id).unwrap(); state::ask_stop(&data, &id, s(&by["run"])).unwrap(); });
        assert_eq!(rig.go(&["shell", "touch two; sleep 4"]).code, 130);
        t.join().unwrap();
        let (gone, when) = (rig.unread.clone(), begun(&rig, "three"));
        let t = thread::spawn(move || { when(); gone.store(true, Ordering::SeqCst); });
        let done = rig.go(&["shell", "touch three; for i in $(seq 40); do echo $i; sleep 0.1; done"]);
        t.join().unwrap();
        assert!(done.code == 130 && done.err.contains("nobody read the output any more"), "{} {}", done.code, done.err);
        rig.unread.store(false, Ordering::SeqCst);
        assert_eq!(rig.boots(), 4);
        // Nothing of it stays in the way.
        assert_eq!(rig.go(&["shell", "ls one two three"]).code, 0);
    }
}
