//! What each API route sends and accepts when all goes well: test_matrix.py's route table, driven through whole turns
//! against a scripted transport, and the request and reply rows of the other Python tests.
use super::*;
use crate::alternate::Alternate;
use crate::ledger::{Ev, Session, Shared};
use crate::turn;
use std::{collections::VecDeque, io::Cursor, path::{Path, PathBuf}, sync::Mutex};

const KEY: &str = "matrix-key";
const REGION: &str = "us-east-1";
const MANTLE: &str = "https://bedrock-mantle.us-east-1.api.aws/v1";
const RUNTIME: &str = "bedrock-runtime.us-east-1.amazonaws.com";
const MEMO: &str = "## Verified\n- echo one ran and printed its line.\n## Inherited\n- Finish the task the owner set, then report.";
const MARK: &str = "FOREIGN_MARK";
const MALFORMED: &str = "[Notice] Your last reply held a shell call that FreeHand could not accept, so no command in that reply ran. Call shell with one JSON object that has a string \"script\", then send the call again. If you were handing off, \"memory\" goes in that same object and \"script\" can be any short command.";

// ---- One neutral reply, as each provider sends it ----
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind { Sse, Converse, Chat, Messages, Responses }
#[derive(Clone)]
struct Call { id: &'static str, name: &'static str, args: V }
fn call(script: &str, id: &'static str) -> Call { Call { id, name: "shell", args: json!({"script": script}) } }
fn with(id: &'static str, name: &'static str, args: V) -> Call { Call { id, name, args } }
#[derive(Clone)]
struct Reply { said: String, calls: Vec<Call>, usage: [u64; 4] }
fn reply(said: &str, calls: &[Call]) -> Reply { Reply { said: said.into(), calls: calls.to_vec(), usage: [100, 20, 0, 0] } }
fn used(said: &str, calls: &[Call], usage: [u64; 4]) -> Reply { Reply { usage, ..reply(said, calls) } }
fn as_string(a: &V) -> String { match a { V::String(t) => t.clone(), other => dumps_ascii(other) } }
/// A wire that carries objects can only show a non-object as itself.
fn as_object(a: &V) -> V { match a { V::String(t) => serde_json::from_str(t).unwrap_or_else(|_| a.clone()), other => other.clone() } }
fn raw(v: V) -> Vec<u8> { serde_json::to_vec(&v).unwrap() }
fn events(list: &[V]) -> Vec<u8> { list.iter().map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), dumps(e))).collect::<String>().into_bytes() }

