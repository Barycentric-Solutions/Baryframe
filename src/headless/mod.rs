//! baryframe-cli: the engine of the window, for a terminal and for programs that read JSON Lines. It opens the same data
//! folder with the same App, so a project, a session or a setting is one and the same in both. What differs is who looks on:
//! feed.rs hears the engine's messages where the window would draw them.
mod args;
mod bring;
mod chat;
mod complete;
#[cfg(windows)]
mod confine;
mod console;
mod door;
mod engine;
mod feed;
mod files;
#[cfg(test)]
mod fixture;
mod keep;
mod life;
mod line;
mod local;
mod manage;
mod out;
mod pick;
mod run;
mod shade;
mod serve;
mod setup;
mod state;
mod system;
mod timers;
mod vm;
pub(crate) use state::{carry_over, settings_lock};

use crate::{app::Host, guest::Paths, profile::Seal, store, V};
use args::{Cmd, Opt, Parsed};
use console::How;
use feed::Feed;
use out::{Look, Out};
use serde_json::json;
use std::{cell::RefCell, collections::HashMap, io::{self, IsTerminal, Read}, path::PathBuf, rc::Rc, sync::{atomic::{AtomicBool, AtomicU32, Ordering}, mpsc::{self, RecvTimeoutError}, Arc}, thread, time::{Duration, Instant}};

/// The version of what --json writes. It goes up when something a program may rely on goes away or changes its meaning.
pub const SCHEMA: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How a command can end, the exit code that says so, and what it means. Programs rely on these, so they do not change.
pub const ENDS: [(&str, i32, &str); 9] = [
    ("completed", 0, "It was done."),
    ("failed", 1, "It began and did not succeed. What was completed before that is kept."),
    ("usage", 2, "The command line is not understood, or names something that is not there. Nothing was done."),
    ("not_ready", 3, "Something it needs is missing, such as a model, a key or a sign-in. Nothing was done."),
    ("busy", 4, "The Baryframe window or another run is using it. Nothing was done. --wait waits for it."),
    ("step_limit", 5, "The turn paused at --max-steps. Continue the session to go on."),
    ("timeout", 6, "The turn was stopped at --timeout. What it had done is kept."),
    ("denied", 7, "The owner's approval was needed and was not given."),
    ("stopped", 130, "It was stopped with Ctrl-C or with baryframe-cli stop. What it had done is kept."),
];
pub fn exit_code(status: &str) -> i32 { ENDS.iter().find(|e| e.0 == status).map_or(1, |e| e.1) }
/// The fields of every result line. A question mark says that one is there only when it applies.
pub const RESULT: &str = "ok status exit command run workdir? error? hint? in_use? candidates? forced?";

/// Why a command did not do what was asked. The status is one of ENDS.
#[derive(Debug)]
pub struct No { pub status: &'static str, pub error: String, pub hint: String, pub data: V }
impl No {
    pub fn new(status: &'static str, error: impl Into<String>) -> No { No { status, error: error.into(), hint: String::new(), data: V::Null } }
    pub fn usage(error: impl Into<String>) -> No { No::new("usage", error) }
    pub fn failed(error: impl Into<String>) -> No { No::new("failed", error) }
    pub fn not_ready(error: impl Into<String>) -> No { No::new("not_ready", error) }
    /// What to do about it, for a person and for a program that can act on it.
    pub fn hint(mut self, hint: impl Into<String>) -> No { self.hint = hint.into(); self }
    pub fn with(mut self, data: V) -> No { self.data = data; self }
}
/// What a command that did its work has to say: fields for the result line, and the same for a person.
#[derive(Default)]
pub struct Answer { pub data: V, pub text: String, look: Look }
impl Answer {
    pub fn new(data: V, text: impl Into<String>) -> Answer { Answer { data, text: text.into(), look: Look::Plain } }
    /// The same, with a look of its own at a console.
    pub fn looks(self, look: Look) -> Answer { Answer { look, ..self } }
}
pub type Act = fn(&Ctx) -> Result<Answer, No>;
/// Takes a line from the person at the console, after a prompt.
pub type Ask = Arc<dyn Fn(&str, How) -> io::Result<String> + Send + Sync>;

/// How often the person at the keyboard asked to stop. The first time ends the work as the window's Stop button does.
#[derive(Clone, Default)]
pub struct Halt { own: Arc<AtomicU32>,
    /// That of the whole program, for one request of several.
    all: Option<Arc<AtomicU32>>,
    /// Whether nothing is at work, so that there is nothing to end by force.
    calm: Arc<AtomicBool> }
impl Halt {
    pub fn ask(&self) -> u32 { self.own.fetch_add(1, Ordering::SeqCst) + 1 }
    pub fn count(&self) -> u32 { std::iter::once(&self.own).chain(&self.all).map(|n| n.load(Ordering::SeqCst)).sum() }
    /// For one request of several, which can be stopped alone. What stops the program stops it too.
    pub fn part(&self) -> Halt { Halt { own: Arc::default(), all: Some(self.own.clone()), calm: Arc::default() } }
    /// What was to be stopped has ended, and the program goes on.
    pub fn clear(&self) { self.own.store(0, Ordering::SeqCst) }
    /// A chat waits for what is typed next, or is at work again.
    pub fn rest(&self, calm: bool) { self.calm.store(calm, Ordering::SeqCst) }
    pub fn calm(&self) -> bool { self.calm.load(Ordering::SeqCst) }
}

/// What this program takes from the system around it. The tests bring their own.
pub struct World {
    pub home: PathBuf, pub data: PathBuf, pub seal: Arc<dyn Seal>, pub paths: Paths, pub endpoint: Option<(bool, String, u16)>,
    /// The BARYFRAME_ variables that are set to something.
    pub vars: HashMap<String, String>,
    /// Standard input, until a command takes it, and whether a person types there.
    pub input: RefCell<Option<Box<dyn Read + Send>>>, pub typed: bool,
    /// None if nobody is at a console to be asked.
    pub ask: Option<Ask>,
    /// What holds commands to a folder of this computer, for projects without a VM.
    pub cages: Arc<dyn local::Cages>,
    pub halt: Halt,
    /// Within serve, chat and keep: the engine that stays open from one command to the next.
    pub keep: Option<Rc<engine::Keep>>,
    /// With what this command can go on in another program, the one that keeps its project open. None within those three.
    pub hand: Option<Rc<keep::Hand>>,
    /// Whether this is within a chat, whose person sees all that went before and types what comes next.
    pub chat: bool,
    /// Whether the signed-in clients are the installed ones, which are looked for before a turn.
    pub installed: bool,
}
impl World {
    fn real(p: &Parsed, halt: Halt) -> Result<World, No> {
        let vars: HashMap<String, String> = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?.to_uppercase(), v.into_string().ok()?)))
            .filter(|(k, v)| k.starts_with("BARYFRAME_") && !v.trim().is_empty()).collect();
        let given = |option: &str, var: &str| -> Result<Option<PathBuf>, No> {
            let Some(text) = p.get(option).or(vars.get(var).map(String::as_str)) else { return Ok(None) };
            std::path::absolute(text.trim()).map(Some).map_err(|_| No::usage(format!("--{option} needs a folder.")))
        };
        let beside = || std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
        let home = given("home", "BARYFRAME_HOME")?.unwrap_or_else(beside);
        if !home.is_dir() { return Err(No::usage(format!("There is no folder {}.", home.display())).hint("--home names the Baryframe folder, the one that holds data and runtime.")) }
        let data = given("data", "BARYFRAME_DATA")?.unwrap_or_else(|| home.join("data"));
        #[cfg(not(fh_fixture_route))]
        let endpoint = None;
        // The test-only build talks to a loopback fixture and nothing else: without one it does not start.
        #[cfg(fh_fixture_route)]
        let endpoint = Some((false, "127.0.0.1".to_string(), crate::cli::fixture_port().ok_or_else(|| No::not_ready("Fixture build: set BF_FIXTURE_ROUTE to a loopback port."))?));
        #[cfg(windows)]
        let seal: Arc<dyn Seal> = Arc::new(crate::windows::Dpapi);
        #[cfg(not(windows))]
        let seal: Arc<dyn Seal> = Arc::new(NoSeal);
        #[cfg(windows)]
        let cages: Arc<dyn local::Cages> = Arc::new(confine::Windows);
        #[cfg(not(windows))]
        let cages: Arc<dyn local::Cages> = Arc::new(local::Nowhere);
        let ask = (io::stdin().is_terminal() && io::stderr().is_terminal()).then(|| Arc::new(console::line) as Ask);
        Ok(World { paths: Paths::installed(&home), home, data, seal, endpoint, vars, input: RefCell::new(Some(Box::new(io::stdin()))), typed: io::stdin().is_terminal(), ask, cages, halt, keep: None, hand: None, chat: false, installed: true })
    }
    pub fn var(&self, name: &str) -> Option<&str> { self.vars.get(name).map(String::as_str) }
    /// The same world for one command within serve, chat or keep, where nothing comes from standard input unless they give it.
    fn within(&self, keep: &Rc<engine::Keep>) -> World {
        World { home: self.home.clone(), data: self.data.clone(), seal: self.seal.clone(), paths: self.paths.clone(), endpoint: self.endpoint.clone(), vars: self.vars.clone(), input: RefCell::new(None), typed: self.typed, ask: self.ask.clone(),
            cages: self.cages.clone(), halt: self.halt.clone(), keep: Some(keep.clone()), hand: None, chat: false, installed: self.installed }
    }
    pub fn chats(&self) -> bool { self.chat }
}
#[cfg(not(windows))]
struct NoSeal;
#[cfg(not(windows))]
impl Seal for NoSeal {
    fn protect(&self, _: &[u8]) -> io::Result<Vec<u8>> { Err(io::Error::other("Keys are sealed to a Windows account, so saving one needs Windows.")) }
    fn unprotect(&self, _: &[u8]) -> io::Result<Vec<u8>> { Err(io::Error::other("Keys are sealed to a Windows account, so reading one needs Windows.")) }
}

