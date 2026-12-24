//! What the tests run against in place of a provider and a VM. The model does what the prompt says, so that a test reads as
//! what happens in it: each paragraph of the prompt is one reply, and a line in it that begins with "$ " is a command. The VM
//! is made of Bash scripts in place of ssh and QEMU, and the engine starts and reaches it as it does the real one.
#[cfg(unix)]
use super::local::{Cage, Cages, Call, Room, Running};
use super::tests::{Rig, TestSeal, KEY};
use crate::{arr, codex_native::{self, Wire}, profile, provider, s, Fail, Stop, V};
use serde_json::json;
use std::{cell::RefCell, collections::VecDeque, io::{BufRead, BufReader, Read, Write}, net::{TcpListener, TcpStream}, path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex}, thread, time::{Duration, Instant}};

/// Waits for something another thread or program does.
pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done() { assert!(Instant::now() < end, "{what} did not happen"); thread::sleep(Duration::from_millis(10)) }
}

// ---- what the model does ----
#[derive(Clone, Default, PartialEq)]
enum How { #[default] Whole,
    /// [cut]: the reply reaches the output limit. [pause]: the provider pauses the turn.
    Cut, Pause,
    /// [hang]: begins a reply and never ends it.
    Hang,
    /// [echo]: says the prompt back.
    Echo,
    /// [fail 400 Why.]: refuses the request.
    Fail(u16, String) }
#[derive(Clone, Default)]
struct Reply { text: String, calls: Vec<String>, how: How }
fn plan(prompt: &str) -> Vec<Reply> {
    prompt.split("\n\n").filter(|p| !p.trim().is_empty()).map(|p| {
        let (mut r, mut said) = (Reply::default(), vec![]);
        for l in p.lines() {
            let word = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')).unwrap_or("");
            if let Some(c) = l.strip_prefix("$ ") { r.calls.push(c.into()); continue }
            match word.split_once(' ').unwrap_or((word, "")) {
                ("cut", _) => r.how = How::Cut, ("pause", _) => r.how = How::Pause, ("hang", _) => r.how = How::Hang, ("echo", _) => r.how = How::Echo,
                ("fail", why) => { let (code, why) = why.split_once(' ').unwrap(); r.how = How::Fail(code.parse().unwrap(), why.into()) }
                // The first line of what a timer sends. It is about the prompt and no part of it.
                ("Scheduled", _) => {}
                _ => said.push(l),
            }
        }
        r.text = said.join("\n");
        r
    }).collect()
}
/// The reply after `n` others. "{}" in it stands for what the last command gave back.
fn reply(prompt: &str, n: usize, last: &str) -> Reply {
    let mut r = plan(prompt).get(n).cloned().unwrap_or(Reply { text: "The prompt asks for nothing more.".into(), ..Reply::default() });
    r.text = if r.how == How::Echo { prompt.into() } else { r.text.replace("{}", last) };
    r
}

// ---- a provider's API ----
pub struct Model { pub port: u16, seen: Arc<Mutex<Vec<V>>>, over: Arc<AtomicBool>,
    /// The models it lists for whoever has the key, and for everyone where OpenCode is asked. None: it has no list to give now.
    offers: Arc<Mutex<Option<Vec<String>>>> }