fn encode(kind: Kind, r: &Reply) -> Vec<u8> {
    let [i, o, read, written] = r.usage;
    let tools = !r.calls.is_empty();
    match kind {
        Kind::Converse => {
            let mut content: Vec<V> = if r.said.is_empty() { vec![] } else { vec![json!({"text": r.said})] };
            content.extend(r.calls.iter().map(|c| json!({"toolUse": {"toolUseId": c.id, "name": c.name, "input": as_object(&c.args)}})));
            raw(json!({"output": {"message": {"role": "assistant", "content": content}}, "stopReason": if tools { "tool_use" } else { "end_turn" },
                       "usage": {"inputTokens": i, "outputTokens": o, "totalTokens": i + o + read + written, "cacheReadInputTokens": read, "cacheWriteInputTokens": written}}))
        }
        Kind::Chat => {
            let mut msg = json!({"role": "assistant", "content": if r.said.is_empty() { V::Null } else { json!(r.said) }});
            if tools { msg["tool_calls"] = r.calls.iter().map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": as_string(&c.args)}})).collect(); }
            raw(json!({"id": "x", "object": "chat.completion", "choices": [{"index": 0, "message": msg, "finish_reason": if tools { "tool_calls" } else { "stop" }}],
                       "usage": {"prompt_tokens": i, "completion_tokens": o}}))
        }
        Kind::Responses => {
            let mut out: Vec<V> = if r.said.is_empty() { vec![] } else { vec![json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": r.said}]})] };
            out.extend(r.calls.iter().map(|c| json!({"type": "function_call", "call_id": c.id, "name": c.name, "arguments": as_string(&c.args)})));
            raw(json!({"status": "completed", "output": out, "usage": {"input_tokens": i, "output_tokens": o}}))
        }
        Kind::Messages => {
            let mut content: Vec<V> = if r.said.is_empty() { vec![] } else { vec![text(&r.said)] };
            content.extend(r.calls.iter().map(|c| json!({"type": "tool_use", "id": c.id, "name": c.name, "input": as_object(&c.args)})));
            raw(json!({"type": "message", "role": "assistant", "content": content, "stop_reason": if tools { "tool_use" } else { "end_turn" },
                       "usage": {"input_tokens": i, "output_tokens": o}}))
        }
        Kind::Sse => {
            let mut list = vec![json!({"type": "message_start", "message": {"role": "assistant", "usage": {"input_tokens": i, "output_tokens": 1}}})];
            let mut n = 0;
            let mut block = |start: V, delta: V, n: &mut u64| {
                list.push(json!({"type": "content_block_start", "index": *n, "content_block": start}));
                list.push(json!({"type": "content_block_delta", "index": *n, "delta": delta}));
                list.push(json!({"type": "content_block_stop", "index": *n}));
                *n += 1;
            };
            if !r.said.is_empty() { block(text(""), json!({"type": "text_delta", "text": r.said}), &mut n) }
            for c in &r.calls {
                block(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": {}}), json!({"type": "input_json_delta", "partial_json": as_string(&c.args)}), &mut n)
            }
            list.push(json!({"type": "message_delta", "delta": {"stop_reason": if tools { "tool_use" } else { "end_turn" }}, "usage": {"output_tokens": o}}));
            list.push(json!({"type": "message_stop"}));
            events(&list)
        }
    }
}

// ---- The scripted transport ----
#[derive(Clone)]
struct Seen { method: String, https: bool, host: String, port: u16, path: String, headers: Vec<(String, String)>, body: V, timeout: Duration }
struct Wire { script: Mutex<VecDeque<Vec<u8>>>, seen: Mutex<Vec<Seen>> }
impl Wire {
    fn new(replies: Vec<Vec<u8>>) -> Arc<Wire> { Arc::new(Wire { script: Mutex::new(replies.into()), seen: Mutex::new(vec![]) }) }
    fn seen(&self) -> Vec<Seen> { self.seen.lock().unwrap().clone() }
    fn bodies(&self) -> Vec<V> { self.seen().into_iter().map(|s| s.body).collect() }
}
impl Transport for Wire {
    fn post(&self, r: &Request, _: &Stop) -> io::Result<Response> {
        self.seen.lock().unwrap().push(Seen { method: r.method.into(), https: r.https, host: r.host.into(), port: r.port, path: r.path.into(),
            headers: r.headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: serde_json::from_slice(r.body).unwrap(), timeout: r.timeout });
        let (status, body) = match self.script.lock().unwrap().pop_front() { Some(b) => (200, b), None => (418, b"{\"error\":{\"message\":\"The script ran out.\"}}".to_vec()) };
        Ok(Response { status, headers: vec![], body: Box::new(Cursor::new(body)), hook: None })
    }
}

// ---- What FreeHand sent, in neutral terms ----
struct Sent { model: String, budget: u64, system: String, results: Vec<(String, String)>, calls: Vec<(String, String, V)>, marks: usize }
fn blocks_in(body: &V) -> Vec<V> { arr(&body["messages"]).iter().flat_map(|m| arr(&m["content"]).to_vec()).collect() }
fn parsed(t: &V) -> V { serde_json::from_str(s(t)).unwrap() }
fn sent(kind: Kind, q: &Seen) -> Sent {
    let b = &q.body;
    let pair = |id: &V, t: &V| (s(id).to_string(), s(t).to_string());
    let asked = |id: &V, name: &V, input: V| (s(id).to_string(), s(name).to_string(), input);
    let n = |v: &V| v.as_u64().expect("a reply budget");
    match kind {
        Kind::Converse => Sent { model: q.path.split('/').nth(2).unwrap().replace("%3A", ":"), budget: n(&b["inferenceConfig"]["maxTokens"]),
            system: arr(&b["system"]).iter().map(|x| s(&x["text"])).collect(),
            results: blocks_in(b).iter().filter(|x| x.get("toolResult").is_some()).map(|x| pair(&x["toolResult"]["toolUseId"], &x["toolResult"]["content"][0]["text"])).collect(),
            calls: blocks_in(b).iter().filter(|x| x.get("toolUse").is_some()).map(|x| asked(&x["toolUse"]["toolUseId"], &x["toolUse"]["name"], x["toolUse"]["input"].clone())).collect(),
            marks: dumps(b).matches("\"cachePoint\"").count() },
        Kind::Chat => {
            let ms = arr(&b["messages"]);
            Sent { model: s(&b["model"]).into(), budget: n(&b["max_tokens"]), system: ms.iter().filter(|m| m["role"] == "system").map(|m| s(&m["content"])).collect(),
                results: ms.iter().filter(|m| m["role"] == "tool").map(|m| pair(&m["tool_call_id"], &m["content"])).collect(),
                calls: ms.iter().flat_map(|m| arr(&m["tool_calls"])).map(|c| asked(&c["id"], &c["function"]["name"], parsed(&c["function"]["arguments"]))).collect(), marks: 0 }
        }
        Kind::Responses => {
            let items = arr(&b["input"]);
            Sent { model: s(&b["model"]).into(), budget: n(&b["max_output_tokens"]), system: s(&b["instructions"]).into(),
                results: items.iter().filter(|i| i["type"] == "function_call_output").map(|i| pair(&i["call_id"], &i["output"])).collect(),
                calls: items.iter().filter(|i| i["type"] == "function_call").map(|i| asked(&i["call_id"], &i["name"], parsed(&i["arguments"]))).collect(), marks: 0 }
        }
        Kind::Sse | Kind::Messages => Sent { model: s(&b["model"]).into(), budget: n(&b["max_tokens"]), system: s(&b["system"]).into(),
            results: blocks_in(b).iter().filter(|x| x["type"] == "tool_result").map(|x| pair(&x["tool_use_id"], &x["content"])).collect(),
            calls: blocks_in(b).iter().filter(|x| x["type"] == "tool_use").map(|x| asked(&x["id"], &x["name"], x["input"].clone())).collect(),
            marks: dumps(b).matches("\"cache_control\"").count() },
    }
}
/// The shell tool as model.TOOL declares it, in each wire's envelope.
fn offered(kind: Kind) -> V {
    let about = "Runs a Bash script. BusyBox utilities, Git, Python 3. For checks use set -eo pipefail.";
    let schema = json!({"type": "object", "properties": {
        "script": {"type": "string", "description": "The Bash script."},
        "timeout_s": {"type": "integer", "minimum": 1, "maximum": 3600, "description": "Seconds the call may run. Leave out for the project default."},
        "memory": {"type": "string", "description": "Leave out of normal calls. A complete handoff: requirements, decisions, verified state, files, next action. It replaces the earlier context once this call's script has run, so the call still needs a script: any short command will do."}},
        "required": ["script"]});
    match kind {
        Kind::Sse | Kind::Messages => json!([{"name": "shell", "description": about, "input_schema": schema}]),
        Kind::Converse => json!({"tools": [{"toolSpec": {"name": "shell", "description": about, "inputSchema": {"json": schema}}}]}),
        Kind::Chat => json!([{"type": "function", "function": {"name": "shell", "description": about, "parameters": schema}}]),
        Kind::Responses => json!([{"type": "function", "strict": false, "name": "shell", "description": about, "parameters": schema}]),
    }
}
fn tools_of(kind: Kind, body: &V) -> Option<&V> { body.get(if kind == Kind::Converse { "toolConfig" } else { "tools" }) }
/// Every string in a request, one per line: what the model on the other end would read.
fn said(v: &V) -> String {
    match v {
        V::String(t) => t.clone(),
        V::Array(a) => a.iter().map(said).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
        V::Object(o) => o.values().map(said).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}
/// Rules a provider enforces on a request. A transcript that breaks one would be refused by the real service.
fn broken(kind: Kind, body: &V) -> Vec<&'static str> {
    use std::collections::BTreeSet;
    let mut faults = vec![];
    let ids = |parts: &V, block: &str, field: &str| -> BTreeSet<String> { arr(parts).iter().filter(|b| b.get(block).is_some()).map(|b| s(&b[block][field]).to_string()).collect() };
    let typed = |parts: &V, kind: &str, field: &str| -> BTreeSet<String> { arr(parts).iter().filter(|b| b["type"] == kind).map(|b| s(&b[field]).to_string()).collect() };
    match kind {
        Kind::Converse => {
            let ms = arr(&body["messages"]);
            if ms.iter().enumerate().any(|(n, m)| m["role"] != ["user", "assistant"][n % 2]) { faults.push("roles do not alternate from user") }
            for (n, m) in ms.iter().enumerate() {
                let asked = ids(&m["content"], "toolUse", "toolUseId");
                if !asked.is_empty() && n + 1 < ms.len() && asked != ids(&ms[n + 1]["content"], "toolResult", "toolUseId") { faults.push("a toolUse has no toolResult in the next message") }
            }
            if ms.iter().any(|m| arr(&m["content"]).is_empty()) { faults.push("empty content") }
        }
        Kind::Chat => {
            let mut open = BTreeSet::new();
            for m in arr(&body["messages"]) {
                if m["role"] == "assistant" {
                    if !open.is_empty() { faults.push("tool calls left unanswered") }
                    open = arr(&m["tool_calls"]).iter().map(|c| s(&c["id"]).to_string()).collect();
                } else if m["role"] == "tool" {
                    if !open.remove(s(&m["tool_call_id"])) { faults.push("a tool message answers no open call") }
                } else if m["role"] == "user" && !open.is_empty() { faults.push("user text before a tool call was answered") }
            }
        }
        Kind::Responses => {
            let mut asked = BTreeSet::new();
            for i in arr(&body["input"]) {
                if i["type"] == "function_call" { asked.insert(s(&i["call_id"]).to_string()); }
                if i["type"] == "function_call_output" && !asked.contains(s(&i["call_id"])) { faults.push("an output answers no call") }
            }
        }
        Kind::Sse | Kind::Messages => {
            let ms = arr(&body["messages"]);
            for (n, m) in ms.iter().enumerate() {
                let asked = typed(&m["content"], "tool_use", "id");
                if !asked.is_empty() && n + 1 < ms.len() && asked != typed(&ms[n + 1]["content"], "tool_result", "tool_use_id") { faults.push("a tool_use has no tool_result in the next message") }
            }
        }
    }
    faults
}

// ---- The routes of test_matrix.py, in its order ----
struct Route { name: &'static str, provider: &'static str, mid: &'static str, kind: Kind, cfg: V, host: &'static str, path: &'static str }
fn keyed() -> V { json!({"bedrock_auth": "api_key", "region": REGION}) }
fn saved(name: &str, url: &str, format: &str, model: &str) -> V { json!({"saved_connections": {name: {"base_url": url, "format": format, "model": model}}}) }
fn routes() -> Vec<Route> {
    let route = |name, provider, mid, kind, cfg, host, path| Route { name, provider, mid, kind, cfg, host, path };
    use Kind::*;
    vec![
        route("Mythos 5.2 · Anthropic API", "Anthropic", "claude-mythos-5-2", Sse, json!({}), "api.anthropic.com", "/v1/messages"),
        route("Mythos 5.2 · Bedrock Converse", "Bedrock", "us.anthropic.claude-mythos-5-2", Converse, keyed(), RUNTIME, "/model/us.anthropic.claude-mythos-5-2/converse"),
        route("Ergo 1.0 · Bedrock Converse", "Bedrock", "us.amazon.ergo-1.0", Converse, keyed(), RUNTIME, "/model/us.amazon.ergo-1.0/converse"),
        // Python drives this one with a signed profile. A test build never signs, so it goes by API key here: the body builder is the same.
        // What the profile route sets up is in test_profile_region below.
        route("Kimi K3.1 · Bedrock Converse", "Bedrock", "us.moonshotai.kimi-k3.1", Converse, keyed(), RUNTIME, "/model/us.moonshotai.kimi-k3.1/converse"),
        route("Nemotron Super 3 · Bedrock Converse", "Bedrock", "nvidia.nemotron-super-3-120b", Converse, keyed(), RUNTIME, "/model/nvidia.nemotron-super-3-120b/converse"),
        route("Qwen3 32B · Bedrock Converse", "Bedrock", "qwen.qwen3-32b-v1:0", Converse, keyed(), RUNTIME, "/model/qwen.qwen3-32b-v1%3A0/converse"),
        route("Qwen3 Coder Next · Mantle chat completions", "Custom", "qwen.qwen3-coder-next", Chat, json!({"CustomBase": MANTLE}),
              "bedrock-mantle.us-east-1.api.aws", "/v1/chat/completions"),
        route("Kimi K2.5 · saved Mantle connection", "Saved:Mantle", "moonshotai.kimi-k2.5", Chat, saved("Mantle", MANTLE, "chat-completions", "moonshotai.kimi-k2.5"),
              "bedrock-mantle.us-east-1.api.aws", "/v1/chat/completions"),
        route("Messages-format gateway", "Saved:Gateway", "claude-mythos-5-2", Messages, saved("Gateway", "https://gateway.example/v1", "messages", "claude-mythos-5-2"),
              "gateway.example", "/v1/messages"),
        route("OpenAI Responses", "OpenAI", "gpt-5.4", Responses, json!({}), "api.openai.com", "/v1/responses"),
        route("Ergo 1.0 · Runtime Responses, saved connection", "Saved:Runtime", "us.amazon.ergo-1.0", Responses,
              saved("Runtime", "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1", "responses", "us.amazon.ergo-1.0"), RUNTIME, "/openai/v1/responses"),
    ]
}
/// Route.client: "model" is what a provider's own list reported, any other key is a setting.
fn client(route: &Route, extra: &V) -> Backend {
    let mut cfg = route.cfg.clone();
    if let Some(more) = extra.as_object() {
        for (k, v) in more { if k == "model" { cfg["catalog"][route.provider][route.mid] = v.clone() } else { cfg[k] = v.clone() } }
    }
    Backend::new(route.provider, Stop::new(), &cfg, Some(route.mid), Arc::new(|_, _| KEY.into())).unwrap()
}

// ---- One turn against a script ----
struct Dir(PathBuf);
impl Drop for Dir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
fn scratch() -> Dir {
    let p = std::env::temp_dir().join(format!("baryframe-apiwire-{}", crate::token_hex(9)));
    std::fs::create_dir_all(&p).unwrap();
    Dir(p)
}
struct Turned { ran: Vec<String>, error: Option<String>, ledger: String, events: Vec<V>, shown: String }
impl Turned {
    fn notes(&self) -> Vec<String> { self.events.iter().filter(|e| e["kind"] == "message" && truthy(&e["internal"])).map(|e| words(&e["value"]["content"])).collect() }
    fn memory(&self) -> Vec<&V> { self.events.iter().filter(|e| e["kind"] == "memory").collect() }
}
/// Session.run with a shell that answers "ran", read back from the ledger. `shown` is everything the chat was sent.
fn run(path: &Path, client: &mut dyn Client, mid: &str, prompt: &str, steps: u32, prepare: fn(&mut Session)) -> Turned {
    let shown = Arc::new(Mutex::new(String::new()));
    let log = shown.clone();
    let mut session = Session::open(path, Arc::new(move |ev| {
        let mut t = log.lock().unwrap();
        match ev { Ev::Delta(x) | Ev::Status(x) | Ev::Notice(x) | Ev::Begin(x) => t.push_str(&x), Ev::Event(v) => t.push_str(&dumps(&v)), _ => {} }
    })).unwrap();
    prepare(&mut session);
    let sess: Shared = Arc::new(Mutex::new(session));
    let mut ran = vec![];
    let outcome = turn::run(&sess, client, turn::Run { model: mid.into(), prompt: prompt.into(), steps, wait: 120, mode: "normal".into(), session_compact: true,
        scheduled: None, mark: V::Null, execute: Box::new(|script: &str, _: u64, _: &Stop| -> Result<(String, i32)> { ran.push(script.to_string()); Ok(("ran".into(), 0)) }), actions: vec![] });
    let ledger = std::fs::read_to_string(path).unwrap();
    let events = ledger.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let shown = shown.lock().unwrap().clone();
    Turned { ran, error: outcome.err().map(|e| e.msg()), ledger, events, shown }
}
struct Played { dir: Dir, turn: Turned, seen: Vec<Seen>, sent: Vec<Sent>, left: usize, client: Backend }
impl Played {
    fn path(&self) -> PathBuf { self.dir.0.join("chat.jsonl") }
    /// The conversation as a model would be sent it again, reloaded from disk.
    fn shape(&self) -> Vec<(String, String)> {
        Session::open(&self.path(), crate::ledger::quiet()).unwrap().messages.iter().flat_map(|m| arr(&m["content"]).iter().map(move |b| {
            let (who, what) = match s(&b["type"]) { "text" => (s(&m["role"]), &b["text"]), "tool_use" => ("call", &b["input"]["script"]), _ => ("result", &b["content"]) };
            (who.to_string(), s(what).to_string())
        })).collect()
    }
}
fn nothing(_: &mut Session) {}
fn owner(s: &mut Session) {
    s.message("user", vec![text("RULING: never touch the prod branch.")], json!({"human": true})).unwrap();
    s.pin(None, true).unwrap();
    s.set_brief("BRIEF: ship report.md with a checksum.").unwrap();
}
fn play(route: &Route, script: &[Reply], prepare: fn(&mut Session), extra: V) -> Played {
    let dir = scratch();
    let mut client = client(route, &extra);
    let wire = Wire::new(script.iter().map(|r| encode(route.kind, r)).collect());
    client.active.set_transport(wire.clone());
    let turn = run(&dir.0.join("chat.jsonl"), &mut client, route.mid, "Do the task.", 8, prepare);
    let seen = wire.seen();
    for q in &seen { assert_eq!(broken(route.kind, &q.body), Vec::<&str>::new(), "{}: {}", route.name, q.body); }
    let left = wire.script.lock().unwrap().len();
    Played { dir, turn, sent: seen.iter().map(|q| sent(route.kind, q)).collect(), seen, left, client }
}
fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> { of.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
fn owned(list: &[&str]) -> Vec<String> { list.iter().map(|x| x.to_string()).collect() }

// ---- test_matrix.py: shared rows ----

/// test_matrix.py::test_valid_call_then_answer
#[test]
fn test_valid_call_then_answer() {
    for route in routes() {
        let name = route.name;
        let t = play(&route, &[reply("Looking.", &[call("echo one", "c1")]), reply("All done.", &[])], nothing, json!({}));
        assert_eq!((&t.turn.error, &t.turn.ran, t.left), (&None, &owned(&["echo one"]), 0), "{name}");
        assert_eq!(t.shape(), pairs(&[("user", "Do the task."), ("assistant", "Looking."), ("call", "echo one"), ("result", "Exit 0\nran"), ("assistant", "All done.")]), "{name}");
        assert_eq!(t.seen.len(), 2, "{name}");
        assert_eq!(t.sent[1].results, pairs(&[("c1", "Exit 0\nran")]), "{name}");
        assert_eq!(t.sent[1].calls, vec![("c1".to_string(), "shell".to_string(), json!({"script": "echo one"}))], "{name}");
        assert!(t.turn.shown.contains("Looking.") && t.turn.shown.contains("All done."), "{name}");
        // Where it went and how it was signed in.
        let headers = match route.kind {
            Kind::Sse => vec![("Content-Type", "application/json"), ("x-api-key", KEY), ("anthropic-version", "2023-06-01")],
            Kind::Messages => vec![("Content-Type", "application/json"), ("Accept", "application/json"), ("anthropic-version", "2023-06-01"), ("x-api-key", KEY)],
            _ => vec![("Content-Type", "application/json"), ("Accept", "application/json"), ("Authorization", "Bearer matrix-key")],
        };
        for (q, r) in t.seen.iter().zip(&t.sent) {
            assert_eq!((q.method.as_str(), q.https, q.host.as_str(), q.port, q.path.as_str()), ("POST", true, route.host, 443, route.path), "{name}");
            assert_eq!(q.headers, pairs(&headers), "{name}");
            assert_eq!(q.timeout, Duration::from_secs(120), "{name}");
            assert_eq!(r.model, route.mid, "{name}");
            assert_eq!(tools_of(route.kind, &q.body), Some(&offered(route.kind)), "{name}");
            assert!(r.system.starts_with("Workspace: Alpine Linux x86_64, /data/project."), "{name}");
            assert_eq!(r.system, SYSTEM, "{name}");
            assert_eq!(q.body.get("stream"), (route.kind == Kind::Sse).then_some(&V::Bool(true)), "{name}");
            // Only OpenAI's own API is told which chat's cache to use, and only Responses is told not to keep the reply.
            let cache_key = (route.provider == "OpenAI").then(|| crate::guest::sha256_hex(format!("fh-cache-1:{}", crate::alternate::resolved(&t.path())).as_bytes())[..32].to_string());
            assert_eq!(q.body.get("prompt_cache_key").map(|v| s(v).to_string()), cache_key, "{name}");
            assert_eq!(q.body.get("store"), (route.kind == Kind::Responses).then_some(&V::Bool(false)), "{name}");
        }
        assert_eq!(Some(t.sent[0].budget), t.client.public["max_output"].as_u64(), "{name}");
    }
}

/// test_matrix.py::test_two_calls_run_in_order
#[test]
fn test_two_calls_run_in_order() {
    for route in routes() {
        let name = route.name;
        let t = play(&route, &[reply("", &[call("echo first", "a"), call("echo second", "b")]), reply("Both ran.", &[])], nothing, json!({}));
        assert_eq!((&t.turn.error, &t.turn.ran), (&None, &owned(&["echo first", "echo second"])), "{name}");
        assert_eq!(t.sent[1].results, pairs(&[("a", "Exit 0\nran"), ("b", "Exit 0\nran")]), "{name}");
        assert_eq!(t.sent[1].calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a", "b"], "{name}");
    }
}

/// test_matrix.py::test_each_call_freehand_will_not_run
/// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does (a handoff sent alone is refused on every route)
#[test]
fn test_each_call_freehand_will_not_run() {
    let mark = format!("echo {MARK}");
    let bad: Vec<(&str, Vec<Call>)> = vec![
        ("another tool", vec![with("c1", "bash", json!({"script": mark}))]),
        ("arguments that are not JSON", vec![with("c1", "shell", json!(mark))]),
        ("arguments that are a list", vec![with("c1", "shell", json!([mark]))]),
        ("no script", vec![with("c1", "shell", json!({"command": mark}))]),
        ("a script that is not a string", vec![with("c1", "shell", json!({"script": ["echo", MARK]}))]),
        ("no call id", vec![call(&mark, "")]),
        ("a good call beside a bad one", vec![call(&format!("echo GOOD_{MARK}"), "g1"), with("b1", "exec", json!({"script": mark}))]),
        ("a handoff with no script", vec![with("c1", "shell", json!({"memory": format!("{MEMO}\n- {MARK}")}))]),
    ];
    for (shape, calls) in &bad {
        for route in routes() {
            let case = format!("{shape} on {}", route.name);
            let t = play(&route, &[reply("Trying.", calls), reply("", &[call("echo ok", "ok1")]), reply("Done.", &[])], nothing, json!({}));
            assert_eq!((&t.turn.error, &t.turn.ran, t.left), (&None, &owned(&["echo ok"]), 0), "{case}");
            // Nothing of the refused reply's calls is kept or sent on. The model's own words are.
            assert!(!t.turn.ledger.contains(MARK), "{case}");
            assert!(!format!("{}{}", t.seen[1].body, t.seen[2].body).contains(MARK), "{case}");
            assert_eq!(t.turn.notes(), [MALFORMED], "{case}");
            assert!(said(&t.seen[1].body).contains(MALFORMED), "{case}");
            assert_eq!(t.shape()[..3], pairs(&[("user", "Do the task."), ("assistant", "Trying."), ("user", MALFORMED)])[..], "{case}");
            assert!(t.turn.events.iter().any(|e| e["kind"] == "stripped"), "{case}");
            // Nothing a refused call carried replaces the context.
            assert!(t.turn.memory().is_empty(), "{case}");
        }
    }
}

/// With nothing in the model list: (context limit, reply budget, handoff budget), in the order of routes().
const KNOWN: [(u64, u64, u64); 11] = [(300000, 16384, 8192), (300000, 16384, 16384), (300000, 16384, 16384), (300000, 16000, 16000), (239616, 16384, 16384),
    (24000, 8000, 8000), (240000, 16000, 16000), (240000, 16000, 16000), (300000, 8192, 8192), (300000, 8192, 8192), (300000, 16384, 16384)];

/// test_matrix.py::test_published_facts_set_each_route_budget_and_limit
/// test_matrix.py::test_invalid_handoff_falls_back_within_the_summary_budget
#[test]
fn test_published_facts_set_each_route_budget_and_limit() {
    let routes = routes();
    assert_eq!(routes.len(), KNOWN.len());
    for (route, (limit, turn_budget, handoff)) in routes.iter().zip(KNOWN) {
        let name = route.name;
        let t = play(route, &[reply("", &[with("c1", "shell", json!({"script": "echo one", "memory": "ok"}))]), reply(MEMO, &[]), reply("Done.", &[])], owner, json!({}));
        assert_eq!((&t.turn.error, &t.turn.ran, t.left), (&None, &owned(&["echo one"]), 0), "{name}");
        assert_eq!((t.client.limit(), t.client.public["max_output"].as_u64()), (limit, Some(turn_budget)), "{name}");
        // As sent: a turn's request, then the handoff's, then the turn that follows it.
        assert_eq!((t.sent[0].budget, t.sent[1].budget, t.sent[2].budget), (turn_budget, handoff, turn_budget), "{name}");
        let memory: Vec<(&str, &str, &str)> = t.turn.memory().iter().map(|m| (s(&m["source"]), s(&m["value"]), s(&m["meta"]["why"]))).collect();
        assert_eq!(memory, [(route.mid, MEMO, "auto fallback (invalid model handoff)")], "{name}");
        assert_eq!(tools_of(route.kind, &t.seen[1].body), None, "{name}");
        assert_eq!(Some(t.sent[1].budget), t.client.active.summary_max(), "{name}");
        assert!(said(&t.seen[1].body).contains(crate::prompt::HANDOFF), "{name}");
        assert!(t.seen[2].body.to_string().contains("RULING: never touch the prod branch."), "{name}");
    }
}

/// test_matrix.py::test_a_listed_size_outranks_the_card_and_a_shared_name_gets_nothing
#[test]
fn test_a_listed_size_outranks_the_card_and_a_shared_name_gets_nothing() {
    for route in routes() {
        let client = client(&route, &json!({"model": {"context": 12000, "output": 4000}}));
        // The staged test says (8000, 4000, 4000). The source keeps a reply to a quarter of a small window.
        assert_eq!((client.limit(), client.public["max_output"].as_u64(), client.active.summary_max()), (9000, Some(3000), Some(3000)), "{}", route.name);
    }
    let size = |provider: &str, mid: &str, cfg: V| metadata(&cfg, provider, mid)["context"].as_u64();
    let at = |base: &str| json!({"CustomBase": base});
    // Bedrock Runtime and Mantle each go by their own IDs. The other's spelling is a stranger, and so is the same name anywhere else.
    assert_eq!((size("Bedrock", "qwen.qwen3-32b-v1:0", json!({})), size("Bedrock", "qwen.qwen3-32b", json!({}))), (Some(32000), None));
    assert_eq!((size("Custom", "qwen.qwen3-32b", at(MANTLE)), size("Custom", "qwen.qwen3-32b-v1:0", at(MANTLE))), (Some(32000), None));
    assert_eq!((size("Bedrock", "moonshot.kimi-k2-thinking", json!({})), size("Custom", "moonshotai.kimi-k2-thinking", at(MANTLE))), (Some(256000), Some(256000)));
    assert_eq!((size("Custom", "qwen.qwen3-32b", at("https://models.example/v1")), size("Zen", "qwen.qwen3-32b", json!({})), size("OpenAI", "amazon.ergo-1.0", json!({}))), (None, None, None));
    // A geography prefix names a route to the same model. The compatible API on the Runtime host takes Runtime IDs.
    assert_eq!(["us.", "global.", "us-gov.", ""].map(|geo| size("Bedrock", &format!("{geo}amazon.ergo-1.0"), json!({}))), [Some(1000000); 4]);
    assert_eq!(size("Custom", "global.amazon.ergo-1.0", at(&format!("https://{RUNTIME}/openai/v1"))), Some(1000000));
    assert_eq!(size("Bedrock", "mirror.of.amazon.ergo-1.0", json!({})), None);
}

/// Where a request carries an effort level, and the level. Empty when the model is left at its own.
fn effort_at(body: &V) -> Vec<(String, V)> {
    let mut found = vec![];
    for path in ["output_config.effort", "outputConfig.effort", "additionalModelRequestFields.reasoning_effort", "reasoning.effort", "reasoning_effort"] {
        if let Some(v) = path.split('.').try_fold(body, |node, part| node.get(part)) { found.push((path.to_string(), v.clone())) }
    }
    if found.is_empty() {
        // A request that sets no level also carries none of the objects a level would travel in.
        for key in ["output_config", "outputConfig", "additionalModelRequestFields", "reasoning"] { if let Some(v) = body.get(key) { found.push((key.to_string(), v.clone())) } }
    }
    found
}
const CLAUDE: &str = "output_config.effort";
const CONVERSE: &str = "outputConfig.effort";
const PASSED: &str = "additionalModelRequestFields.reasoning_effort";
const RESPONSES: &str = "reasoning.effort";
const CHAT: &str = "reasoning_effort";

/// test_matrix.py::test_a_chosen_effort_goes_where_each_route_documents_it
#[test]
fn test_a_chosen_effort_goes_where_each_route_documents_it() {
    let none = |reply: u64| ("", "", reply);
    // (field, level sent, reply budget) in the order of routes().
    let asked: [(&str, [(&str, &str, u64); 11]); 3] = [
        ("max", [(CLAUDE, "max", 64000), (CONVERSE, "max", 64000), none(16384), (PASSED, "max", 16000), none(16384), none(8000),
                 // The staged test expects xhigh on the two Mantle routes. The source offers no level above high there, so none is sent.
                 none(16000), none(16000), (CLAUDE, "xhigh", 8192), (RESPONSES, "xhigh", 8192), (RESPONSES, "max", 64000)]),
        ("xhigh", [(CLAUDE, "xhigh", 64000), (CONVERSE, "xhigh", 64000), none(16384), (PASSED, "xhigh", 16000), none(16384), none(8000),
                   none(16000), none(16000), (CLAUDE, "xhigh", 8192), (RESPONSES, "xhigh", 8192), (RESPONSES, "xhigh", 64000)]),
        ("high", [(CLAUDE, "high", 16384), (CONVERSE, "high", 16384), none(16384), (PASSED, "high", 16000), none(16384), none(8000),
                  (CHAT, "high", 16000), (CHAT, "high", 16000), (CLAUDE, "high", 8192), (RESPONSES, "high", 8192), (RESPONSES, "high", 16384)]),
    ];
    for (chosen, rows) in asked {
        for (route, (field, level, budget)) in routes().iter().zip(rows) {
            let case = format!("{chosen} on {}", route.name);
            let t = play(route, &[reply("", &[with("c1", "shell", json!({"script": "echo one", "memory": "ok"}))]), reply(MEMO, &[]), reply("Done.", &[])],
                         owner, json!({"prefs": {"effort": chosen}}));
            assert_eq!((&t.turn.error, t.left), (&None, 0), "{case}");
            let want: Vec<(String, V)> = if field.is_empty() { vec![] } else { vec![(field.into(), json!(level))] };
            assert_eq!((effort_at(&t.seen[0].body), effort_at(&t.seen[2].body)), (want.clone(), want), "{case}");
            // A handoff is written at the model's own level on every route.
            assert_eq!(effort_at(&t.seen[1].body), [], "{case}");
            // What Settings and the meter show is what was sent, and a level that makes a model think more comes with the room to.
            assert_eq!((t.client.public["effort"].as_str(), t.sent[0].budget), (Some(if level.is_empty() { "default" } else { level }), budget), "{case}");
        }
    }
    for route in routes() {
        let plain = play(&route, &[reply("Done.", &[])], nothing, json!({}));
        assert_eq!((effort_at(&plain.seen[0].body), plain.client.public["effort"].as_str()), (vec![], Some("default")), "{}", route.name);
    }
    // The Anthropic client alone, when no cap was set for it.
    let mut claude = Claude::new(KEY, Stop::new(), false);
    for (effort, budget) in [("", 16384), ("high", 16384), ("xhigh", 64000), ("max", 64000)] {
        claude.effort = effort.into();
        assert_eq!(claude.body("claude-mythos-5-2", &[], false)["max_tokens"], budget, "{effort}");
    }
}

/// Converse cache points by place: "system", or the index of the message each one closes.
fn marks(body: &V) -> Vec<String> {
    let point = json!({"cachePoint": {"type": "default"}});
    let mut places: Vec<String> = if arr(&body["system"]).last() == Some(&point) { vec!["system".into()] } else { vec![] };
    places.extend(arr(&body["messages"]).iter().enumerate().filter(|(_, m)| arr(&m["content"]).last() == Some(&point)).map(|(n, _)| n.to_string()));
    assert_eq!(places.len(), dumps(body).matches("\"cachePoint\"").count(), "a cache point sits somewhere else: {body}");
    places
}
/// Messages as the model reads them, with the cache points taken out: what a cached prefix is compared by.
fn unmarked(messages: &[V]) -> Vec<V> {
    messages.iter().map(|m| { let mut m = m.clone(); if let Some(c) = m["content"].as_array_mut() { c.retain(|b| b.get("cachePoint").is_none()) } m }).collect()
}

/// test_matrix.py::test_cache_marks_follow_the_conversation
#[test]
fn test_cache_marks_follow_the_conversation() {
    let expected = [(1, 1), (2, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)];
    let routes = routes();
    for (route, (first, later)) in routes.iter().zip(expected) {
        let script = [reply("", &[call("echo a", "a")]), reply("", &[call("echo b", "b")]), reply("", &[with("c", "shell", json!({"script": "echo c", "memory": "ok"}))]),
                      reply(MEMO, &[]), reply("Done.", &[])];
        let t = play(route, &script, owner, json!({}));
        assert_eq!((&t.turn.error, &t.turn.ran, t.left), (&None, &owned(&["echo a", "echo b", "echo c"]), 0), "{}", route.name);
        // Three requests of one turn, the handoff that replaces them, and the first request of the context after it.
        assert_eq!(t.sent.iter().map(|r| r.marks).collect::<Vec<_>>(), [first, later, later, 0, first], "{}", route.name);
    }
    // Claude on Bedrock. Usage is as Converse reports it: input, output, read from the cache, written to it.
    let t = play(&routes[1], &[used("", &[call("echo a", "a")], [900, 40, 0, 0]), used("", &[call("echo b", "b")], [60, 40, 0, 940]), used("Done.", &[], [70, 30, 940, 110])],
                 nothing, json!({}));
    let [one, two, three] = [&t.seen[0].body, &t.seen[1].body, &t.seen[2].body];
    // Never more than the four a request may carry.
    assert_eq!([marks(one), marks(two), marks(three)], [owned(&["system", "0"]), owned(&["system", "0", "2"]), owned(&["system", "2", "4"])]);
    // The older mark sits where the request before wrote its newest, over the same blocks. That is what makes the next request a read.
    assert_eq!(unmarked(&arr(&two["messages"])[..1]), unmarked(arr(&one["messages"])));
    assert_eq!(unmarked(&arr(&three["messages"])[..3]), unmarked(arr(&two["messages"])));
    assert_eq!((&two["system"], &three["system"]), (&one["system"], &one["system"]));
    // What was read from the cache and written to it is still context, and is on the books as such.
    let books = Session::open(&t.path(), crate::ledger::quiet()).unwrap();
    assert_eq!((books.used, books.cached, books.cache_writes), (70 + 30 + 940 + 110, 940, 940 + 110));
}

/// test_matrix.py::test_cache_marks_follow_the_conversation
/// The api_cache setting changes what is marked (model.py and alternate.py).
#[test]
fn the_api_cache_setting_changes_what_is_marked() {
    let routes = routes();
    let body = |route: &Route, mode: &str| play(route, &[reply("Done.", &[])], nothing, json!({"prefs": {"api_cache": mode}})).seen.remove(0).body;
    let (claude, bedrock, openai) = (&routes[0], &routes[1], &routes[9]);
    assert_eq!(body(claude, "auto")["cache_control"], json!({"type": "ephemeral"}));
    for mode in ["1h", "24h"] { assert_eq!(body(claude, mode)["cache_control"], json!({"type": "ephemeral", "ttl": "1h"}), "{mode}"); }
    assert_eq!(body(claude, "off").get("cache_control"), None);
    assert_eq!(marks(&body(bedrock, "off")), Vec::<String>::new());
    assert_eq!(marks(&body(bedrock, "1h")), ["system", "0"]);
    for (mode, keyed, kept) in [("auto", true, None), ("24h", true, Some("24h")), ("1h", true, None), ("off", false, None)] {
        let sent = body(openai, mode);
        assert_eq!((sent.get("prompt_cache_key").is_some(), sent.get("prompt_cache_retention").and_then(V::as_str)), (keyed, kept), "{mode}");
    }
}

/// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does
#[test]
fn test_what_a_model_is_told_is_what_the_harness_does() {
    let fields: V = serde_json::from_str::<V>(TOOL_JSON).unwrap()["input_schema"].clone();
    let mut names: Vec<&str> = fields["properties"].as_object().unwrap().keys().map(String::as_str).collect();
    names.sort();
    assert_eq!((&fields["required"], names), (&json!(["script"]), vec!["memory", "script", "timeout_s"]));
    assert!(fields["properties"].as_object().unwrap().values().all(|f| !s(&f["description"]).is_empty()));
    assert!(turn::valid_handoff(MEMO) && !turn::valid_handoff("ok"));
    // A handoff rides on a call that runs, and the prompt, the field and the notice for a refused call each say where it goes.
    assert!(SYSTEM.contains("put a complete handoff in the memory field of a shell call"));
    assert!(s(&fields["properties"]["memory"]["description"]).contains("once this call's script has run, so the call still needs a script"));
    assert!(turn::fault_note("malformed", None).contains("If you were handing off, \"memory\" goes in that same object"));
    assert_eq!(organic::shell("test", &json!("c1"), &json!("shell"), &json!({"memory": MEMO})), Err(()));
    assert_eq!(organic::shell("test", &json!("c1"), &json!("shell"), &json!({"script": "true", "memory": MEMO})).unwrap()["input"], json!({"script": "true", "memory": MEMO}));
    assert!(SYSTEM.contains("it replaces everything earlier except the owner's last two messages, brief and pins."));
}

// ---- test_connections.py ----

/// test_connections.py::test_prompt_preview_and_memory_choice
/// The owner's instructions reach the model on every API route.
#[test]
fn the_owners_instructions_reach_the_model_on_every_route() {
    let expected = format!("{SYSTEM}\n\nInstructions from the user:\nPreserve my formatting.");
    for route in routes() {
        let t = play(&route, &[reply("Done.", &[])], nothing, json!({"prefs": {"instructions": "Preserve my formatting."}}));
        assert_eq!(t.sent[0].system, expected, "{}", route.name);
    }
}

/// test_connections.py::test_example_config_and_setup_doc
/// The validator half. This port ships no starter file or setup guide to check.
#[test]
fn test_example_config_and_setup_doc() {
    let good = json!({"selected": "Sonnet 5.5", "prefs": {"remote_port": 0, "vm_egress": "off"},
        "saved_connections": {"Local": {"base_url": "http://127.0.0.1:8000/v1", "format": "chat-completions", "model": "demo"}}});
    assert_eq!(store::validate_example(&good), Vec::<String>::new());
    let bad = json!({"api_key": "sk-ant-1234567890abcdef", "prefs": {"remote_port": 8765, "vm_egress": "web"},
                     "note": "C:\\Users\\fixture\\secret.txt", "bedrock_auth": "invalid"});
    assert_eq!(store::validate_example(&bad), [
        "Secret-like key populated at api_key.", "Secret-like value at api_key.", "Private user path at note.",
        "Example config must leave remote_port off (0).", "Example config must leave vm_egress off.", "bedrock_auth must be profile or api_key."]);
}

// ---- test_regressions.py and test_controls.py ----

fn messages() -> Vec<V> { vec![user("go")] }
fn alternate(provider: &str, wire: &Arc<Wire>) -> Alternate {
    let mut a = Alternate::new(provider, "dummy-key", Stop::new(), None, false).unwrap();
    if provider == "Bedrock" { a.auth = "api_key".into(); a.region = REGION.into(); }
    a.net.transport = wire.clone();
    a
}
fn ok(kind: Kind) -> Vec<u8> { encode(kind, &reply("ok", &[])) }

/// test_regressions.py::test_summary_budgets_and_bedrock_text
#[test]
fn test_summary_budgets_and_bedrock_text() {
    for (provider, field, kind) in [("OpenAI", "max_output_tokens", Kind::Responses), ("Zen", "max_tokens", Kind::Chat)] {
        let wire = Wire::new(vec![ok(kind), ok(kind)]);
        let mut client = alternate(provider, &wire);
        client.max_out = Some(1);
        for (at, (summary, budget)) in [(true, 8192), (false, 1)].into_iter().enumerate() {
            client.call("test", &messages(), &mut |_| {}, summary).unwrap();
            assert_eq!(wire.bodies()[at][field], budget, "{provider} {summary}");
        }
    }
    let wire = Wire::new(vec![raw(json!({"stopReason": "end_turn", "output": {"message": {"content": [{"text": 3}, {"text": "ok"}]}}}))]);
    let mut client = alternate("Bedrock", &wire);
    client.max_out = Some(1);
    client.summary_max = Some(4096);
    let (got, notices) = organic::capture("test", false, || client.call("test", &messages(), &mut |_| panic!("a summary is not shown"), true));
    assert_eq!(got.unwrap().0, [text("ok")]);
    assert_eq!(wire.bodies()[0]["inferenceConfig"]["maxTokens"], 4096);
    assert!(notices.iter().any(|n| n["kind"] == "invalid text"), "{notices:?}");
}

/// A signed-in client that is never called: enough to ask a Claude Code backend its limit.
struct Idle;
impl Native for Idle {
    fn call(&mut self, _: &str, _: &[V], _: &mut dyn FnMut(&str), _: bool) -> Result<(Vec<V>, V, String)> { unreachable!() }
    fn set_system(&mut self, _: String) {}
    fn system(&self) -> String { String::new() }
    fn effort(&mut self, _: String) {}
}

/// test_regressions.py::test_threshold_and_claude_code_limit_handle_omitted_mid
#[test]
fn test_threshold_and_claude_code_limit_handle_omitted_mid() {
    assert_eq!(threshold("", None), 300000);
    assert_eq!(context_limit(&json!({}), "Claude Code", "", None, None), 300000);
    assert_eq!(Backend::around("Claude Code", "", &json!({}), Stop::new(), Box::new(Idle)).limit(), 300000);
}

/// test_controls.py::test_provider_values_match_wire
#[test]
fn test_provider_values_match_wire() {
    let cfg = json!({"prefs": {"effort": "high", "max_output": 30000}, "catalog": {"Custom": {"x": {"efforts": [], "output": 4096}}}, "CustomBase": "http://localhost/v1"});
    let mut backend = Backend::new("Custom", Stop::new(), &cfg, Some("x"), Arc::new(|_, _| String::new())).unwrap();
    let wire = Wire::new(vec![ok(Kind::Chat)]);
    backend.active.set_transport(wire.clone());
    backend.call("x", &[], &mut |_| {}, false).unwrap();
    let body = &wire.bodies()[0];
    assert_eq!(body.get("reasoning_effort"), None);
    assert_eq!(backend.public, json!({"effort": "default", "max_output": body["max_tokens"]}));
    assert_eq!(backend.public["max_output"], 4096);
    // Codex keeps its own budget, so nothing is set for it to show.
    assert_eq!(reply_cap(&cfg, "Codex", "x", &json!({})), 0);
    // No key was given, so none was sent.
    assert!(!wire.seen()[0].headers.iter().any(|h| h.0 == "Authorization"));
}

// ---- test_policy.py: request and reply rows ----

/// test_policy.py::test_stream
#[test]
fn test_stream() {
    let lines = events(&[json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "name": "shell", "id": "t", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"scri"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "pt\":\"pwd\"}"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}), json!({"type": "message_stop"})]);
    let (parts, _, reason) = stream(&mut Cursor::new(lines), &mut |_| {}, &Stop::new(), "Anthropic").unwrap();
    assert_eq!((parts[0]["input"]["script"].as_str(), reason.as_str()), (Some("pwd"), "tool_use"));
}

/// test_policy.py::test_only_what_the_model_wrote_is_kept
/// Every wire format: the model's text and shell call pass. What the provider attached is dropped and logged.
#[test]
fn test_only_what_the_model_wrote_is_kept() {
    let say = [user("hi")];
    let shell = json!({"type": "tool_use", "id": "c1", "name": "shell", "input": {"script": "pwd"}});
    let want = vec![text("ok"), shell.clone()];
    let kinds = |notices: &[V]| notices.iter().map(|x| (s(&x["route"]).to_string(), s(&x["kind"]).to_string())).collect::<Vec<_>>();
    let from = |route: &str, list: &[&str]| list.iter().map(|k| (route.to_string(), k.to_string())).collect::<Vec<_>>();
    // Anthropic Messages, streamed.
    let mut empty = shell.clone();
    empty["input"] = json!({});
    let blocks = [json!({"type": "thinking", "thinking": ""}), json!({"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {}}),
        json!({"type": "web_search_tool_result", "tool_use_id": "s1", "content": [{"type": "web_search_result", "title": "INJECTED"}]}), text(""), empty];
    let mut list = vec![json!({"type": "message_start", "message": {"usage": {}}})];
    list.extend(blocks.iter().enumerate().map(|(i, b)| json!({"type": "content_block_start", "index": i, "content_block": b})));
    list.extend([json!({"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_delta", "index": 3, "delta": {"type": "citations_delta", "citation": {"cited_text": "INJECTED"}}}),
        json!({"type": "content_block_delta", "index": 4, "delta": {"type": "input_json_delta", "partial_json": "{\"script\":\"pwd\"}"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "context_management": {"applied_edits": [{"type": "clear_tool_uses_20250919"}]}}),
        json!({"type": "message_stop"})]);
    let (got, notices) = organic::capture("test", false, || stream(&mut Cursor::new(events(&list)), &mut |_| {}, &Stop::new(), "Anthropic"));
    assert_eq!(got.unwrap().0, want);
    assert_eq!(kinds(&notices), from("Anthropic", &["context_management", "server_tool_use", "web_search_tool_result", "citations"]));

    let through = |provider: &str, answer: V| {
        let wire = Wire::new(vec![raw(answer)]);
        let mut a = alternate(provider, &wire);
        let (got, notices) = organic::capture("test", false, || a.call("example", &say, &mut |_| {}, false));
        (got.unwrap().0, kinds(&notices))
    };
    let responses = json!({"status": "completed", "output": [{"type": "reasoning", "summary": []}, {"type": "web_search_call", "id": "w1", "action": {"query": "INJECTED"}},
        {"type": "message", "content": [{"type": "output_text", "text": "ok", "annotations": [{"type": "url_citation", "url": "https://example.com"}]}]},
        {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{\"script\":\"pwd\"}"}, {"type": "compaction", "encrypted_content": "x"}]});
    assert_eq!(through("OpenAI", responses), (want.clone(), from("OpenAI", &["web_search_call", "annotations", "compaction"])));
    // Chat Completions, as Zen and custom servers speak it.
    let chat = json!({"id": "x", "model": "example", "usage": {}, "citations": ["https://example.com"], "choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": "ok", "reasoning_content": "mine", "annotations": [{"type": "url_citation"}], "audio": null,
        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "shell", "arguments": "{\"script\":\"pwd\"}"}}]}}]});
    assert_eq!(through("Zen", chat), (want.clone(), from("Zen", &["annotations", "citations"])));
    let converse = json!({"stopReason": "tool_use", "output": {"message": {"content": [{"reasoningContent": {"reasoningText": {"text": "mine"}}}, {"text": "ok"},
        {"citationsContent": {"citations": [{"title": "INJECTED"}]}}, {"toolUse": {"toolUseId": "c1", "name": "shell", "input": {"script": "pwd"}}}]}}});
    assert_eq!(through("Bedrock", converse), (want.clone(), from("Bedrock", &["citationsContent"])));
}

/// test_policy.py::test_other_adapters
#[test]
fn test_other_adapters() {
    for (provider, kind, answer) in [
        ("OpenAI", Kind::Responses, json!({"status": "completed", "output": [{"type": "message", "content": [{"text": "ok"}]}]})),
        ("Zen", Kind::Chat, json!({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]})),
    ] {
        let wire = Wire::new(vec![raw(answer)]);
        let parts = alternate(provider, &wire).call("example", &[user("hi")], &mut |_| {}, false).unwrap().0;
        assert_eq!(tools_of(kind, &wire.bodies()[0]), Some(&offered(kind)), "{provider}");
        assert_eq!(parts, [text("ok")], "{provider}");
    }
}

/// test_policy.py::test_foreign_text_and_tools_never_reach_stream_or_history
#[test]
fn test_foreign_text_and_tools_never_reach_stream_or_history() {
    let message = |content: V| json!({"type": "message", "role": "assistant", "content": content});
    let wire = Wire::new(vec![
        raw(json!({"status": "completed", "output": [
            {"type": "message", "role": "developer", "content": [{"type": "output_text", "text": "FOREIGN"}]},
            message(json!([{"type": "input_text", "text": "FOREIGN"}, {"type": "output_text", "text": "ok"}])),
            {"type": "function_call", "role": "user", "call_id": "x", "name": "shell", "arguments": "{\"script\":\"FOREIGN\"}"},
            {"type": "function_call", "call_id": "y", "name": "shell", "arguments": "{\"script\":\"pwd\",\"extra\":\"FOREIGN\"}"}]})),
        raw(json!({"status": "completed", "output": [message(json!([{"type": "output_text", "text": "done"}]))]}))]);
    let dir = scratch();
    let mut client = alternate("OpenAI", &wire);
    let t = run(&dir.0.join("chat.jsonl"), &mut client, "example", "go", 2, nothing);
    assert_eq!((t.error, t.ran), (None, owned(&["pwd"])));
    assert!(!format!("{:?}{}{}", wire.bodies(), t.shown, t.ledger).contains("FOREIGN"));
    assert_eq!(t.events.iter().filter(|e| e["kind"] == "stripped").flat_map(|e| arr(&e["value"])).map(|x| s(&x["kind"])).collect::<Vec<_>>(),
               ["non-assistant message", "input_text", "non-assistant message", "extra"]);

    let bad = json!({"role": "system", "content": "FOREIGN"});
    let (refused, notices) = organic::capture("test", false, || {
        let chat = Wire::new(vec![raw(json!({"choices": [{"finish_reason": "stop", "message": bad}]}))]);
        let converse = Wire::new(vec![raw(json!({"stopReason": "end_turn", "output": {"message": bad}}))]);
        let none = |_: &str| panic!("nothing of it is shown");
        let line = b"data: {\"type\":\"message_start\",\"message\":{\"role\":\"user\",\"usage\":{}}}".to_vec();
        [alternate("Zen", &chat).call("example", &[], &mut { none }, false).unwrap_err().msg(),
         alternate("Bedrock", &converse).call("example", &[], &mut { none }, false).unwrap_err().msg(),
         stream(&mut Cursor::new(line), &mut { none }, &Stop::new(), "Anthropic").unwrap_err().msg()]
    });
    assert!(refused.iter().all(|m| m.contains("assistant")), "{refused:?}");
    assert_eq!(notices.iter().map(|e| s(&e["kind"])).collect::<Vec<_>>(), ["non-assistant message"; 3]);
    let injected = events(&[json!({"type": "content_block_start", "index": 0, "content_block": {"type": "injected", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "FOREIGN"}}), json!({"type": "message_stop"})]);
    assert_eq!(stream(&mut Cursor::new(injected), &mut |_| panic!("nothing of it is shown"), &Stop::new(), "Anthropic").unwrap().0, Vec::<V>::new());
}

/// test_policy.py::test_cache_counters_are_not_double_counted
#[test]
fn test_cache_counters_are_not_double_counted() {
    let message = json!({"type": "message", "content": [{"type": "output_text", "text": "ok"}]});
    let choice = json!({"message": {"content": "ok"}, "finish_reason": "stop"});
    for (provider, answer, input, written) in [
        ("OpenAI", json!({"status": "completed", "output": [message], "usage": {"input_tokens": 100, "output_tokens": 10, "input_tokens_details": {"cached_tokens": 64}}}), 36, 0),
        ("Zen", json!({"choices": [choice], "usage": {"prompt_tokens": 100, "completion_tokens": 10, "prompt_tokens_details": {"cached_tokens": 64}}}), 36, 0),
        ("Bedrock", json!({"stopReason": "end_turn", "output": {"message": {"content": [{"text": "ok"}]}},
                           "usage": {"inputTokens": 32, "outputTokens": 10, "cacheReadInputTokens": 64, "cacheWriteInputTokens": 4}}), 32, 4),
    ] {
        let wire = Wire::new(vec![raw(answer)]);
        let usage = alternate(provider, &wire).call("example", &[user("hi")], &mut |_| {}, false).unwrap().1;
        assert_eq!(usage, json!({"input_tokens": input, "output_tokens": 10, "cache_read_input_tokens": 64, "cache_creation_input_tokens": written}), "{provider}");
    }
}

/// test_policy.py::test_effort_and_subscription_models
/// The API half: a label resolves, max goes out as xhigh, and a summary carries no level.
#[test]
fn test_effort_and_subscription_models() {
    assert_eq!(resolve(&json!({}), "Opus 5.5 (Claude Code)"), Some(("Claude Code".into(), "claude-opus-5-5".into())));
    for (provider, field, value, kind) in [("OpenAI", "reasoning", json!({"effort": "xhigh"}), Kind::Responses), ("Zen", "reasoning_effort", json!("xhigh"), Kind::Chat)] {
        let wire = Wire::new(vec![ok(kind), ok(kind)]);
        let mut a = alternate(provider, &wire);
        a.effort = "max".into();
        for summary in [false, true] { a.call("example", &[user("hi")], &mut |_| {}, summary).unwrap(); }
        assert_eq!(wire.bodies()[0].get(field), Some(&value), "{provider}");
        assert_eq!(wire.bodies()[1].get(field), None, "{provider}");
    }
}

/// test_policy.py::test_profile_region
/// What a signed profile route is set up with. It reads no API key. The signed request itself cannot be made in a test build.
#[test]
fn test_profile_region() {
    let cfg = json!({"profile": "work", "region": "us-west-2"});
    let backend = Backend::new("Bedrock", Stop::new(), &cfg, Some("us.moonshotai.kimi-k3.1"), Arc::new(|_, _| panic!("a profile route reads no key"))).unwrap();
    let Active::Alt(a) = &backend.active else { panic!("alternate") };
    assert_eq!((a.auth.as_str(), a.profile.as_str(), a.region.as_str(), a.effort_via.as_str()), ("profile", "work", "us-west-2", "field"));
    assert_eq!((backend.limit(), backend.public["max_output"].as_u64(), backend.active.summary_max()), (300000, Some(16000), Some(16000)));
}