/// One command at work.
pub struct Ctx { pub world: Rc<World>, pub feed: Rc<RefCell<Feed>>, pub p: Parsed, pub command: &'static str, pub run: String }
impl Ctx {
    /// The same command with other options, for one that does the work of another several times.
    pub fn like(&self, p: Parsed) -> Ctx { Ctx { world: self.world.clone(), feed: self.feed.clone(), p, command: self.command, run: self.run.clone() } }
    pub fn host(&self) -> Host {
        let w = &self.world;
        Host { data: w.data.clone(), seal: w.seal.clone(), paths: w.paths.clone(), endpoint: w.endpoint.clone() }
    }
    pub fn say(&self, t: &str) { self.feed.borrow_mut().out.say(t, Look::Dim) }
    pub fn event(&self, kind: &str, fields: V) { self.feed.borrow_mut().out.event(kind, fields) }
    /// Something the owner should know, whoever reads it.
    pub fn notice(&self, t: &str) { self.event("notice", json!({"text": t})); self.say(t) }
    pub fn wait(&self) -> Result<Duration, No> { Ok(self.p.time("wait")?.unwrap_or_default()) }
    /// This command does its work itself, also if another program keeps its project open.
    pub fn alone(&self) { if let Some(h) = &self.world.hand { h.stay() } }
    pub fn halted(&self) -> bool { self.world.halt.count() > 0 }
    /// Whatever this program starts ends with it, also when it is ended from outside.
    pub fn bind(&self) { console::bind_children().unwrap_or_else(|e| self.say(&format!("A VM may stay behind if this program is ended from outside. {e}"))) }
    /// A question that only a person at the console can answer. None: nobody is there, or a program reads the output.
    pub fn ask(&self, question: &str, hidden: bool) -> Result<Option<String>, No> {
        let Some(ask) = self.world.ask.as_ref().filter(|_| !self.p.has("json")) else { return Ok(None) };
        self.feed.borrow_mut().out.tell(question, Look::Bold);
        let said = ask("> ", if hidden { How::Hidden } else { How::Answer }).map_err(|e| No::failed(format!("The answer could not be read. {e}")))?;
        if self.halted() { return Err(No::new("stopped", "Stopped. Nothing was changed.")) }
        Ok(Some(said))
    }
    /// All of standard input, up to one byte more than `most`. Whoever pipes it in may leave its end open. That is waited for,
    /// and said, and Ctrl-C ends the wait.
    pub fn read(&self, most: usize) -> Result<Vec<u8>, No> {
        let Some(input) = self.world.input.borrow_mut().take() else {
            return Err(if self.world.chats() { No::usage("Nothing can be read from standard input here, because it is what the chat reads.").hint("Put the text after the command, or into a file.") } else { No::usage("Standard input was read already.") })
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || { let mut raw = vec![]; let _ = tx.send(input.take(most as u64 + 1).read_to_end(&mut raw).map(|_| raw)); });
        let (began, mut told) = (Instant::now(), self.world.typed);
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => return r.map_err(|e| No::failed(format!("Standard input could not be read. {e}"))),
                Err(RecvTimeoutError::Disconnected) => return Err(No::failed("Standard input could not be read.")),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.halted() { return Err(No::new("stopped", "Stopped before anything began.")) }
            if !told && began.elapsed() > Duration::from_secs(3) { told = true; self.notice("Waiting for the end of standard input.") }
        }
    }
    /// An option, or the variable that stands for it.
    pub fn switch(&self, option: &str, var: &str) -> bool {
        self.p.has(option) || self.world.var(var).is_some_and(|v| !matches!(v.trim().to_lowercase().as_str(), "0" | "off" | "no" | "false"))
    }
}