impl Drop for Model { fn drop(&mut self) { self.over.store(true, Ordering::SeqCst); let _ = TcpStream::connect(("127.0.0.1", self.port)); } }
impl Model {
    fn start() -> Model {
        let door = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let all = Model { port: door.local_addr().unwrap().port(), seen: Default::default(), over: Default::default(), offers: Default::default() };
        let (seen, over, offers) = (all.seen.clone(), all.over.clone(), all.offers.clone());
        thread::spawn(move || for caller in door.incoming() {
            if over.load(Ordering::SeqCst) { break }
            let (Ok(caller), seen, offers) = (caller, seen.clone(), offers.clone()) else { continue };
            thread::spawn(move || { let _ = serve(caller, &seen, &offers); });
        });
        all
    }
    pub fn offer(&self, ids: Option<&[&str]>) { *self.offers.lock().unwrap() = ids.map(|all| all.iter().map(|i| i.to_string()).collect()) }
    /// Every prompt so far, as it was sent. A question for the list of models is none.
    pub fn asked(&self) -> Vec<V> { self.seen.lock().unwrap().clone() }
    /// For a thread that acts once the model has been asked `n` times.
    pub fn watch(&self, n: usize) -> impl FnOnce() + Send { let seen = self.seen.clone(); move || until("the request", || seen.lock().unwrap().len() >= n) }
}
fn serve(caller: TcpStream, seen: &Mutex<Vec<V>>, offers: &Mutex<Option<Vec<String>>>) -> std::io::Result<()> {
    let mut to = caller.try_clone()?;
    let mut from = BufReader::new(caller);
    let (mut length, mut key, mut what) = (0, String::new(), String::new());
    from.read_line(&mut what)?;
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 { return Ok(()) }
        let Some((name, value)) = line.trim_end().split_once(": ") else { if line.trim().is_empty() { break } continue };
        match name.to_lowercase().as_str() { "content-length" => length = value.parse().unwrap(), "x-api-key" => key = value.into(), "authorization" => key = value.trim_start_matches("Bearer ").into(), _ => {} }
    }
    if what.starts_with("GET ") {
        let public = what.contains("/inference/");
        let one = |id: &String| if !public { json!({"id": id}) } else { let price = json!({"price": if id.starts_with("free") { 0 } else { 3 }}); json!({"id": id, "type": "chat", "recommended_api": "chat-completions", "cost": {"text": {"input": price, "output": price}}}) };
        let (code, list) = match &*offers.lock().unwrap() { _ if key != KEY && !public => (401, json!({})), None => (500, json!({})), Some(all) => (200, json!({"data": all.iter().map(one).collect::<Vec<_>>()})) };
        let text = list.to_string();
        return write!(to, "HTTP/1.1 {code} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let asked: V = serde_json::from_slice(&body).unwrap();
    let messages = arr(&asked["messages"]).to_vec();
    seen.lock().unwrap().push(asked);
    // The owner's last words, and how many replies they have had. The engine's own words are not the owner's.
    let first = |m: &V| s(&m["content"][0]["text"]).to_string();
    let at = messages.iter().rposition(|m| m["role"] == "user" && m["content"][0]["type"] == "text" && !["Continue", "[Notice]"].iter().any(|w| first(m).starts_with(w))).unwrap_or(0);
    let had = messages[at..].iter().filter(|m| m["role"] == "assistant").count();
    let last = messages.iter().rev().flat_map(|m| arr(&m["content"]).iter().rev()).find(|p| p["type"] == "tool_result").map(|p| s(&p["content"]).to_string()).unwrap_or_default();
    let before = messages.iter().flat_map(|m| arr(&m["content"])).filter(|p| p["type"] == "tool_use").count();
    let mut r = reply(&first(&messages[at]), had, &last);
    if key != KEY { r.how = How::Fail(401, "Wrong key.".into()) }
    if let How::Fail(code, why) = &r.how {
        let text = json!({"error": {"message": why}}).to_string();
        return write!(to, "HTTP/1.1 {code} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    }
    let mut events = vec![json!({"type": "message_start", "message": {"role": "assistant", "usage": {"input_tokens": 10, "output_tokens": 1, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 0}}})];
    let mut n = 0;
    let mut block = |start: V, pieces: Vec<V>| {
        events.push(json!({"type": "content_block_start", "index": n, "content_block": start}));
        for p in pieces { events.push(json!({"type": "content_block_delta", "index": n, "delta": p})) }
        events.push(json!({"type": "content_block_stop", "index": n}));
        n += 1;
    };
    if !r.text.is_empty() {
        let half = r.text.char_indices().nth(r.text.chars().count() / 2).map_or(0, |c| c.0);
        block(json!({"type": "text", "text": ""}), [&r.text[..half], &r.text[half..]].iter().map(|t| json!({"type": "text_delta", "text": t})).collect());
    }
    for (i, c) in r.calls.iter().enumerate() { block(json!({"type": "tool_use", "id": format!("call-{}", before + i + 1), "name": "shell", "input": {}}), vec![json!({"type": "input_json_delta", "partial_json": json!({"script": c}).to_string()})]) }
    let why = match r.how { How::Cut => "max_tokens", How::Pause => "pause_turn", _ if r.calls.is_empty() => "end_turn", _ => "tool_use" };
    events.extend([json!({"type": "message_delta", "delta": {"stop_reason": why}, "usage": {"output_tokens": 5}}), json!({"type": "message_stop"})]);
    if r.how == How::Hang { events.truncate(events.len() - 2) }
    let text: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    write!(to, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{}Connection: close\r\n\r\n{text}", if r.how == How::Hang { String::new() } else { format!("Content-Length: {}\r\n", text.len()) })?;
    to.flush()?;
    // Until the engine hangs up.
    if r.how == How::Hang { let _ = from.read(&mut [0]); }
    Ok(())
}

// ---- the signed-in client of a plan ----
/// Everything each client process was sent, by the program it was started as. A test has a program of its own.
static CLIENTS: Mutex<Vec<(PathBuf, Vec<V>)>> = Mutex::new(vec![]);
thread_local! { static PROGRAM: RefCell<PathBuf> = RefCell::default(); }
/// The signed-in client while a test uses it.
pub struct Codex(PathBuf);
impl Drop for Codex { fn drop(&mut self) { provider::OWN_NATIVE.with(|m| m.set(None)) } }
impl Codex {
    /// What every process so far was sent.
    pub fn sent(&self) -> Vec<Vec<V>> { CLIENTS.lock().unwrap().iter().filter(|c| c.0 == self.0).map(|c| c.1.clone()).collect() }
    /// The methods one process was asked for after its checks, and what each was asked with.
    pub fn calls(&self, process: usize) -> Vec<(String, V)> {
        self.sent()[process].iter().filter(|v| ["thread/", "turn/"].iter().any(|w| s(&v["method"]).starts_with(w))).map(|v| (s(&v["method"]).to_string(), v["params"].clone())).collect()
    }
}
fn maker(name: &str, stop: Stop, _: &V) -> Option<Result<Box<dyn provider::Native>, String>> {
    assert_eq!(name, "Codex");
    Some(Ok(codex_native::tests::scripted(PROGRAM.with(|p| p.borrow().clone()), stop, |exe, _| {
        let mut all = CLIENTS.lock().unwrap();
        all.push((exe.into(), vec![]));
        Ok(Box::new(Client { me: all.len() - 1, ..Client::default() }))
    })))
}
#[derive(Default)]
struct Client { me: usize, out: VecDeque<V>, thread: String, turn: String, prompt: String, said: usize, called: usize, last: String }
impl Client {
    fn say(&mut self, method: &str, mut more: V) { more["threadId"] = json!(self.thread); more["turnId"] = json!(self.turn); self.out.push_back(json!({"method": method, "params": more})) }
    /// Goes on with the turn as far as it can without an answer from the engine.
    fn go_on(&mut self) {
        let r = reply(&self.prompt, self.said, &self.last);
        if self.called == 0 && !r.text.is_empty() {
            self.say("item/agentMessage/delta", json!({"delta": r.text}));
            self.say("item/completed", json!({"item": {"type": "agentMessage", "text": r.text}}));
        }
        // A reply that has begun has been counted so far. One that has not is not known to have cost anything.
        if r.how == How::Hang && r.text.is_empty() { return }
        if self.called == 0 { self.say("thread/tokenUsage/updated", json!({"tokenUsage": {"modelContextWindow": 258400, "last": {"inputTokens": 110, "cachedInputTokens": 100, "outputTokens": 5}}})) }
        if r.how == How::Hang { return }
        if let Some(script) = r.calls.get(self.called) {
            self.called += 1;
            let id = 1000 * self.said + self.called;
            self.say("item/tool/call", json!({"tool": "shell", "callId": format!("{}-{id}", self.turn), "arguments": {"script": script}}));
            self.out.back_mut().unwrap()["id"] = json!(id);
        } else if self.called > 0 { (self.said, self.called) = (self.said + 1, 0); self.go_on() }
        else { self.out.push_back(json!({"method": "turn/completed", "params": {"threadId": self.thread, "turn": {"id": self.turn, "status": "completed", "error": null}}})) }
    }
}
impl Wire for Client {
    fn running(&mut self) -> bool { true }
    fn send(&mut self, v: V, _: Instant, _: &Stop) -> crate::Result<()> {
        let known: Vec<String> = { let mut all = CLIENTS.lock().unwrap(); all[self.me].1.push(v.clone()); let me = all[self.me].0.clone();
            all.iter().enumerate().filter(|(_, c)| c.0 == me && c.1.iter().any(|v| v["method"] == "thread/start")).map(|(i, _)| format!("thread-{i}")).collect() };
        let hello = codex_native::tests::handshake();
        let p = &v["params"];
        let answer = match s(&v["method"]) {
            "initialize" => hello[0]["result"].clone(), "experimentalFeature/list" => hello[1]["result"].clone(), "config/read" => hello[2]["result"].clone(),
            "skills/list" => hello[3]["result"].clone(), "account/read" => hello[4]["result"].clone(),
            "thread/resume" if !known.contains(&s(&p["threadId"]).to_string()) => {
                self.out.push_back(json!({"id": v["id"], "error": {"code": -32602, "message": format!("no rollout found for thread: {}", s(&p["threadId"]))}}));
                return Ok(())
            }
            "thread/start" | "thread/resume" => {
                self.thread = p["threadId"].as_str().map_or_else(|| format!("thread-{}", self.me), String::from);
                let mut open = hello[5]["result"].clone();
                open["model"] = p["model"].clone(); open["thread"]["id"] = json!(self.thread);
                open
            }
            "turn/start" => {
                // A thread that begins in the middle of a session is given all of it. The owner's last words are what to do.
                let told = s(&p["input"][0]["text"]);
                let past = told.split_once('\n').filter(|(head, _)| head.starts_with("The conversation so far, as JSON.")).and_then(|(_, all)| serde_json::from_str::<Vec<V>>(all).ok());
                let prompt = past.and_then(|all| all.last().map(|m| crate::words(&m["content"]))).unwrap_or(told.into());
                let prompt = prompt.split("\n\n").skip_while(|p| p.starts_with("[Notice]")).collect::<Vec<_>>().join("\n\n");
                (self.turn, self.prompt, self.said, self.called) = (format!("turn-{}-{}", self.me, v["id"]), prompt, 0, 0);
                self.out.push_back(json!({"id": v["id"], "result": {"turn": {"id": self.turn, "status": "inProgress", "error": null}}}));
                self.go_on();
                return Ok(())
            }
            "" => { self.last = s(&v["result"]["contentItems"][0]["text"]).into(); self.go_on(); return Ok(()) }
            _ => return Ok(()),
        };
        self.out.push_back(json!({"id": v["id"], "result": answer}));
        Ok(())
    }
    fn recv(&mut self, deadline: Instant, stop: &Stop) -> crate::Result<V> {
        loop {
            if stop.is_set() { return Err(Fail::Stopped) }
            if let Some(v) = self.out.pop_front() { return Ok(v) }
            if Instant::now() >= deadline { return Err(Fail::Timeout("The fixture has nothing to say.".into())) }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

// ---- a rig with these in it ----
pub fn metered() -> String { provider::label_for("Anthropic", provider::MODELS[0].1) }
impl Rig {
    /// A Baryframe folder with the project Alpha, a key, and a model that does what the prompt says.
    pub fn with_model() -> (Rig, Model) {
        let (mut rig, model) = (Rig::new(), Model::start());
        rig.endpoint = Some((false, "127.0.0.1".into(), model.port));
        rig.configure(json!({"selected": metered()}));
        profile::set_credential(&rig.data(), &TestSeal, "Anthropic", KEY, "").unwrap();
        assert_eq!(rig.go(&["project", "create", "Alpha"]).code, 0);
        (rig, model)
    }
    /// The same with the signed-in client of a plan, which keeps its own threads.
    pub fn with_plan() -> (Rig, Codex) {
        let rig = Rig::new();
        let program = rig.home.join("codex.exe");
        PROGRAM.with(|p| *p.borrow_mut() = program.clone());
        provider::OWN_NATIVE.with(|m| m.set(Some(maker)));
        rig.configure(json!({"selected": provider::label_for("Codex", "gpt-test"), "catalog": {"Codex": {"gpt-test": {"efforts": ["low", "high"]}}}}));
        assert_eq!(rig.go(&["project", "create", "Alpha"]).code, 0);
        (rig, Codex(program))
    }
    /// Its only project.
    pub fn project(&self) -> PathBuf { profile::projects(&self.data()).into_iter().next().unwrap() }
    /// The events of a session's ledger.
    pub fn ledger(&self, session: &str) -> Vec<V> {
        std::fs::read_to_string(self.project().join(format!("{session}.jsonl"))).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
    /// Programs in place of ssh and QEMU. A file in the VM's project folder is one in disk(). How often it was started: boots().
    #[cfg(unix)]
    pub fn vm(&self) {
        std::fs::create_dir_all(self.home.join("runtime").join("share")).unwrap();
        for name in ["vmlinuz-virt", "init.gz"] { std::fs::write(self.home.join("runtime").join(name), "").unwrap() }
        for (folder, name, body) in [("ssh", "ssh-keygen.exe", KEYGEN), ("ssh", "ssh.exe", SSH), ("runtime", "qemu-system-x86_64.exe", QEMU)] {
            std::fs::create_dir_all(self.home.join(folder)).unwrap();
            // Another program writes it. A file that this one had open for writing could not be started while any other test is
            // just starting a program.
            let mut sh = std::process::Command::new("/bin/sh").args(["-c", "cat > \"$0\" && chmod 755 \"$0\""]).arg(self.home.join(folder).join(name)).stdin(std::process::Stdio::piped()).spawn().unwrap();
            sh.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
            assert!(sh.wait().unwrap().success());
        }
    }
    /// Presses Ctrl-C while the next VM starts.
    #[cfg(unix)]
    pub fn stop_at_boot(&self) -> thread::JoinHandle<()> {
        let (halt, log, slow, before) = (self.halt.clone(), self.home.join("runtime").join("boots"), self.home.join("runtime").join("slow"), self.boots());
        std::fs::write(&slow, "").unwrap();
        thread::spawn(move || { until("the start", || std::fs::read_to_string(&log).is_ok_and(|t| t.lines().count() > before)); halt.ask(); let _ = std::fs::remove_file(slow); })
    }
    #[cfg(unix)]
    pub fn disk(&self) -> PathBuf { self.home.join("runtime").join("disks").join(self.project().file_name().unwrap()) }
    pub fn boots(&self) -> usize { count(&self.home, "boots") }
    /// How often a VM was shut down cleanly.
    #[cfg(unix)]
    pub fn ends(&self) -> usize { count(&self.home, "ends") }
}
/// How often the VMs of a rig did something that they write down.
pub fn count(home: &Path, what: &str) -> usize { std::fs::read_to_string(home.join("runtime").join(what)).map_or(0, |t| t.lines().count()) }
/// Whether a folder holds the disk of a VM that was started.
pub fn has_disk(project: &Path) -> bool { project.join("project.raw").exists() }

#[cfg(unix)]
const KEYGEN: &str = r#"#!/bin/bash
PATH=/usr/bin:/bin
while [ "$1" != -f ]; do shift; done
echo private > "$2"; echo 'ssh-ed25519 AAAAfixture fixture' > "$2.pub"
"#;
/// Its project disk is a folder of files that stays when it ends. Everything else is in the folder of its log. An evidence image
/// is a tar of what was unpacked in the VM that built it. The file runtime/spoil names one of its files that a VM finds changed.
/// With a file runtime/broken it does not start, and with runtime/slow it takes a second for that.
#[cfg(unix)]
const QEMU: &str = r#"#!/bin/bash
PATH=/usr/bin:/bin
here=$(dirname "$0"); image=; sets=()
if [ -e "$here/broken" ]; then echo "The accelerator is not there." >&2; exit 1; fi
for a; do case $a in
  file:*) log=${a#file:};;
  file=*,id=fh-project*) raw=${a#file=}; raw=${raw%%,*};;
  file=*,id=fh-evbuild*) image=${a#file=}; image=${image%%,*};;
  file=*,id=ev-*) sets+=("$a");;
esac; done
vm=$(dirname "$log"); mkdir -p "$vm/tmp"
if [ -n "$image" ]; then mkdir "$vm/build"; else
  disk=$here/disks/$(basename "$(dirname "$raw")"); mkdir -p "$disk"; printf %s "$disk" > "$vm/disk"
fi
for a in "${sets[@]}"; do
  name=${a##*,id=ev-}; name=${name%%,*}; a=${a#file=}; to=$vm/evidence/$name
  mkdir -p "$to"; tar -xf "${a%%,*}" -C "$to"; chmod -R u+w "$to"
  if [ -e "$here/spoil" ]; then echo spoiled > "$to/files/$(cat "$here/spoil")"; fi
done
echo "$*" >> "$here/boots"
if [ -e "$here/slow" ]; then sleep 1; fi
echo 'FREEHAND_HOST ssh-ed25519 AAAAhost' > "$log"
# It ends with the test program too, which a test that fails may leave without having stopped it.
while [ ! -e "$vm/stop" ] && [ -d "$vm" ] && kill -0 $PPID 2>/dev/null; do sleep 0.05; done
if [ -n "$image" ]; then tar -cf "$image" -C "$vm/build" .; chmod -R u+w "$vm/build"; echo FREEHAND_EVIDENCE_SEALED >> "$log"; fi
echo clean >> "$here/ends"; echo FREEHAND_STOPPED >> "$log"
"#;
/// What the engine sends is run here as the guest would, with /tmp, the project's folder and the evidence moved aside, and the
/// one option that BusyBox spells in another way. A tunnel out of the VM counts as open, but leads nowhere.
#[cfg(unix)]
const SSH: &str = r#"#!/bin/bash
PATH=/usr/bin:/bin
cmd=${!#}
while [ "$1" != -i ]; do shift; done
vm=$(dirname "$2")
case $cmd in
  'cat >/dev/null') exec cat >/dev/null;;
  'touch /tmp/freehand-stop') touch "$vm/stop"; exit 0;;
  'cd /data/project && test "$(id -u)" != 0'*) exit 0;;
  "bash -c 'exec 3<>/dev/tcp/127.0.0.1/"*) exit 0;;
esac
cmd=${cmd//\/tmp/$vm/tmp}
case $cmd in 'set -e; cd /build;'*) cmd=${cmd/\/build/$vm/build};; *) cmd=${cmd//\/data\/project/$(cat "$vm/disk")};; esac
cmd=${cmd//\/evidence\//$vm/evidence/}
cmd=${cmd//sha256sum -c -s/sha256sum -c --status}
exec /bin/sh -c "$cmd"
"#;

// ---- a folder of this computer ----
/// What runs commands in a folder of this computer, in place of Windows: Bash, with each command in a process group of its own. It holds
/// them to nothing. What it was asked for is counted.
#[cfg(unix)]
#[derive(Default)]
pub struct Yard {
    /// Why Windows could not hold commands to a folder here. Empty: it can.
    pub refuses: Mutex<String>,
    /// What is saved in the variables of Windows.
    pub saved: Mutex<Vec<(String, String)>>,
    /// The folders that were opened, each with whether the internet was open and whether commands were confined, and those that were released.
    pub opened: Mutex<Vec<(PathBuf, bool, bool)>>, pub released: Mutex<Vec<PathBuf>> }
#[cfg(unix)]
struct Pen { dir: PathBuf, work: PathBuf, ran: Vec<u32> }
#[cfg(unix)]
struct Beast(std::process::Child);
#[cfg(unix)]
fn slay(group: u32) { let _ = std::process::Command::new("kill").args(["-9", "--", &format!("-{group}")]).stderr(std::process::Stdio::null()).status(); }
#[cfg(unix)]
impl Cages for Yard {
    fn able(&self, _: Option<&Path>, confined: bool) -> Result<(), String> { let why = self.refuses.lock().unwrap(); if confined && !why.is_empty() { Err(why.clone()) } else { Ok(()) } }
    fn saved(&self) -> Vec<(String, String)> { self.saved.lock().unwrap().clone() }
    fn open(&self, room: &Room, _: &Stop, tell: &dyn Fn(&str)) -> crate::Result<Box<dyn Cage>> {
        tell("Making the folder ready");
        self.opened.lock().unwrap().push((room.dir.clone(), room.net, room.confined));
        Ok(Box::new(Pen { dir: room.dir.clone(), work: room.work(), ran: vec![] }))
    }
    fn release(&self, room: &Room) -> crate::Result<()> { self.released.lock().unwrap().push(room.dir.clone()); Ok(()) }
}
#[cfg(unix)]
impl Cage for Pen {
    fn start(&mut self, call: &Call) -> crate::Result<Box<dyn Running>> {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("bash");
        if call.strict { c.args(["-eu", "-o", "pipefail"]); }
        c.arg(call.script).current_dir(&self.dir).env("HOME", &self.work).env("TMPDIR", &self.work).stdin(std::process::Stdio::null()).stdout(call.out.try_clone()?).stderr(call.err.try_clone()?).process_group(0);
        let p = c.spawn()?;
        self.ran.push(p.id());
        Ok(Box::new(Beast(p)))
    }
}
/// With the cage goes what its commands left behind.
#[cfg(unix)]
impl Drop for Pen { fn drop(&mut self) { for p in &self.ran { slay(*p) } } }
#[cfg(unix)]
impl Running for Beast {
    fn wait(&mut self, ms: u32) -> Option<i32> { crate::guest::wait_for(&mut self.0, Duration::from_millis(ms as u64)).map(crate::guest::code) }
    fn end(&mut self) { slay(self.0.id()); let _ = self.0.wait(); }
}
impl Rig {
    /// Lets commands run in folders of this computer, and says what was asked of it.
    #[cfg(unix)]
    pub fn yard(&mut self) -> Arc<Yard> { let yard = Arc::new(Yard::default()); self.cages = yard.clone(); yard }
    /// A folder for commands.
    pub fn site(&self, name: &str) -> PathBuf { let dir = self.home.join(name); std::fs::create_dir_all(&dir).unwrap(); std::fs::write(dir.join("notes.txt"), "one\n").unwrap(); crate::resolve(&dir) }
    /// The projects that work in one.
    #[cfg(unix)]
    pub fn sites(&self) -> Vec<PathBuf> { profile::projects(&super::local::shelf(&self.data())) }
}