const fn opt(name: &'static str, short: Option<char>, value: &'static str, help: &'static str) -> Opt { Opt { name, short, value, help } }
pub const OPTIONS: &[Opt] = &[
    opt("project", Some('p'), "PROJECT", "The project: its ID, the start of its ID, or its name."),
    opt("session", Some('s'), "SESSION", "The session to continue: its ID or the start of it. Enough without --project."),
    opt("continue", Some('c'), "", "Continue the project's newest session."),
    opt("create", None, "", "Make the project if none has the name given with --project."),
    opt("execution", Some('x'), "MODE", "Where commands run: vm, in a virtual machine of the project's own, or local, in a folder of this computer."),
    opt("workdir", Some('C'), "DIR", "With --execution local: the folder that commands run in. Each folder has a project of its own, made when it is first named."),
    opt("tools", None, "LIST", "With --execution local: programs outside of Windows and Program Files that commands may use, such as python,node, or the folders they are in. none takes them back."),
    opt("approve", None, "HOW", "With --execution local: ask, to be asked at the console before each command, or confined, to let them run because Windows holds them to the folder."),
    opt("allow-network", None, "", "With --execution local: let commands reach the internet, in this run only."),
    opt("unconfined", None, "", "With --execution local: run commands with all your rights, in this run only. Each one is asked for at the console."),
    opt("model", Some('m'), "MODEL", "The model: provider/id, its label, or a part of its name that fits only one."),
    opt("effort", Some('e'), "LEVEL", "How hard the model thinks: default, low, medium, high, xhigh or max, as far as the model has them."),
    opt("max-steps", None, "N", "Pause the turn after this many model replies, from 1 to 500. The setting max_steps where it was changed, else 256."),
    opt("timeout", Some('t'), "TIME", "Stop after this long, such as 90s, 20m or 2h."),
    opt("subscription", None, "", "Refuse every model that is billed per use. BARYFRAME_SUBSCRIPTION=1 does the same."),
    opt("file", Some('f'), "FILE", "Read the prompt, or the script, from a text file."),
    opt("output", Some('o'), "FILE", "Also write the final reply to this file. An existing file is replaced."),
    opt("dry-run", None, "", "Check everything that can be checked without the provider, show what would run, and send nothing."),
    opt("deltas", None, "", "With --json: also report the reply piece by piece, as text events."),
    opt("verbose", Some('v'), "", "Show the whole output of every command the model runs."),
    opt("all", Some('a'), "", "Include what is normally left out: archived projects, models not meant for chat, or the timers of other projects."),
    opt("name", None, "NAME", "A name of one word for the session, which stands for its ID from then on."),
    opt("last", None, "N", "Show only the last N turns."),
    opt("confirm", None, "NAME", "The exact name of what is to go. Without it, a person at a console is asked for it."),
    opt("url", None, "URL", "The address of an API, for custom and for a connection of your own. It usually ends in /v1."),
    opt("format", None, "FORMAT", "The API that a connection of your own speaks: chat-completions, responses or messages. The first, unless another is given."),
    opt("model-id", None, "ID", "The ID of a model, for an API that does not list its models."),
    opt("region", None, "REGION", "The AWS region for Bedrock, such as us-east-1."),
    opt("aws-profile", None, "NAME", "Sign in to AWS with this profile instead of a key."),
    opt("no-key", None, "", "Do not ask for a key or read one: none is needed, or the saved one stays."),
    opt("no-vm", None, "", "Check only the files on Windows, and start no VM."),
    opt("recursive", Some('r'), "", "Also list what is in the folders below, except in .git."),
    opt("watch", None, "", "Stay, and run each timer when it is due, until Ctrl-C."),
    opt("idle", None, "TIME", "Let a project go, with its VM, once it was not used for this long. Without it, keep waits 10 minutes, and serve and chat go by the setting idle_seconds."),
    opt("foreground", None, "", "Do it here, until Ctrl-C, and not in a program in the background."),
    opt("replace", None, "", "Replace a file that is there already. Without it, nothing is ever replaced."),
    opt("json", None, "", "Write JSON Lines to standard output. The last line is always the result."),
    opt("quiet", Some('q'), "", "Show only the answer and what went wrong. With --json: write only the result line."),
    opt("wait", Some('w'), "TIME", "Wait this long for a project or data folder that is in use, instead of giving up at once."),
    opt("home", None, "DIR", "The Baryframe folder, which holds data and runtime. BARYFRAME_HOME, else this program's folder."),
    opt("data", None, "DIR", "The data folder, if it is not in the Baryframe folder. BARYFRAME_DATA does the same."),
    opt("help", Some('h'), "", "Explain a command."),
    opt("version", Some('V'), "", "Show the version."),
];
const WHERE: &str = "The project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.";
pub const COMMANDS: &[Cmd] = &[
    Cmd { name: "run", args: "[PROMPT] [-]", help: "Give a model one prompt and wait for the end of its turn. A new session is started unless one is continued.",
        options: "project session continue create execution workdir tools approve allow-network unconfined model effort max-steps timeout subscription file output dry-run deltas verbose",
        more: "The prompt is an argument, a --file, or standard input. A dash after the prompt adds standard input to it:\n  git diff | baryframe-cli run \"Review this change.\" -\nThe reply goes to standard output and progress to standard error. The VM starts only when the model runs a command.\nWithout --model, a session keeps the model it had, and a new one takes the model chosen with model select.\n\nIn a folder of this computer, instead of a VM:\n  baryframe-cli run -x local -C D:\\site \"Fix the failing test.\"\nThe model's commands then run in PowerShell in that very folder. Windows holds them to it: they cannot reach your other\nfiles, the network or this computer's services, and in .git they can only read. That is less than a VM keeps apart.\nEach command is shown and asked for, unless --approve confined lets them run. Without a console nobody can be asked.",
        // All of it is there once a turn began. A run that was refused before that has only the fields of every result.
        gives: "project? project_name? execution? session? model? provider? label? billing? effort? text? steps? tool_calls? tools_run? handoffs? turn_seconds? usage? session_usage? context? native_thread? vm_started? vm_clean? dry_run? new_session? max_steps? network? evidence? prompt_chars? confined? approval?",
        act: run::run },
    Cmd { name: "chat", args: "[PROMPT]", help: "Talk with a model at the console, one turn after another. The project, its VM and the model's own program stay open between them.",
        options: "project session continue create execution workdir tools approve allow-network unconfined model effort max-steps subscription verbose idle", more: chat::TYPED, gives: "session? turns", act: chat::chat },
    Cmd { name: "serve", args: "", help: "Run one command after another from standard input, for a program. The project, its VM and the model's own program stay open between them.",
        options: "idle", more: serve::HOW, gives: "requests", act: serve::serve },
    Cmd { name: "keep", args: "[PROJECT]", help: "Keep a project open in the background, so that every command on it goes on at once in the same VM.",
        options: "project idle foreground", more: keep::HOW, gives: "project project_name execution pid idle_seconds already log", act: keep::keep },
    Cmd { name: "shell", args: "[COMMAND]...", help: "Run a command where a project's commands run, without a model. What it writes comes as it is written.", options: "project file timeout execution workdir tools allow-network",
        more: "Bash runs it in /data/project, where the project's files are. The VM starts for it and shuts down after it. It is a small\nAlpine Linux with Bash, Python 3, Git and the usual tools of a shell.\n  baryframe-cli shell ls -la\n  baryframe-cli shell \"python3 -m unittest && git status --short\" --timeout 20m\nFrom the first word of the command on, everything belongs to it, so options of this program go before it. Only after a\nwhole command between quotes may they follow. In quotes, or from a --file, it can be any Bash script.\nWithout a command, standard input is the script. With one, standard input goes to the command. At a console without\neither, a Bash session opens in the VM. It ends with exit.\nA command that ends with another exit code than 0 has failed, and this program then ends with 1.\nWith --json, its output is in the result as text, up to 1 MiB of each kind. file get brings a file out byte for byte.\nA project that works in a folder of this computer has no VM. Windows PowerShell 5.1 runs the command there, held to the\nfolder as a model's commands are, without standard input:\n  baryframe-cli shell -x local -C D:\\site npm test",
        gives: "project project_name execution exit_code stdout stderr cut seconds vm_clean confined?", act: vm::shell },
    Cmd { name: "project list", args: "", help: "List the projects.", options: "all", more: "", gives: "projects", act: manage::projects },
    Cmd { name: "project create", args: "NAME", help: "Make a project with a private VM disk of its own. The first one is also selected.", options: "execution workdir tools", more: "With --execution local --workdir DIR, its commands run in that folder of this computer instead, and nothing is copied.", gives: "project project_name execution selected", act: manage::project_create },
    Cmd { name: "project import", args: "DIR [NAME]", help: "Copy a folder into a new project, which takes its name unless another is given. The folder stays as it is.", options: "",
        more: "Left out are .git, folders of installed packages and build output, files that hold secrets, and links, as in the window.\nWhat was left out is named afterwards, and with --json each has its reason: filtered, link, hardlink, protected, special\nor unreadable. At most 1 GiB or 80,000 files are copied.",
        gives: "project project_name execution selected source files bytes left_out left_out_count", act: bring::project_import },
    Cmd { name: "project export", args: "FILE", help: "Save a project's files as a ZIP archive and check each of them in it.", options: "project",
        more: "FILE.sha256 is written beside it with the SHA-256 of the archive. Neither ever replaces a file that is there.\nThe archive holds what is in /data/project, without links and without names that Windows cannot have. Of the sessions\nand the evidence it holds only the SHA-256.",
        gives: "project project_name execution zip zip_sha256 checksum_file manifest_sha256 files bytes vm_clean", act: bring::project_export },
    Cmd { name: "project verify", args: "FILE", help: "Check an exported archive: every file in it, and the checksum file beside it. No VM and no project is needed.", options: "", more: "",
        gives: "project project_name created zip zip_sha256 checksum_file files bytes", act: bring::project_verify },
    Cmd { name: "project select", args: "PROJECT", help: "Use a project whenever none is named.", options: "", more: "", gives: "project project_name execution selected", act: manage::project_select },
    Cmd { name: "project status", args: "[PROJECT]", help: "Show what a project holds, what its VM can reach, and who is using it.", options: "", more: WHERE,
        gives: "project project_name execution selected archived sessions session updated vm_disk disk_bytes network evidence timers timers_paused next_timer path evidence_error?", act: life::project_status },
    Cmd { name: "project rename", args: "PROJECT NAME", help: "Give a project another name. Its ID stays.", options: "", more: "", gives: "project project_name execution previous_name", act: life::project_rename },
    Cmd { name: "project archive", args: "PROJECT", help: "Put a project out of the way. Everything in it stays, and its timers are paused.", options: "", more: "", gives: "project project_name execution archived timers_paused", act: life::project_archive },
    Cmd { name: "project restore", args: "PROJECT", help: "Take a project out of the archive.", options: "", more: "Its timers stay paused until baryframe-cli timer resume wakes them.", gives: "project project_name execution archived timers_paused", act: life::project_restore },
    Cmd { name: "project trash", args: "PROJECT", help: "Move a project to the trash, with its sessions, its VM's disk and its evidence.", options: "confirm", more: "baryframe-cli trash restore brings it back until trash purge deletes it.",
        gives: "project project_name execution sessions vm_disk evidence disk_bytes deleted_at timers_paused", act: life::project_trash },
    Cmd { name: "trash list", args: "", help: "List the projects in the trash.", options: "", more: "", gives: "trash", act: life::trash_list },
    Cmd { name: "trash restore", args: "PROJECT", help: "Bring a project back from the trash.", options: "", more: "", gives: "project project_name execution archived timers_paused", act: life::trash_restore },
    Cmd { name: "trash purge", args: "PROJECT", help: "Delete a project in the trash for good. Nothing brings it back.", options: "confirm", more: "", gives: "project project_name execution deleted_at sessions vm_disk evidence disk_bytes", act: life::trash_purge },
    Cmd { name: "file list", args: "[PATH]", help: "List the files of a project, or those in one folder of it.", options: "project recursive timeout",
        more: "Paths begin in the project's folder, /data/project: src/main.rs. The VM is started to look, and shut down after it.\nAt most 10,000 entries are listed.", gives: "project project_name execution path entries cut", act: files::list },
    Cmd { name: "file get", args: "PATH [DEST]", help: "Copy a file or a folder out of a project.", options: "project replace timeout",
        more: "It keeps its name and goes into the current folder, unless DEST says otherwise. A DEST that ends in a slash is a folder to\nput it into, and so is one that is there already, for a file. Any other DEST is its new name.\n  baryframe-cli file get report.pdf\n  baryframe-cli file get src D:\\copies\\\nLinks, and names that Windows cannot have, are left out of a folder and named afterwards. At most 1 GiB or 80,000 files.",
        gives: "project project_name execution path saved kind files bytes left_out left_out_count vm_clean", act: files::get },
    Cmd { name: "file put", args: "SOURCE [DEST]", help: "Copy a file or a folder into a project.", options: "project replace timeout",
        more: "It keeps its name and goes into the project's folder, unless DEST says otherwise, as with file get.\n  baryframe-cli file put notes.txt docs/\n  baryframe-cli file put D:\\site site\nWhat can hold keys, going by its name, is never copied, and neither are links. Of a folder, .git, installed packages and\nbuild output are left out too, as by project import. The result names all that was left out.\nWith --replace, a folder goes into the one that is there: files of the same name are replaced, the others stay.",
        gives: "project project_name execution source path kind files bytes replaced left_out left_out_count vm_clean", act: files::put },
    Cmd { name: "evidence list", args: "", help: "List a project's evidence: folders that its VM can read and never change.", options: "project", more: WHERE, gives: "project project_name execution evidence", act: bring::evidence_list },
    Cmd { name: "evidence add", args: "NAME DIR", help: "Copy a folder into a read-only disk image of its own. The project's VM has it in /evidence/NAME/files.", options: "project",
        more: "NAME is up to 16 lowercase letters, digits, dashes or underscores. A project holds up to 8 sets, each of up to 1 GiB or\n80,000 files. Every session of the project is told of the set at its next turn. The folder stays as it is.",
        gives: "project project_name execution name path files folders bytes image_bytes manifest_sha256 image_sha256 source created left_out left_out_count", act: bring::evidence_add },
    Cmd { name: "evidence remove", args: "NAME", help: "Delete an evidence set from a project. The folder it came from is not touched.", options: "project confirm", more: "", gives: "project project_name execution name source", act: bring::evidence_remove },
    Cmd { name: "evidence verify", args: "NAME", help: "Check that an evidence set is as it was sealed: its image, its manifest, and in the VM every file.", options: "project no-vm", more: "",
        gives: "project project_name execution name path files folders bytes image_bytes manifest_sha256 image_sha256 source created checked_in_vm", act: bring::evidence_verify },
    Cmd { name: "session list", args: "", help: "List a project's sessions, newest first.", options: "project", more: WHERE, gives: "project project_name execution sessions", act: manage::sessions },
    Cmd { name: "session status", args: "[SESSION]", help: "Show a session's model, use, context and native conversation. The newest one, unless another is named.", options: "project",
        more: "The model is the one its next turn would take.\nThe project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.",
        gives: "project project_name execution session name title model provider label billing last_turn last_error updated turns tools_run handoffs session_usage context native_thread path", act: manage::session_status },
    Cmd { name: "session new", args: "", help: "Make a session without giving it a prompt yet. Nothing is sent.", options: "project create execution workdir tools model effort subscription name", more: "It keeps the model and the effort given here, whatever is chosen later.",
        gives: "project project_name execution session model provider label billing effort name path", act: life::session_new },
    Cmd { name: "session rename", args: "SESSION NAME", help: "Give a session a name of one word, which stands for its ID from then on.", options: "project", more: "Its model and the other sessions of the project know it by this name too.", gives: "project project_name execution session name previous_name", act: life::session_rename },
    Cmd { name: "session show", args: "[SESSION]", help: "Show what was said and done in a session, as Markdown. The newest one, unless another is named.", options: "project last verbose", more: WHERE,
        gives: "project project_name execution session name turns_in_all turns", act: life::session_show },
    Cmd { name: "session compact", args: "[SESSION]", help: "Replace a session's context with a summary of it, which its model writes now.", options: "project model effort subscription timeout file",
        more: "This is one more request to the model. With --file, the summary is yours, and nothing is sent.\nThe next turn goes on from the summary. The whole transcript stays in the session. A long session does this by itself when it needs to.",
        gives: "project project_name execution session model? provider? label? billing? effort? source text usage context_before context_after", act: life::session_compact },
    Cmd { name: "timer list", args: "", help: "List a project's timers: prompts that a session is given later, with nobody there.", options: "project all", more: "Timers run while the Baryframe window is open, or with baryframe-cli timer run.",
        gives: "project? project_name? execution? timers wake_timers? runs_left? runs_a_day", act: timers::list },
    Cmd { name: "timer add", args: "WHEN... [PROMPT]", help: "Give a session a prompt later, once or again and again.", options: "project session continue model effort subscription file",
        more: "WHEN is a time from now, a time of day, a date with a time, or a rhythm:\n  baryframe-cli timer add 30m \"Look whether the build is done.\" --continue\n  baryframe-cli timer add 2026-12-31 09:00 \"Write the yearly summary.\"\n  baryframe-cli timer add every 2h --file check.txt\n  baryframe-cli timer add daily 09:00 \"Summarize what changed.\"\nIt is for a new session, unless one is named or continued. The timer keeps the model it is set for.",
        gives: "project project_name execution session new_session model provider label billing effort timer due every_seconds daily paused prompt set_by last failed_in_a_row", act: timers::add },
    Cmd { name: "timer remove", args: "TIMER", help: "Remove a timer by its number, or all of a project.", options: "project", more: "", gives: "project project_name execution timers", act: timers::remove },
    Cmd { name: "timer pause", args: "TIMER", help: "Keep a timer from running until it is resumed. all pauses every one of the project.", options: "project", more: "", gives: "project project_name execution timers", act: timers::pause },
    Cmd { name: "timer resume", args: "TIMER", help: "Let a paused timer run again. all resumes every one of the project.", options: "project model", more: "It stays on the model it was set for, unless --model moves it to another one. One whose time has passed is due at once.", gives: "project project_name execution timers", act: timers::resume },
    Cmd { name: "timer run", args: "", help: "Run the timers that are due, one after the other, each on the model it was set for.", options: "project watch timeout max-steps subscription deltas verbose",
        more: "Those of every open project, unless one is named. While the window is open, it runs them itself.\nA timer that cannot start, because its model or its key is gone, is paused. It never moves to another model.\nTo run them without the window, let the Windows Task Scheduler start this every few minutes, or use --watch.", gives: "ran waiting next", act: timers::run },
    Cmd { name: "model list", args: "[TEXT]", help: "List the models that can be chosen, and how each is paid for. Nothing is asked of any provider.", options: "all subscription",
        more: "TEXT keeps the list to the models that have it in their name or their billing: opus, codex/ or metered.\nA model is \"listed\" when its provider's list had it, and \"answered\" when a turn with it was completed from here.", gives: "models", act: manage::models },
    Cmd { name: "model select", args: "MODEL", help: "Use a model whenever none is named, here and in the window.", options: "", more: "", gives: "model provider label billing selected", act: manage::model_select },
    Cmd { name: "model refresh", args: "[PROVIDER]", help: "Ask the providers that are set up for their lists of models. No model is given a prompt.", options: "",
        more: "Each is asked with the key or the sign-in that is saved for it. One that fails keeps the list it had.\nNamed, zen is also asked without a key, for the free models of OpenCode.", gives: "refreshed failed", act: setup::model_refresh },
    Cmd { name: "provider list", args: "", help: "List the providers and your own connections, and what each still needs. None of them is asked.", options: "", more: "", gives: "providers", act: setup::providers },
    Cmd { name: "provider set", args: "PROVIDER", help: "Save the key of a provider, or a connection of your own. Nothing is sent to it.", options: "url format model-id region aws-profile no-key",
        more: "The key is asked for at a console and not shown. A program writes it to standard input:\n  Get-Content key.txt | baryframe-cli provider set anthropic\nIt never goes on the command line. It is sealed to this Windows account, as the window does it.\nA new name with --url makes a connection of your own.",
        gives: "provider name billing set_up missing key_saved program base_url format auth profile region models", act: setup::provider_set },
    Cmd { name: "provider remove", args: "PROVIDER", help: "Delete the saved key of a provider, or a connection of your own with its key.", options: "", more: "", gives: "provider name selected_model", act: setup::provider_remove },
    Cmd { name: "provider login", args: "PROVIDER", help: "Open the sign-in of claude, codex or aws.", options: "aws-profile", more: "claude and codex open a window of their own, and this does not wait for it. aws opens the browser and waits.", gives: "provider name signed_in", act: setup::provider_login },
    Cmd { name: "config list", args: "[TEXT]", help: "List the settings, which are the same ones as in the window.", options: "project", more: "TEXT keeps the list to the settings that have it in their name or their explanation.\nThose of a project are shown for --project, or for the project used when none is named.", gives: "settings project? project_name? execution?", act: setup::config_list },
    Cmd { name: "config get", args: "KEY", help: "Show a setting and explain it. With --quiet, show only its value.", options: "project", more: "", gives: "key value default from scope help choices? min? max? max_chars? window_only? project? project_name? execution?", act: setup::config_get },
    Cmd { name: "config set", args: "KEY VALUE", help: "Change a setting, here and in the window.", options: "project", more: "A dash as the value reads it from standard input, which suits instructions:\n  Get-Content rules.txt | baryframe-cli config set instructions -\nWith --project, max_steps, shell_timeout, shell_mode, effort and max_output are set for that project only.",
        gives: "key value previous from scope cautions project? project_name? execution?", act: setup::config_set },
    Cmd { name: "config reset", args: "KEY", help: "Put a setting back to its default.", options: "project", more: "With --project, the project gives up its own value and goes by the one for all projects.", gives: "key value previous from scope cautions project? project_name? execution?", act: setup::config_reset },
    Cmd { name: "doctor", args: "", help: "Check what a turn and its VM need on this computer. No model is asked and no VM is started.", options: "model", more: "It asks Claude Code whether it is signed in. Everything else is looked up here.\nIt ends with not_ready if a turn or a VM could not start.",
        gives: "turn_ready vm_ready checks", act: setup::doctor },
    Cmd { name: "status", args: "", help: "Show what is running now, and the project and model used when none is named.", options: "", more: "", gives: "home data window_open selected_project selected_model runs", act: manage::status },
    Cmd { name: "command", args: "LINE...", help: "Give the window's console a line, for what no other command here covers.", options: "project session confirm", more: line::LINES, gives: "project project_name execution session line text github?", act: line::command },
    Cmd { name: "stop", args: "[PROJECT]", help: "Stop the run that is using a project, as Ctrl-C does in its own console.", options: "project", more: "Without a project it stops the only run there is. It waits up to a minute for the end of it, or as long as --wait says.\nA project that serve or keep holds open stays open when a run in it was stopped. Without a run, this lets it go.",
        gives: "was_running kept? idle? vm? target_run? project? project_name? execution? session? model? pid? started? turn_started?", act: manage::stop },
    Cmd { name: "completion", args: "[WORD]...", help: "Make Tab complete the words of this program in PowerShell: commands, options, projects, sessions, models and settings.", options: "",
        more: "Without words it writes the script that does it. This starts it in the window where it is typed:\n  baryframe-cli completion | Out-String | Invoke-Expression\nThe same line in the file that $PROFILE names does it for every window, where the execution policy lets PowerShell read that file.\nWith words, it shows what can stand at the end of a line that begins with them. The last word is the one that is being typed:\n  baryframe-cli completion -- run --model son",
        gives: "script? offers? paths?", act: complete::completion },
    Cmd { name: "version", args: "", help: "Show the version of this program and of its JSON output.", options: "", more: "", gives: "version schema", act: manage::version },
    Cmd { name: "help", args: "[COMMAND] [VERB]", help: "Explain a command, or list them all. With --json it describes every command, option, event and exit code.", options: "", more: "",
        gives: "version schema options everywhere commands exits? events? result?", act: manage::help },
];

/// One command line, from its words to the exit code.
pub fn go(argv: &[String], out: Out, run: &str, world: impl FnOnce(&Parsed) -> Result<World, No>) -> i32 {
    let feed = Rc::new(RefCell::new(Feed::new(out, false, false)));
    let mut name = "";
    let ended = act(argv, &feed, run, &mut name, world);
    finish(&feed, run, name, ended)
}
fn act(argv: &[String], feed: &Rc<RefCell<Feed>>, run: &str, name: &mut &'static str, world: impl FnOnce(&Parsed) -> Result<World, No>) -> Result<Answer, No> {
    let parsed = args::parse(argv);
    // A prompt and a script may be about anything. Everywhere else a key has no place on the command line.
    if !matches!(&parsed, Ok((Some(c), _)) if ["run", "chat", "shell", "timer add"].contains(&c.name)) && argv.iter().any(|a| has_key(a)) {
        return Err(No::usage("There is a key on the command line, where other programs and the history of the shell can see it. Nothing was done.")
            .hint("baryframe-cli provider set PROVIDER asks for a key, or reads it from standard input. Replace this one if others could have seen it."))
    }
    let (cmd, mut p) = parsed?;
    if p.has("version") { *name = "version"; return Ok(manage::about()) }
    let Some(cmd) = cmd else { *name = "help"; return manage::explain(&p.words) };
    *name = cmd.name;
    // serve answers a program without being told to, and so does every command within it.
    if feed.borrow().out.json { p = p.with("json", "") }
    let world = world(&p)?;
    let (hand, halt, ask) = (world.hand.clone(), world.halt.clone(), world.ask.clone());
    let ended = perform(cmd, p, feed, run, world);
    // It may have gone on in the program that keeps its project open.
    match hand.as_ref().and_then(|h| Some((h, h.open.take()?))) { Some((h, line)) => keep::follow(h, line, &halt, ask.as_ref(), feed), None => ended }
}
/// One command, whose line is understood.
fn perform(cmd: &Cmd, p: Parsed, feed: &Rc<RefCell<Feed>>, run: &str, world: World) -> Result<Answer, No> {
    { let mut f = feed.borrow_mut(); f.deltas = p.has("deltas"); f.verbose = p.has("verbose"); f.out.quiet |= p.has("quiet"); }
    let ctx = Ctx { world: Rc::new(world), feed: feed.clone(), command: cmd.name, run: run.into(), p };
    (cmd.act)(&ctx)
}
/// Whether a text holds a key. The engine knows most kinds. Added here are those of Gemini and the newer ones that begin with
/// "sk-", which have dashes in them. They are longer than any name that begins like one.
fn has_key(t: &str) -> bool {
    let long = |at: usize| t[at..].bytes().take_while(|c| c.is_ascii_alphanumeric() || b"-_".contains(c)).count();
    store::secret_val(t) || [("AIza", 30), ("sk-", 32)].iter().any(|(p, least)| t.match_indices(p).any(|(i, _)| !t[..i].ends_with(|c: char| c.is_ascii_alphanumeric()) && long(i + p.len()) >= *least))
}
/// A message without the keys that a command line put into it.
fn without_keys(t: &str) -> String { t.split_inclusive(char::is_whitespace).map(|w| if has_key(w) { format!("(a key){}", &w[w.trim_end().len()..]) } else { w.to_string() }).collect() }
/// The last thing written: the result line, or the answer and what went wrong.
fn finish(feed: &Rc<RefCell<Feed>>, run: &str, command: &str, ended: Result<Answer, No>) -> i32 {
    let (status, data, (text, look), error, hint) = match ended {
        Ok(a) => ("completed", a.data, (a.text, a.look), String::new(), String::new()),
        Err(n) => (n.status, n.data, Default::default(), without_keys(&n.error), without_keys(&n.hint)),
    };
    let out = &mut feed.borrow_mut().out;
    let code = out.handed.unwrap_or(exit_code(status));
    if out.handed.is_some() {}
    else if out.json {
        let mut v = json!({"ok": code == 0, "status": status, "exit": code, "command": command, "run": run});
        if let (Some(v), V::Object(data)) = (v.as_object_mut(), data) { v.extend(data) }
        if !error.is_empty() { v["error"] = json!(error) }
        if !hint.is_empty() { v["hint"] = json!(hint) }
        out.event("result", v);
    } else {
        out.answer(&text, look);
        out.tell(&error, Look::Bad);
        out.tell(&hint, Look::Dim);
    }
    // An answer that nobody could read was not given.
    if out.unread() && code == 0 { exit_code("failed") } else { code }
}

/// The program. Returns its exit code.
pub fn main() -> i32 {
    #[cfg(windows)]
    system::complete_variables();
    let argv: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let _ = crate::provider::NATIVE.set(crate::claude_native::native_factory);
    let (json, run, halt) = (args::wants_json(&argv), crate::token_hex(6), Halt::default());
    let color = console::prepare(&halt, json, &run) && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    let (main, side) = (io::stdout().is_terminal(), io::stderr().is_terminal());
    let mut out = Out::new(json, false, (Box::new(io::stdout()), main), (Box::new(io::stderr()), side), color);
    out.wide = Box::new(console::wide);
    let code = go(&argv, out, &run, |p| Ok(World::real(p, halt.clone())?.with_hand(&argv)));
    console::restore();
    code
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use super::out::tests::Tap;
    use std::{fs, path::Path};

    pub struct TestSeal;
    impl Seal for TestSeal {
        fn protect(&self, b: &[u8]) -> io::Result<Vec<u8>> { Ok(b.iter().map(|x| x ^ 0x5a).collect()) }
        fn unprotect(&self, b: &[u8]) -> io::Result<Vec<u8>> { self.protect(b) }
    }
    /// The key a rig has saved. No output may ever hold it.
    pub const KEY: &str = "fixture-key-that-must-not-show";
    /// A Baryframe folder of its own, and the program run in it.
    pub struct Rig { pub home: PathBuf, pub halt: Halt, pub vars: HashMap<String, String>, pub endpoint: Option<(bool, String, u16)>, pub live: bool,
        /// What a person at the console types, one line for each question. None: nobody is there.
        pub says: Option<Vec<String>>,
        /// What holds commands to a folder of this computer. The usual one says that this needs Windows.
        pub cages: Arc<dyn local::Cages>,
        /// Whoever read standard output has gone.
        pub unread: Arc<std::sync::atomic::AtomicBool> }
    impl Drop for Rig { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.home); } }
    /// What one command line did.
    pub struct Done { pub code: i32, pub out: String, pub err: String }
    impl Done {
        pub fn lines(&self) -> Vec<V> { self.out.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect() }
        /// The result line, which must be the last one and the only one.
        pub fn result(&self) -> V {
            let all = self.lines();
            assert_eq!(all.iter().filter(|e| e["type"] == "result").count(), 1, "{}", self.out);
            let last = all.last().unwrap().clone();
            assert_eq!((&last["type"], last["exit"].as_i64()), (&json!("result"), Some(self.code as i64)), "{last}");
            last
        }
        pub fn kinds(&self) -> Vec<String> { self.lines().iter().map(|e| crate::s(&e["type"]).to_string()).collect() }
    }
    impl Rig {
        pub fn new() -> Rig {
            let home = std::env::temp_dir().join(format!("bf-cli-{}", crate::token_hex(9)));
            fs::create_dir(&home).unwrap();
            Rig { home, halt: Halt::default(), vars: HashMap::new(), endpoint: None, live: false, says: None, cages: Arc::new(local::Nowhere), unread: Default::default() }
        }
        pub fn data(&self) -> PathBuf { self.home.join("data") }
        pub fn world(&self, input: &str) -> World {
            let ask = self.says.clone().map(|all| { let all = std::sync::Mutex::new(all.into_iter()); Arc::new(move |_: &str, _: How| all.lock().unwrap().next().ok_or_else(|| io::Error::other("Nobody answers."))) as Ask });
            World { home: self.home.clone(), data: self.data(), seal: Arc::new(TestSeal), paths: Paths { ssh: self.home.join("ssh"), runtime: self.home.join("runtime") },
                endpoint: self.endpoint.clone(), vars: self.vars.clone(), input: RefCell::new(Some(Box::new(io::Cursor::new(input.as_bytes().to_vec())))), typed: false, ask, cages: self.cages.clone(), halt: self.halt.clone(), keep: None, hand: None, chat: false, installed: false }
        }
        pub fn go(&self, line: &[&str]) -> Done { self.go_with(line, "") }
        pub fn go_with(&self, line: &[&str], input: &str) -> Done { self.go_in(line, self.world(input)) }
        pub fn go_in(&self, line: &[&str], world: World) -> Done {
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            let json = args::wants_json(&argv);
            let (main, side) = (Tap { gone: self.unread.clone(), ..Tap::default() }, Tap::default());
            let out = Out::new(json, false, (Box::new(main.clone()), self.live), (Box::new(side.clone()), self.live), true);
            let code = super::go(&argv, out, &crate::token_hex(6), |_| Ok(world.with_hand(&argv)));
            let done = Done { code, out: main.read(), err: side.read() };
            assert!(!done.out.contains(KEY) && !done.err.contains(KEY), "{line:?} shows the key");
            if json { keeps_to_its_word(&done) }
            done
        }
        pub fn json(&self, line: &[&str]) -> Done { let mut all = line.to_vec(); all.push("--json"); self.go(&all) }
        pub fn settings(&self) -> V { crate::profile::settings(&self.data()).unwrap() }
        pub fn configure(&self, v: V) { fs::create_dir_all(self.data()).unwrap(); fs::write(self.data().join("settings.json"), v.to_string()).unwrap() }
    }
    /// Every line that any test sees has the fields that `help --json` promises for it, and no other.
    fn keeps_to_its_word(done: &Done) {
        for e in done.lines() {
            let kind = crate::s(&e["type"]);
            let (_, _, fields) = feed::EVENTS.iter().find(|x| x.0 == kind).unwrap_or_else(|| panic!("no such event: {e}"));
            let own = COMMANDS.iter().find(|c| kind == "result" && e["command"] == c.name).map_or("", |c| c.gives);
            let all: Vec<&str> = fields.split_whitespace().chain(own.split_whitespace()).collect();
            for (k, _) in e.as_object().unwrap() { assert!(["type", "at", "request"].contains(&k.as_str()) || all.iter().any(|f| f.trim_end_matches('?') == k), "{kind} does not promise {k}: {e}") }
            // What a command gives is there when it did what it was asked for.
            let due = if kind == "result" && e["ok"] != true { fields.split_whitespace().collect() } else { all };
            for f in due.iter().filter(|f| !f.ends_with('?')) { assert!(e.get(*f).is_some(), "{kind} promises {f}: {e}") }
        }
    }
    pub fn files(folder: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(folder).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        all.sort();
        all
    }

    /// Every way to end has one exit code, and a result always comes last, also for a line that is not understood.
    #[test]
    fn every_command_ends_with_one_result_and_its_exit_code() {
        for (i, (name, code, what)) in ENDS.iter().enumerate() {
            assert!(ENDS[..i].iter().all(|e| e.0 != *name && e.1 != *code) && what.ends_with('.'), "{name}");
        }
        let rig = Rig::new();
        for (line, code, status) in [(vec!["nonsense"], 2, "usage"), (vec!["run"], 2, "usage"), (vec!["project", "select", "none"], 2, "usage"),
            (vec!["version"], 0, "completed"), (vec!["--version"], 0, "completed"), (vec!["help"], 0, "completed"), (vec!["run", "--help"], 0, "completed"), (vec![], 0, "completed")] {
            let done = rig.json(&line);
            let r = done.result();
            assert_eq!((done.code, crate::s(&r["status"]), r["ok"] == json!(code == 0)), (code, status, true), "{line:?}: {r}");
            assert_eq!(r.get("error").is_some(), code != 0, "{line:?}: {r}");
            assert!(done.err.is_empty(), "{line:?}: {}", done.err);
            // The same for a person: the answer on one side, what went wrong on the other.
            let done = rig.go(&line);
            assert_eq!((done.code, done.out.is_empty(), done.err.is_empty()), (code, code != 0, code == 0), "{line:?}: {} / {}", done.out, done.err);
        }
        assert!(!rig.data().exists(), "nothing was asked for that needs a data folder");
    }
    #[test]
    fn help_describes_everything_a_program_needs() {
        let rig = Rig::new();
        let r = rig.json(&["help"]).result();
        assert_eq!((r["schema"].as_u64(), r["commands"].as_array().unwrap().len(), r["options"].as_array().unwrap().len()), (Some(SCHEMA as u64), COMMANDS.len(), OPTIONS.len()));
        assert_eq!(r["exits"].as_array().unwrap().len(), ENDS.len());
        let text = rig.go(&["help"]).out;
        for c in COMMANDS { assert!(text.contains(c.name), "{} is not listed", c.name) }
        for c in COMMANDS {
            let words: Vec<&str> = std::iter::once("help").chain(c.name.split(' ')).collect();
            assert!(rig.go(&words).out.starts_with(&format!("Usage: baryframe-cli {}", c.name)), "{}", c.name);
        }
        assert!(rig.go(&["help", "rnu"]).err.contains("Did you mean run?"));
        for line in [vec!["help", "project"], vec!["project", "--help"]] {
            let out = rig.go(&line).out;
            assert!(out.contains("project create NAME") && !out.contains("session list"), "{out}");
        }
        // A prompt, or anything else after a command, does not stand in the way of its help.
        assert!(rig.go(&["run", "fix it", "--help"]).out.starts_with("Usage: baryframe-cli run"));
        assert_eq!(rig.json(&["help", "run"]).result()["commands"].as_array().unwrap().len(), 1);
        // Every promise is written the same way.
        for fields in feed::EVENTS.iter().map(|e| e.2).chain(COMMANDS.iter().map(|c| c.gives)) {
            assert!(fields.split_whitespace().all(|f| f.trim_end_matches('?').bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')), "{fields}");
        }
    }
}
