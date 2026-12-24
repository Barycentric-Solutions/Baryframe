//! Native Codex app-server adapter. Bound, resumable threads and process-local shell answers.
use crate::{codex_continuity::{step, Event, Outcome, ThreadState}, codex_metadata::metadata_event,
    err, organic, provider::Native, Fail, Result, Stop, V};
use serde_json::json;
use std::{collections::HashSet, path::{Path, PathBuf}, time::{Duration, Instant}};

const SETUP: Duration = Duration::from_secs(45);
#[cfg(windows)]
const MAX_FRAME: usize = 4 * 1024 * 1024;

pub(crate) trait Wire: Send {
    fn running(&mut self)->bool {false}
    fn exit_code(&mut self)->Option<i32> {None}
    /// Replace the discovery process with one that disables its enabled extensions. Never start a thread on discovery.
    fn restrict(&mut self, _switches:&[String])->Result<()> {
        err("Codex cannot switch off its extensions. No thread was started.")
    }
    fn send(&mut self, value: V, deadline: Instant, stop: &Stop) -> Result<()>;
    fn recv(&mut self, deadline: Instant, stop: &Stop) -> Result<V>;
    /// Frames that have already arrived, without waiting for more. Only for counting what a failed step used.
    fn drain(&mut self)->Vec<V> {vec![]}
}
/// native.waiting: the texts and the error flag that answer a harness's waiting shell call, or None when the new messages
/// are not its result. Anything behind the result, a meter line, the owner's next words or a handoff instruction, goes with it.
pub(crate) fn waiting(new:&[V],call:&str)->Option<(Vec<V>,bool)> {
    if new.iter().any(|m|m["role"]!="user") {return None}
    let blocks:Vec<&V>=new.iter().map(|m|m["content"].as_array()).collect::<Option<Vec<_>>>()?.into_iter().flatten().collect();
    let (first,rest)=blocks.split_first()?;
    let said:Vec<V>=std::iter::once(&first["content"]).chain(rest.iter().map(|b|&b["text"])).cloned().collect();
    (first["type"]=="tool_result" && first["tool_use_id"]==call && rest.iter().all(|b|b["type"]=="text") && said.iter().all(V::is_string))
        .then(||(said,crate::truthy(&first["is_error"])))
}

/// native.Signed.turn: what a step stripped is named to the owner, each kind once. Returns whether that ends the saved
/// conversation. Logging a strip and ending the conversation are separate: a timing field is logged and the conversation goes
/// on. Anything unknown may still be in the harness's own copy, so only the clean ledger can seed the next one. The step
/// itself stands either way.
pub(crate) fn stripped(route:&str,before:usize,noted:&mut HashSet<(String,bool)>,tell:&mut dyn FnMut(String))->bool {
    let mut lost=false;
    for notice in organic::since(before) {
        let (kind,keep)=(crate::s(&notice["kind"]).to_string(),notice["keep"]==true);
        lost|=!keep;
        let words=format!("{route}: {kind} stripped; native resume {}.",if keep {"kept"} else {"invalidated"});
        if noted.insert((kind,keep)) {tell(words)}
    }
    lost
}

/// What a pipe says when the process at its other end is gone.
pub(crate) const PIPE_GONE:[&str;3]=["Native CLI closed its pipe.","Native CLI write pipe is busy or closed.","Native CLI refused a write."];
/// codex_cli.GONE
const GONE:&str="Codex closed before the turn finished. Type /codex to check the sign-in. The next turn will rebuild from FreeHand history.";
/// native.gone: the words, and the exit code of a process that ends within 0.2 seconds.
pub(crate) fn gone(words:&str,wire:&mut dyn Wire)->String {
    let until=Instant::now()+Duration::from_millis(200);
    loop {
        // In this order: a process that ends between the two reads has its code by the second.
        let running=wire.running();
        // Windows exit codes are unsigned, and Python prints them so.
        if let Some(code)=wire.exit_code() {return format!("{words} (exit {})",code as u32)}
        if !running || Instant::now()>=until {return words.into()}
        std::thread::sleep(Duration::from_millis(10));
    }
}

const OFF: &[&str] = &[
    "shell_tool","unified_exec","unified_exec_tty","code_mode_host","apps","plugins","remote_plugin","plugin_sharing","browser_use",
    "browser_use_external","browser_use_full_cdp_access","browser_annotation_api","computer_use","view_image","image_generation",
    "goals","defer_goal_tools","sleep_tool","multi_agent","multi_agent_v2","hooks","tool_suggest","memories","in_app_browser",
    "in_app_chat","in_app_dictation","in_app_local_automation","in_app_voice","tool_call_mcp_elicitation",
    "skill_mcp_dependency_install","workspace_dependencies","pets","pets_creation",
];
const CORE: &[&str] = &["shell_tool","apps","plugins","computer_use","browser_use","multi_agent_v2"];

/// Only negative controls are synthesized, never paths, command strings, endpoints or credential fields.
/// Server names become TOML keys. Skill names are values, so quote them independently.
fn disable_extensions(cfg:&V, listed:&V) -> Result<Vec<String>> {
    let mut settings = Vec::new();
    if cfg["web_search"] != "disabled" || cfg.get("model_provider").is_some_and(|v| !v.is_null() && v!="openai")
        || cfg.get("notify").is_some_and(|v| !v.is_null() && !empty_list(v)) {
        return err("Codex provider, search or notification isolation could not be verified.")
    }
    if let Some(servers)=cfg.get("mcp_servers") {
        let servers=servers.as_object().ok_or_else(||Fail::Error("Invalid Codex MCP server list.".into()))?;
        for (name,entry) in servers {
            if entry["enabled"]==false {continue}
            if !entry.is_object() || name.is_empty() || name.len()>64 ||
                !name.bytes().all(|b|b.is_ascii_alphanumeric() || matches!(b,b'_'|b'-')) {
                return err("Codex reported an MCP server that cannot be disabled safely. No thread started.")
            }
            settings.push(format!("mcp_servers.{name}.enabled=false"));
        }
    }
    let invalid=||Fail::Error("Codex host skills could not be verified off.".into());
    let rows=listed["data"].as_array().filter(|xs|!xs.is_empty()).ok_or_else(invalid)?;
    let mut names=std::collections::BTreeSet::new();
    for row in rows {
        if row.get("errors").is_some_and(|x|!empty_list(x)) { return Err(invalid()) }
        for skill in row["skills"].as_array().ok_or_else(invalid)? {
            if skill["enabled"]==false {continue}
            let name=ident(&skill["name"]).ok_or_else(invalid)?;
            names.insert(format!("{{name={},enabled=false}}",json!(name)));
        }
    }
    if !names.is_empty(){settings.push(format!("skills.config=[{}]",names.into_iter().collect::<Vec<_>>().join(",")))}
    if settings.iter().map(String::len).sum::<usize>()>16000 {return err("Too many Codex extensions to switch off safely. No thread started.")}
    Ok(settings)
}

/// The signed-in client's own nonsecret catalog remains the authority for slugs and limits.
/// Avoid offering a native patch, agent, Code Mode or shell in addition to the one dynamic guest tool.
#[cfg(any(windows,test))]
fn direct_catalog(raw:&[u8])->Result<V> {
    let invalid=||Fail::Error("Codex needs a valid local model list. Open Codex and refresh /codex first.".into());
    let mut value:V=serde_json::from_slice(raw).map_err(|_|invalid())?;
    let mut models=value["models"].take();
    let rows=models.as_array_mut().filter(|xs|!xs.is_empty() && xs.len()<=1000).ok_or_else(invalid)?;
    let mut slugs=std::collections::HashSet::new();
    for row in rows {
        let slug=ident(&row["slug"]).ok_or_else(invalid)?;
        if !slugs.insert(slug.to_owned()){return Err(invalid())}
        row["tool_mode"]=json!("direct");
        row["shell_type"]=json!("disabled");
        row["apply_patch_tool_type"]=V::Null;
        row["multi_agent_version"]=V::Null;
        row["experimental_supported_tools"]=json!([]);
        row["supports_parallel_tool_calls"]=json!(false);
        row["supports_search_tool"]=json!(false);
    }
    Ok(json!({"models":models}))
}

fn keys(v: &V, allowed: &[&str]) -> bool {
    v.as_object().is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
}
fn ident(v: &V) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty() && s.len() <= 160 && !s.chars().any(char::is_control))
}
fn rpc_id(v: &V) -> bool { v.is_u64() || ident(v).is_some() }
fn empty_list(v: &V) -> bool { v.as_array().is_some_and(Vec::is_empty) }
fn before(deadline: Instant, stop: &Stop) -> Result<()> {
    if stop.is_set() { return Err(Fail::Stopped) }
    if Instant::now() >= deadline { return Err(Fail::Timeout("Native CLI response deadline exceeded.".into())) }
    Ok(())
}
const KIND:&str="rust-codex-1";
const LEGACY_VERSION:&str="0.179.0-alpha.5.1";
const STABLE_VERSION:&str="0.179.0";
const SCHEMA_0180_PREVIEW:&str="0.180.0-alpha.5";
// Exact 0.180.0-alpha.5.1 exported 501 schema files byte-identical to admitted .5. Runtime gates unchanged.
const SCHEMA_0180_PREVIEW_PATCH:&str="0.180.0-alpha.5.1";
// Both profiles use the strict announced-tool, first-party, locked-permissions and usage checks.
// A version that has not been explicitly admitted never falls through to the legacy profile.
fn strict_profile(version:Option<&str>)->bool {
    matches!(version, Some(STABLE_VERSION | SCHEMA_0180_PREVIEW | SCHEMA_0180_PREVIEW_PATCH))
}
fn schema_0180(version:Option<&str>)->bool { matches!(version,Some(SCHEMA_0180_PREVIEW | SCHEMA_0180_PREVIEW_PATCH)) }
fn verified_version(agent: &str) -> Option<&'static str> {
    let (_, version) = agent.split_ascii_whitespace().next()?.rsplit_once('/')?;
    match version {
        LEGACY_VERSION => Some(LEGACY_VERSION),
        STABLE_VERSION => Some(STABLE_VERSION),
        SCHEMA_0180_PREVIEW => Some(SCHEMA_0180_PREVIEW),
        SCHEMA_0180_PREVIEW_PATCH => Some(SCHEMA_0180_PREVIEW_PATCH),
        _ => None,
    }
}
/// A client's version for a refusal, with a space before it. Nothing when what it printed is not one.
pub(crate) fn named(version:&str)->String {
    let plain=version.len()<=40 && version.starts_with(|c:char|c.is_ascii_digit()) && version.contains('.')
        && version.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'-'|b'+'));
    if plain {format!(" {version}")} else {String::new()}
}
// Codex 0.179.0 emits these id-less diagnostics during startup. Reject
// other warnings, remote states, or identity changes instead of widening RPC handling.
fn stable_startup_notice(v:&V) -> bool {
    if v.get("id").is_some() { return false }
    let p=&v["params"];
    match v["method"].as_str() {
        Some("configWarning") => keys(p,&["summary","details"]) && p["details"].is_null() && ignored_settings(&p["summary"]),
        Some("remoteControl/status/changed") => keys(p,&["status","serverName","installationId","environmentId"])
            && p["status"]=="disabled" && p["environmentId"].is_null()
            && ident(&p["serverName"]).is_some() && ident(&p["installationId"]).is_some(),
        // This notification grants nothing: account/read must still confirm a ChatGPT sign-in.
        Some("account/updated") => metadata_event(v,"startup",None,true)==Some(Event::SafeNotice),
        _ => false,
    }
}
/// Codex names the settings it does not know in the owner's own config.toml (its strict_config.rs), and says so again for every
/// thread. Nothing is taken from it. It lists three, sorted by where they stand, and counts the rest: a switch this app gave
/// ("session-flags") or a managed requirement would stand before "user", so it cannot be among those only counted.
fn ignored_settings(said:&V) -> bool {
    let mut lines=crate::s(said).lines();
    let Some(n)=lines.next().and_then(|l|l.strip_prefix("Codex is ignoring ")?.strip_suffix(" Check for typos or deprecated settings."))
        .and_then(|l|l.strip_suffix(" unrecognized configuration setting.").or_else(||l.strip_suffix(" unrecognized configuration settings.")))
        .and_then(|n|n.parse::<usize>().ok()) else {return false};
    let (shown,more):(Vec<&str>,Vec<&str>)=lines.partition(|l|l.starts_with("  user (") && l.contains(": `") && l.contains("` is ignored."));
    n>0 && shown.len()==n.min(3) && if n>3 {more==[format!("  ... and {} more ignored settings.",n-3)]} else {more.is_empty()}
}
/// The name of an event, for the owner. Never what it holds.
fn named_event(v:&V) -> &str {
    v["method"].as_str().filter(|m|!m.is_empty() && m.len()<=60 && m.bytes().all(|b|b.is_ascii_alphanumeric() || b"/_-.".contains(&b)))
        .unwrap_or("an event without a name")
}
fn digest(rows:&[V])->String {
    crate::guest::sha256_hex(crate::dumps(&json!(rows)).as_bytes())
}
/// The ledger still begins, word for word, with what this thread was given, and has only new user messages behind it.
fn kept(cursor:&V, binding:&str, rows:&[V])->Option<(String,usize)> {
    let id=ident(&cursor["id"])?;
    let n=usize::try_from(cursor["count"].as_u64()?).ok()?;
    if cursor["kind"]!=KIND || cursor["binding"]!=binding || n==0 || n>=rows.len() || rows[n-1]["role"]!="assistant"
        || cursor["prefix"]!=digest(&rows[..n]) || rows[n..].iter().any(|m|m["role"]!="user") {return None}
    Some((id.into(),n))
}
/// A thread that a new process can open. With a shell call waiting it is not one: only the process that made the call can
/// take its result (native.Signed.turn).
fn resume(cursor:&V, binding:&str, rows:&[V])->Option<(String,usize)> {
    if cursor.get("pending").is_some() {return None}
    kept(cursor,binding,rows)
}
/// native.REBUILD: what goes before committed history that is not plain owner text, for Codex and Claude Code alike.
pub(crate) const REBUILD: &str = "The conversation so far, as JSON. Continue it as the assistant.\n";
fn prompt(rows:&[V])->Result<String>{
    let mut texts=Vec::new();
    for row in rows {
        if row["role"]!="user" || !row["content"].as_array().is_some_and(|bs|
            bs.iter().all(|b|b["type"]=="text" && b["text"].is_string())) {
            let data=serde_json::to_string(rows).map_err(|_|Fail::Error("Could not encode committed history.".into()))?;
            return Ok(format!("{REBUILD}{}",data.replace('@',"\\u0040")));
        }
        texts.extend(crate::arr(&row["content"]).iter().map(|b|crate::s(&b["text"])));
    }
    let text=texts.join("\n\n");
    if text.trim().is_empty(){return err("Codex requires a nonempty prompt.")}
    Ok(text)
}

fn locked_permissions(v: &V) -> bool {
    v["approvalPolicy"] == "never" && v["sandbox"]["type"] == "readOnly" && v["sandbox"]["networkAccess"] == false
}

struct Pending { rpc: V, call: String }
/// The stable wire announces a call before its RPC and echoes the result afterwards.
/// These must describe one and the same guest operation. Never return structured content.
struct Announced { item: V, answer: Option<V> }
fn stable_usage(p:&V, version:Option<&str>) -> Option<String> {
    let t=&p["tokenUsage"];
    let names=["totalTokens","inputTokens","cachedInputTokens","cacheWriteInputTokens","outputTokens","reasoningOutputTokens"];
    if !keys(p,&["threadId","turnId","tokenUsage"]) || !keys(t,&["total","last","modelContextWindow"])
        || !t["modelContextWindow"].is_null() && !t["modelContextWindow"].is_u64()
        || ![&t["total"], &t["last"]].into_iter().all(|row| keys(row,&names) && names.iter().all(|k|row[*k].is_u64() || (schema_0180(version) && *k=="cacheWriteInputTokens" && row.get(*k).is_none()))) {return None}
    Some(crate::guest::sha256_hex(crate::dumps(p).as_bytes()))
}
struct Connection {
    wire: Box<dyn Wire>, counter: u64, thread: String, turn: String, pending: Option<Pending>,
    seen: std::collections::HashSet<String>,
    fresh:[u64;4], idle:Duration, state: ThreadState, stop: Stop, verified_account: bool, window: Option<u64>,
    version: Option<&'static str>,
    /// The calls Codex has announced and not finished. A reply with two calls has both here before the first is answered.
    announced:Vec<Announced>, last_usage:Option<String>, cold_usage:Option<String>,
    plain: bool,
    /// What the thread was opened with, and Conversation.odd: the events already put on record.
    model: String, odd: HashSet<String>,
}
impl Connection {
    fn new(wire: Box<dyn Wire>, stop: Stop) -> Self {
        Self { wire, counter: 0, thread: String::new(), turn: String::new(), pending: None, seen: Default::default(),
            fresh:[0;4],idle:SETUP, state: ThreadState::Live, stop, verified_account: false, window: None, version: None, plain:false,
            announced:vec![],last_usage:None,cold_usage:None,model:String::new(),odd:Default::default() }
    }
    fn record(&mut self, event: Event) -> Result<()> {
        let (s, output) = step(self.state, event);
        self.state = s;
        match output {
            Outcome::Keep => Ok(()),
            Outcome::Retire => err("Codex sent unverified metadata; the native thread was retired."),
            Outcome::Reject => err("Codex sent a blocked or unsupported event; the native thread was closed."),
        }
    }
    /// Conversation.listen: an event that is left out. It is put on record once, the turn goes on, and the thread is not used again.
    fn leave_out(&mut self,name:&str,p:&V) {
        if self.odd.insert(name.into()) {organic::drop("Codex",&format!("event {name}"),p,false)}
    }
    /// Conversation.lifecycle: what Codex says beside a turn, while the turn starts or runs. True when nothing more is to be done with
    /// it. An event that is not named here is not one of these. What Codex asks of this app never gets here: receive answers it.
    fn aside(&mut self,v:&V,of_thread:bool)->Result<bool> {
        let (name,p)=(named_event(v),&v["params"]);
        if !of_thread && p.get("threadId").is_some() {return Ok(false)}
        match name {
            "thread/status/changed" if of_thread && keys(p,&["threadId","status"]) && keys(&p["status"],&["type","activeFlags"])
                && matches!(p["status"]["type"].as_str(),Some("active"|"idle"|"systemError"))
                && (p["status"]["activeFlags"].is_null() || empty_list(&p["status"]["activeFlags"])) => {}
            "thread/readState/changed" if of_thread && keys(p,&["threadId","readState"]) && p["readState"]["revision"].is_string() => {}
            // With the first turn of every process. It has to repeat what this app asked for.
            "thread/settings/updated" if of_thread && keys(p,&["threadId","threadSettings"]) => {
                let set=&p["threadSettings"];
                if set["model"]!=self.model || set["modelProvider"]!="openai" || set["approvalPolicy"]!="never"
                    || set["sandboxPolicy"]["type"]!="readOnly" || set["sandboxPolicy"]["networkAccess"]!=false {
                    return err("Codex changed the thread's model or its read-only, no-network limits. The turn was stopped.")
                }
            }
            "warning" if of_thread && keys(p,&["threadId","message"]) => if !ignored_settings(&p["message"]) {self.leave_out(name,p)},
            // A connection that is tried again, or why the turn is about to fail. The turn's own end says which.
            "error" if of_thread && keys(p,&["threadId","turnId","error","willRetry"]) && p["turnId"]==self.turn => self.leave_out(name,p),
            "deprecationNotice" | "configWarning" if keys(p,&["summary","details","path","range"]) => self.leave_out(name,p),
            // A skill file on this PC was edited. The next process switches off every skill it finds, this one too.
            "skills/changed" if keys(p,&[]) => self.leave_out(name,p),
            _ => return Ok(false)
        }
        Ok(true)
    }
    fn io_fail(&mut self, e: Fail) -> Fail {
        match e {
            Fail::Error(s) if PIPE_GONE.contains(&s.as_str()) => Fail::Error(gone(GONE, &mut *self.wire)),
            other => other,
        }
    }
    fn send(&mut self, value: V, deadline: Instant) -> Result<()> {
        let sent = self.wire.send(value, deadline, &self.stop);
        sent.map_err(|e| self.io_fail(e))
    }
    /// A negative response is not permission to continue. Terminate this connection even if the write fails.
    fn decline(&mut self,id:&V,method:&str,deadline:Instant) {
        self.state=ThreadState::Retired;
        if !rpc_id(id){return}
        let denied=match method {
            "item/commandExecution/requestApproval"|"item/fileChange/requestApproval"=>json!({"decision":"cancel"}),
            "item/permissions/requestApproval"=>json!({"permissions":{}}),
            "item/tool/requestUserInput"=>json!({"answers":{}}),
            "mcpServer/elicitation/request"=>json!({"action":"cancel"}),
            "item/tool/call"=>json!({"success":false,"errorMessage":"Not available."}),
            "applyPatchApproval"|"execCommandApproval"=>json!({"decision":"abort"}),
            _=>V::Null,
        };
        let message=if denied.is_null(){json!({"id":id,"error":{"code":-32601,"message":"Not available."}})}
            else{json!({"id":id,"result":denied})};
        let _=self.send(message,deadline.min(Instant::now()+Duration::from_secs(1)));
    }
    fn receive(&mut self, deadline: Instant, listening: bool) -> Result<V> {
        loop {
            before(deadline, &self.stop)?;
            let got = self.wire.recv(deadline, &self.stop);
            let v = got.map_err(|e| self.io_fail(e))?;
            if !keys(&v, &["method","id","params","result","error","jsonrpc","emittedAtMs"])
                || v.get("jsonrpc").is_some_and(|v| v != "2.0")
                || v.get("emittedAtMs").is_some_and(|x| !x.is_u64()) { return err("Unsupported Codex frame."); }
            if v.get("method").is_some() && (v.get("error").is_some() || v.get("result").is_some())
                || v.get("method").is_none() && v.get("params").is_some() {
                return err("Ambiguous Codex frame.");
            }
            if strict_profile(self.version) && self.thread.is_empty() && stable_startup_notice(&v) {continue}
            if let (Some(id),Some(method))=(v.get("id"),v["method"].as_str()) {
                if method!="item/tool/call" || self.plain || self.turn.is_empty() {
                    self.decline(id,method,deadline);
                    if self.plain && method=="item/tool/call" {return err("Codex called a tool in a plain-text turn. No command ran.")}
                    return err("Codex asked for host access. Baryframe stopped the session.")
                }
            }
            let active = (listening && strict_profile(self.version)).then_some(self.turn.as_str());
            if let Some(event) = metadata_event(&v, &self.thread, active, self.verified_account) {
                let outcome = self.record(event);
                if outcome.is_err() && v["method"] == "turn/moderationMetadata" {
                    return err("Codex safety report (turn/moderationMetadata) was blocked or could not be verified. The native thread was closed.");
                }
                outcome?;
                continue;
            }
            return Ok(v);
        }
    }
    fn rpc(&mut self, method: &str, params: V) -> Result<(V, Vec<V>)> {
        // codex_cli.py: 120 seconds to start a thread or open it again, 45 for anything else.
        let deadline = Instant::now() + if matches!(method,"thread/start"|"thread/resume") {Duration::from_secs(120)} else {SETUP};
        self.counter = self.counter.checked_add(1).ok_or_else(|| Fail::Error("Codex request counter exhausted.".into()))?;
        let id = self.counter;
        self.send(json!({"id":id,"method":method,"params":params}), deadline)?;
        let mut early = Vec::new();
        loop {
            let v = self.receive(deadline, false)?;
            if v.get("method").is_none() && v["id"] == id {
                if let Some(e)=v.get("error") {
                    // Never retry arbitrary setup, policy, auth or turn failures.
                    if method=="thread/resume" && early.is_empty() && v.get("result").is_none()
                        && keys(e,&["code","message"]) && e["code"].is_i64()
                        && ["no rollout found for thread","thread id not found","thread not found"].iter()
                            .any(|m| crate::s(&e["message"]).to_ascii_lowercase()==*m ||
                                crate::s(&e["message"]).to_ascii_lowercase()==format!("{m}: {}",crate::s(&params["threadId"]).to_ascii_lowercase()))
                            || (method=="thread/resume" && early.is_empty() && v.get("result").is_none()
                                && keys(e,&["code","message"]) && e["code"].is_i64()
                                && crate::s(&e["message"]).to_ascii_lowercase()==format!("no rollout found for thread id {}",crate::s(&params["threadId"]).to_ascii_lowercase())) {
                        return Ok((V::Null,early));
                    }
                    let said = crate::s(&e["message"]);
                    // codex_cli.py:222: the provider's own message, or this sentence when it sent none.
                    return err(if said.is_empty() { "Codex refused the request.".to_string() } else { crate::cut(&said, 300) });
                }
                if !v["result"].is_object() { return err("Codex returned a malformed result."); }
                return Ok((v["result"].clone(), early));
            }
            if method=="turn/start" && self.turn.is_empty() && v["method"]=="thread/started" && v.get("id").is_none() {
                self.thread_started(&v["params"])?;
                continue
            }
            // What a thread's start or the turn before left in the pipe is read here. A reopened thread sends its own before the answer.
            if matches!(method,"turn/start"|"thread/resume") && self.aside(&v,v["params"]["threadId"]==params["threadId"])? {continue}
            // A cold stable client can repeat the exact last token report as the next turn starts.
            // Require its digest and both old IDs and consume the replay once, without crediting it twice.
            if method=="turn/start" && strict_profile(self.version) && self.verified_account
                && v["method"]=="thread/tokenUsage/updated" && v.get("id").is_none() && self.cold_usage.is_some()
                && !self.turn.is_empty() && v["params"]["turnId"]==self.turn && v["params"]["threadId"]==self.thread
                && stable_usage(&v["params"],self.version)==self.cold_usage { self.cold_usage=None;continue }
            // Only validated after the corresponding thread/turn id comes back.
            let expected = match method { "thread/start" | "thread/resume" => "thread/started", "turn/start" => "turn/started", _ => "" };
            if v["method"] != expected || v.get("id").is_some() || !early.is_empty() {
                // Codex's own words about its setup are the owner's to read, and to put right.
                let words=[&v["params"]["summary"],&v["params"]["message"]].into_iter().find_map(|w|w.as_str()?.lines().next()).unwrap_or("");
                return err(format!("Codex sent {} while it started, which Baryframe does not accept. No command ran.{}",named_event(&v),
                    if words.is_empty() {String::new()} else {format!(" It says: {}",crate::cut(words,200))}));
            }
            early.push(v);
        }
    }
    fn hello(&mut self) -> Result<()> {
        if self.version.is_some() { return Ok(()) }
        let (hi, _) = self.rpc("initialize", json!({"clientInfo":{"name":"baryframe","title":"Baryframe","version":"0.1.0"},
            "capabilities":{"experimentalApi":true,"optOutNotificationMethods":["account/rateLimits/updated"]}}))?;
        // Permit only exact builds; independent runtime checks of confinement remain mandatory.
        let agent = hi["userAgent"].as_str().unwrap_or("");
        let version = verified_version(agent).ok_or_else(|| {
            let said = agent.split_ascii_whitespace().next().and_then(|a|a.rsplit_once('/')).map_or("",|(_,v)|v);
            Fail::Error(format!("Codex{} has not been verified with Baryframe, which works with {STABLE_VERSION}, {LEGACY_VERSION}, {SCHEMA_0180_PREVIEW}, and {SCHEMA_0180_PREVIEW_PATCH}. \
                Set codex_exe in Settings to a copy of one of them.", named(said)))
        })?;
        self.send(json!({"method":"initialized"}), Instant::now() + SETUP)?;
        self.version = Some(version);
        Ok(())
    }
    fn signed_in(&mut self) -> Result<()> {
        let (account, _) = self.rpc("account/read", json!({"refreshToken":false}))?;
        if account["account"]["type"] != "chatgpt" { return err("Sign in to Codex with ChatGPT first."); }
        self.verified_account = true;
        Ok(())
    }
    fn models(&mut self) -> Result<serde_json::Map<String,V>> {
        self.hello()?;
        self.signed_in()?;
        let mut rows=serde_json::Map::new();
        let mut cursor=V::Null;
        let mut used=std::collections::HashSet::new();
        for _ in 0..20 {
            let (page,_)=self.rpc("model/list",if cursor.is_null(){json!({})}else{json!({"cursor":cursor})})?;
            for row in page["data"].as_array().ok_or_else(||Fail::Error("Invalid Codex model list.".into()))? {
                if row["hidden"]!=false { continue }
                let Some(id)=row["model"].as_str().filter(|id| crate::catalog::model_ok(id)) else { continue };
                let levels:Vec<&str>=row["supportedReasoningEfforts"].as_array().into_iter().flatten().filter_map(|e|
                    e["reasoningEffort"].as_str().filter(|effort| ["none","minimal","low","medium","high","xhigh","max"].contains(effort))).collect();
                rows.insert(id.into(),json!({"efforts":levels,"reasoning":true}));
                if rows.len()>1000 { return err("Codex model list exceeds the supported size."); }
            }
            cursor=page["nextCursor"].clone();
            if cursor.is_null() { return Ok(rows) }
            let value=cursor.as_str().filter(|v| !v.is_empty()&&v.len()<=512).ok_or_else(||Fail::Error("Invalid Codex model cursor.".into()))?;
            if !used.insert(value.to_string()) { return err("Repeated Codex model cursor."); }
        }
        err("Codex model list exceeds the page limit.")
    }
    fn setup(&mut self, path: &Path, model: &str, system: &str, sid:Option<&str>) -> Result<bool> {
        self.open(path, model, system, sid, false)
    }
    fn controls(&mut self, path:&Path) -> Result<Vec<String>> {
        self.hello()?;
        let mut listed = std::collections::HashSet::new();
        let mut cursor = V::Null;
        for _ in 0..20 {
            let (page, _) = self.rpc("experimentalFeature/list", if cursor.is_null() { json!({}) } else { json!({"cursor":cursor}) })?;
            let data = page["data"].as_array().ok_or_else(|| Fail::Error("Codex did not report feature controls.".into()))?;
            for f in data {
                let n = ident(&f["name"]).ok_or_else(|| Fail::Error("Invalid Codex feature.".into()))?;
                let enabled = f["enabled"].as_bool().ok_or_else(|| Fail::Error("Invalid Codex feature state.".into()))?;
                // Codex 0.177 and later report unified_exec on whatever they are told. Without shell_tool it adds no command tool.
                let must = (OFF.contains(&n) && n!="unified_exec") || n=="remote_control";
                if !listed.insert(n.to_string()) || (enabled && must) { return err("Codex retained a restricted feature."); }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() { break }
            if ident(&cursor).is_none() { return err("Invalid Codex feature cursor."); }
        }
        if !cursor.is_null() || CORE.iter().any(|n| !listed.contains(*n)) { return err("Codex feature controls could not be verified."); }
        let (cfg, _) = self.rpc("config/read", json!({}))?;
        let (skills, _) = self.rpc("skills/list", json!({"cwds":[path]}))?;
        disable_extensions(&cfg["config"],&skills)
    }
    /// Conversation.open: a saved thread is given the shell; an ephemeral one (codex_cli.once) answers in plain text only
    /// and is not saved. Both are checked for the same confinement, sign-in and locked permissions.
    fn open(&mut self, path: &Path, model: &str, system: &str, sid:Option<&str>, ephemeral: bool) -> Result<bool> {
        let settings=self.controls(path)?;
        if !settings.is_empty() {
            let pinned=self.version;
            self.wire.restrict(&settings)?;
            self.version=None;
            self.verified_account=false;
            self.counter=0;
            self.hello()?;
            if self.version!=pinned || !self.controls(path)?.is_empty() {
                return err("Codex did not confirm that all MCP servers and skills were disabled. No thread started.");
            }
        }
        self.signed_in()?;
        self.plain=ephemeral;
        self.model=model.into();
        let tool: V = serde_json::from_str(crate::site::tool(system)).map_err(|_| Fail::Error("Invalid Baryframe tool specification.".into()))?;
        let mut params=json!({"model":model,"cwd":path,"approvalPolicy":"never","sandbox":"read-only",
            "baseInstructions":system});
        let method=if let Some(id)=sid {
            params["threadId"]=json!(id);
            params["excludeTurns"]=json!(true);
            "thread/resume"
        }else{
            params["allowProviderModelFallback"]=json!(false);
            params["ephemeral"]=json!(ephemeral);
            if !ephemeral {
                params["dynamicTools"]=json!([{"type":"function","name":"shell","description":tool["description"],
                    "inputSchema":tool["input_schema"]}]);
            }
            "thread/start"
        };
        let (thread,early)=self.rpc(method,params)?;
        if thread.is_null() && sid.is_some(){return Ok(false)}
        if !thread["security"].is_null() || !thread["thread"]["moderation"].is_null() || thread["model"]!=model || thread["thread"].get("turns").is_some_and(|v|!empty_list(v))
            || (!ephemeral && thread["thread"]["ephemeral"]==true) || !thread["moderation"].is_null() {
            return err("Codex returned unexpected thread settings or history.");
        }
        if !locked_permissions(&thread) { return err("Codex did not confirm the required read-only, no-network thread."); }
        if !empty_list(&thread["instructionSources"]) {
            return err(match thread["instructionSources"][0].as_str() {
                Some(file) => format!("Codex adds your instruction file {file} to every chat and has no setting to leave it out. FreeHand did not start the session. Rename the file, or move what it says to instructions in Settings."),
                None => "Codex did not confirm that it adds no instruction file. No thread started.".into(),
            })
        }
        if strict_profile(self.version) && (thread["modelProvider"]!="openai" || thread["thread"]["modelProvider"]!="openai"
            || thread["thread"]["ephemeral"]!=ephemeral || !thread["thread"]["security"].is_null()) {
            return err("Codex did not confirm the selected first-party route and session type.")
        }
        self.thread = ident(&thread["thread"]["id"]).ok_or_else(|| Fail::Error("Codex returned no thread ID.".into()))?.into();
        if sid.is_some_and(|id|id!=self.thread){return err("Codex resumed a different thread. No command ran.")}
        for v in early { self.thread_started(&v["params"])?; }
        Ok(true)
    }
    fn thread_started(&self, p: &V) -> Result<()> {
        if !keys(p, &["thread"]) || p["thread"]["id"] != self.thread || !empty_list(&p["thread"]["turns"])
            || !p["thread"]["security"].is_null() || !p["thread"]["moderation"].is_null()
            || strict_profile(self.version) && (p["thread"]["modelProvider"]!="openai" || p["thread"]["ephemeral"]!=self.plain) {
            return err("Unexpected native thread-start metadata.");
        }
        Ok(())
    }
    fn start(&mut self, input: &str, effort: &str) -> Result<()> {
        self.fresh=[0;4];
        let mut p = json!({"threadId":self.thread,"input":[{"type":"text","text":input,"text_elements":[]}]});
        if !effort.is_empty() { p["effort"] = json!(effort); }
        let (v, early) = self.rpc("turn/start", p)?;
        self.cold_usage=None;
        self.last_usage=None;
        if v["turn"]["id"]==self.turn || !v["turn"]["moderation"].is_null() || !v["turn"]["security"].is_null(){
            return err("Codex returned an unsafe or repeated turn.");
        }
        self.turn = ident(&v["turn"]["id"]).ok_or_else(|| Fail::Error("Codex returned no turn ID.".into()))?.into();
        if v["turn"]["status"] != "inProgress" || !v["turn"]["error"].is_null() {
            return err("Codex did not start an unblocked turn.");
        }
        for frame in early { self.turn_started(&frame["params"])?; }
        Ok(())
    }
    fn turn_started(&self, p: &V) -> Result<()> {
        if !keys(p, &["threadId","turn"]) || p["threadId"] != self.thread || p["turn"]["id"] != self.turn
            || !p["turn"]["security"].is_null() || !p["turn"]["moderation"].is_null()
            || p["turn"]["status"] != "inProgress" || !p["turn"]["error"].is_null() || !empty_list(&p["turn"]["items"]) {
            return err("Unexpected native turn-start metadata.");
        }
        Ok(())
    }
    /// Conversation.answer: gives the waiting call its result, and with it whatever the ledger gained behind that result.
    fn answer(&mut self, said: Vec<V>, bad: bool, deadline: Instant) -> Result<()> {
        // What this sends begins a new count, even when the write fails.
        self.fresh=[0;4];
        let p = self.pending.take().ok_or_else(|| Fail::Error("No waiting Codex shell call.".into()))?;
        let items: Vec<V> = said.into_iter().map(|t| json!({"type":"inputText","text":t})).collect();
        let answer=json!({"contentItems":items,"success":!bad});
        if strict_profile(self.version) {
            let trace=self.announced.iter_mut().find(|t|t.item["id"]==p.call).ok_or_else(||Fail::Error("Missing Codex shell announcement.".into()))?;
            if trace.answer.is_some() {
                return err("Codex shell request changed before the guest result was committed.")
            }
            trace.answer=Some(answer.clone());
        }
        self.send(json!({"id":p.rpc,"result":answer}), deadline)
    }
    fn stable_item(&mut self,p:&V,start:bool)->Result<()> {
        let item=&p["item"];
        let invalid=||Fail::Error("Unmatched or unsupported Codex guest tool event.".into());
        if !self.verified_account || self.plain || self.state!=ThreadState::Live
            || !keys(item,&["type","id","namespace","tool","arguments","status","contentItems","success","durationMs","startedAtMs","completedAtMs"])
            || !item["startedAtMs"].is_u64() || (item.get("namespace")!=Some(&V::Null) && !(schema_0180(self.version) && item.get("namespace").is_none())) || item["tool"]!="shell" {return Err(invalid())}
        let id=ident(&item["id"]).ok_or_else(invalid)?;
        if start {
            if self.announced.iter().any(|t|t.item["id"]==id) || self.seen.contains(id) || !keys(p,&["threadId","turnId","item","startedAtMs"])
                || p["startedAtMs"]!=item["startedAtMs"] || item["status"]!="inProgress"
                || ["contentItems","success","durationMs","completedAtMs"].iter().any(|k|item.get(*k)!=Some(&V::Null)) {
                return Err(invalid())
            }
            self.announced.push(Announced{item:item.clone(),answer:None});
        }else{
            let at=self.announced.iter().position(|t|t.item["id"]==id).ok_or_else(invalid)?;
            let trace=self.announced.remove(at);
            let sent=trace.answer.ok_or_else(invalid)?;
            if !keys(p,&["threadId","turnId","item","contentTokenCount","completedAtMs"])
                || !p["contentTokenCount"].is_null() && !p["contentTokenCount"].is_u64()
                || !item["completedAtMs"].is_u64() || p["completedAtMs"]!=item["completedAtMs"] || !item["durationMs"].is_u64()
                || item["startedAtMs"]!=trace.item["startedAtMs"] || item["arguments"]!=trace.item["arguments"]
                || item["success"]!=sent["success"] || item["contentItems"]!=sent["contentItems"]
                || item["status"]!=(if sent["success"]==true {"completed"} else {"failed"}) {return Err(invalid())}
        }
        Ok(())
    }
    /// Adds one usage report to this step's count, and returns the tokens of the request it is about.
    fn count(&mut self,p:&V)->u64 {
        let last = &p["tokenUsage"]["last"];
        let cached = last["cachedInputTokens"].as_u64().unwrap_or(0);
        let amounts=[
            last["inputTokens"].as_u64().unwrap_or(0).saturating_sub(cached),
            last["outputTokens"].as_u64().unwrap_or(0),
            last["cacheWriteInputTokens"].as_u64().unwrap_or(0), cached,
        ];
        for (total,add) in self.fresh.iter_mut().zip(amounts){*total=total.saturating_add(add);}
        if let Some(w) = p["tokenUsage"]["modelContextWindow"].as_u64().filter(|x| (1024..=100_000_000).contains(x)) { self.window = Some(w) }
        amounts.into_iter().fold(0,u64::saturating_add)
    }
    /// native.Signed.turn, when a step failed or was stopped: the tokens already reported in it, and those in frames that
    /// had arrived and were not read yet (codex_cli.Conversation.reconcile). None when there are none.
    fn unreported(&mut self)->Option<V> {
        for v in self.wire.drain() {
            let p=&v["params"];
            if v["method"]=="thread/tokenUsage/updated" && keys(&v,&["method","params","jsonrpc","emittedAtMs"])
                && v.get("jsonrpc").is_none_or(|x|x=="2.0") && v.get("emittedAtMs").is_none_or(V::is_u64)
                && !self.turn.is_empty() && p["threadId"]==self.thread && p["turnId"]==self.turn
                && p.get("turn").is_none_or(|t|t.is_object() && t.get("id").is_none_or(|id|*id==self.turn))
                && (!strict_profile(self.version) || stable_usage(p,self.version).is_some()) {self.count(p);}
        }
        (self.fresh!=[0;4]).then(||meter(self.fresh))
    }
    #[cfg(test)]
    fn listen(&mut self, deadline: Instant) -> Result<(Vec<V>,V,String)> { self.listen_stream(deadline, &mut |_|{}) }
    fn listen_stream(&mut self, mut deadline:Instant, emit:&mut dyn FnMut(&str))->Result<(Vec<V>,V,String)> {
        let mut parts = Vec::new();
        let mut latest=0;
        let report=|usage:[u64;4],last:u64|{
            let mut value=meter(usage);
            if last>0 && last<usage.into_iter().fold(0,u64::saturating_add){value["context_tokens"]=json!(last)}
            value
        };
        loop {
            let v = self.receive(deadline, true)?;
            deadline=Instant::now()+self.idle;
            let p = &v["params"];
            if [p,&p["item"],&p["turn"],&p["thread"]].iter().any(|x| !x["moderation"].is_null() || !x["security"].is_null()) {
                return err("Codex returned a security or moderation event.");
            }
            let method = v["method"].as_str().unwrap_or("");
            if method == "thread/started" && v.get("id").is_none() { self.thread_started(p)?; continue }
            if self.aside(&v,p["threadId"]==self.thread)? {continue}
            let turn=p.get("turn");
            if p["threadId"] != self.thread || p.get("turnId").is_some_and(|id| *id != self.turn)
                || turn.is_some_and(|t| !t.is_object() || t.get("id").is_some_and(|id| *id != self.turn)) {
                // codex_cli.py logs the method name only, never the frame.
                organic::drop("Codex", "wrong thread or turn", &json!(method), false);
                return err("Codex returned data for another conversation or turn. No command ran.");
            }
            if method == "turn/started" && v.get("id").is_none() {
                if self.turn_started(p).is_err() {self.leave_out(method,p)}
                continue
            }
            if let Some(id) = v.get("id") {
                let format_ok=if strict_profile(self.version) {
                    p["supportedResultFormat"]=="structuredContent" && self.verified_account && (p.get("namespace")==Some(&V::Null) || schema_0180(self.version) && p.get("namespace").is_none())
                        && self.announced.iter().any(|t| t.answer.is_none() && t.item["id"]==p["callId"] && t.item["arguments"]==p["arguments"])
                } else {p["supportedResultFormat"].is_null()};
                if !rpc_id(id) || method != "item/tool/call" || p["turnId"] != self.turn || p["tool"] != "shell"
                    || !keys(p,&["threadId","turnId","callId","namespace","tool","arguments","supportedResultFormat"])
                    || !p["namespace"].is_null() || !format_ok || !p["arguments"].is_object() {
                    self.decline(id,method,deadline);
                    return err("Codex requested an unsupported tool. No command ran.");
                }
                let call = ident(&p["callId"]).ok_or_else(|| Fail::Error("Codex tool call has no valid id.".into()))?;
                if !self.seen.insert(call.to_string()) { return err("Codex repeated a shell call id. No command ran."); }
                let tool = organic::shell("Codex", &p["callId"], &p["tool"], &p["arguments"]).map_err(|_| Fail::Error("Unexpected or incomplete shell call. No command ran.".into()))?;
                self.record(Event::Bound)?;
                self.pending = Some(Pending { rpc:id.clone(), call:call.into() });
                parts.push(tool);
                return Ok((parts, report(self.fresh,latest), "tool_use".into()));
            }
            match method {
                "item/started" | "item/completed" => {
                    if p["turnId"] != self.turn { return err("Codex item has no matching turn."); }
                    let item = &p["item"];
                    match item["type"].as_str() {
                        Some("userMessage" | "reasoning") => {},
                        // Codex shortened its own copy of the chat. The chat keeps the whole of it, and the next step starts from that.
                        Some("contextCompaction") => if method=="item/completed" {
                            organic::drop("Codex","harness compaction",item,false);
                            self.odd.insert("harness compaction".into());
                        },
                        Some("dynamicToolCall") if strict_profile(self.version) => self.stable_item(p,method=="item/started")?,
                        Some("dynamicToolCall") if !self.plain && item["tool"] == "shell" && item["namespace"].is_null() => {},
                        Some("agentMessage") if item["moderation"].is_null() && item["questions"].is_null() && item["delivery"].is_null() => {
                            if method == "item/completed" {
                                if !organic::assistant("Codex", item) { continue }
                                organic::extras("Codex", item, &["type","id","role","text","phase","startedAtMs","completedAtMs"]);
                                let msg = item["text"].as_str().ok_or_else(|| Fail::Error("Invalid Codex text item.".into()))?;
                                if !msg.trim().is_empty() { parts.push(json!({"type":"text","text":msg})); }
                            }
                        }
                        _ => return err("Codex returned a moderated or unsupported item."),
                    }
                }
                "item/agentMessage/delta" if p["turnId"] == self.turn && p["delta"].is_string() => emit(crate::s(&p["delta"])),
                "item/reasoning/summaryPartAdded" | "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta"
                    if p["turnId"] == self.turn && keys(p,&["threadId","turnId","itemId","delta","summaryIndex","contentIndex"]) => {}
                "thread/tokenUsage/updated" if p["turnId"] == self.turn => {
                    if strict_profile(self.version) {
                        if self.announced.iter().any(|t|t.answer.is_some()) {return err("Codex did not finish the guest tool exchange.")}
                        self.last_usage=Some(stable_usage(p,self.version).ok_or_else(||Fail::Error("Unexpected Codex usage report.".into()))?);
                    }
                    latest=self.count(p);
                }
                "turn/completed" => {
                    if !self.announced.is_empty() || self.pending.is_some() {return err("Codex did not finish the guest tool exchange.")}
                    if p["turn"]["id"] != self.turn { return err("Codex did not complete an unblocked turn."); }
                    if p["turn"]["status"] != "completed" {
                        let why = p["turn"]["error"]["message"].as_str().filter(|s| !s.is_empty())
                            .or_else(|| p["turn"]["status"].as_str()).unwrap_or("");
                        return err(format!("Codex failed. {} Check /codex, model access, effort and plan limits. The next turn will rebuild from FreeHand history.", crate::cut(why, 200)));
                    }
                    if !p["turn"]["error"].is_null() { return err("Codex did not complete an unblocked turn."); }
                    if self.state == ThreadState::Live { self.record(Event::Bound)?; }
                    if parts.is_empty() { return err("Codex returned no answer. No command ran. If this repeats, open Codex once so it saves its model list, then try again."); }
                    return Ok((parts, report(self.fresh,latest), "end_turn".into()));
                }
                _ => {
                    // organic.drop puts the name on record, as Python does.
                    organic::drop("Codex",&format!("event {}",named_event(&v)),p,false);
                    self.record(Event::Unverified)?;
                    unreachable!()
                }
            }
        }
    }
}
fn meter(u: [u64;4]) -> V {
    json!({"input_tokens":u[0],"output_tokens":u[1],"cache_creation_input_tokens":u[2],"cache_read_input_tokens":u[3]})
}

/// The process that wrote a chat's cursor, kept between turns or while one of its shell calls waits for a result. It belongs
/// to its chat in memory. The cursor in the ledger is enough to open the thread again, never to answer a waiting call.
pub struct Held {
    conn:Connection, cursor:V, effort:String, since:Instant,
}
impl Held {
    /// Unused for this long. App.poll closes it then.
    pub fn idle(&self,limit:Duration)->bool { self.since.elapsed()>=limit }
    pub fn available(&mut self,limit:Duration)->bool { !self.idle(limit) && self.conn.wire.running() }
    /// The thread a held process carries, while that process is still running (codex_cli.admin's Live).
    pub fn live_thread(&mut self)->Option<String> { self.conn.wire.running().then(|| self.conn.thread.clone()) }
    pub fn exit_code(&mut self)->Option<i32>{self.conn.wire.exit_code()}
    /// The ledger still ends where this thread does.
    pub(crate) fn fits(&self,cursor:&V)->bool {self.cursor==*cursor}
    /// For a test of App.poll: as if this process had been idle `by` longer.
    #[cfg(test)]
    pub(crate) fn age(&mut self,by:Duration){ if let Some(t)=self.since.checked_sub(by) { self.since=t } }
}

struct Codex {
    stop: Stop, exe: PathBuf, chat: Option<PathBuf>, system: String, effort: String, timeout: Duration,
    partial:Option<V>,
    /// The cursor the ledger holds, which the caller gives before each step, and the one the last step left to be saved.
    old:V, next:Option<V>,
    /// The process that left it (native.py's chat.claude).
    held:Option<Held>,
    /// SignedCodex.seen: (model, context size) as the last thread reported it.
    seen:Option<(String,u64)>,
    /// native.Signed.noted: what was stripped and already shown to the owner, with whether the thread was kept.
    noted:HashSet<(String,bool)>,
    sink: Option<crate::ledger::Emit>,
    spawn:fn(&Path,&Path)->Result<Box<dyn Wire>>,
}
/// codex_cli.PLAIN: what a thread with no tool is told.
const PLAIN: &str = "Answer the request in plain text. You have no tools.";
impl Codex {
    fn binding_for(&self, version:&str, model:&str) -> String {
        crate::guest::sha256_hex(crate::dumps(&json!([KIND,version,self.chat,model,self.system,self.exe,crate::site::tool(&self.system)])).as_bytes())
    }
    /// codex_cli.once: one plain-text answer in a throwaway thread that Codex does not save, in an empty folder of its own.
    fn once(&mut self, asked: &str, model: &str) -> Result<(String, V)> {
        if self.stop.is_set() { return Err(Fail::Stopped) }
        let root = crate::RunFolder::new("codex-once")?;
        let folder = root.join("codex-once");
        std::fs::create_dir(&folder)?;
        let result = (|| {
            let mut c = Connection::new((self.spawn)(&self.exe, &folder)?, self.stop.clone());
            c.idle = self.timeout;
            c.open(&folder, model, PLAIN, None, true)?;
            c.start(asked, "")?;
            let (parts, used, _) = c.listen_stream(Instant::now() + self.timeout, &mut |_|{})?;
            if c.pending.is_some() { return err("Codex called a tool in a plain-text turn. No command ran.") }
            Ok((parts.iter().map(|p| crate::s(&p["text"])).collect::<Vec<_>>().join("\n"), used))
        })();
        drop(root);
        result
    }
    fn tell(&self,ev:crate::ledger::Ev) {if let Some(sink)=&self.sink {sink(ev)}}
    /// native.Signed.turn: whether the held process can go on with this step. Returns how many of the ledger's messages its
    /// thread already has, and the answer to its waiting shell call when it has one. It must run, have left the ledger's
    /// cursor, and have been started with the same settings.
    fn goes_on(&self,h:&mut Held,old:&V,model:&str,msg:&[V])->Option<(usize,Option<(Vec<V>,bool)>)> {
        if !h.fits(old) || h.effort!=self.effort || h.conn.state!=ThreadState::Live || h.conn.thread!=old["id"] || !h.conn.wire.running() {return None}
        let key=self.binding_for(h.conn.version?,model);
        let Some(p)=&h.conn.pending else {return resume(old,&key,msg).map(|(_,n)|(n,None))};
        let (_,n)=kept(old,&key,msg).filter(|_|old["pending"]==p.call)?;
        Some((n,Some(waiting(&msg[n..],&p.call)?)))
    }
    /// A new process. The chat's thread is opened again when it still matches the ledger, and otherwise a new thread gets the
    /// whole ledger. Returns also how many of the ledger's messages the thread already has.
    fn open(&self,old:&V,model:&str,msg:&[V])->Result<(Connection,usize)> {
        use crate::ledger::Ev;
        let folder=self.chat.as_ref().and_then(|p|p.parent()).ok_or_else(||Fail::Error("Codex requires a Baryframe chat.".into()))?.join("codex-work");
        // Another chat may start here at the same time and make it first.
        if !folder.exists(){std::fs::create_dir(&folder).or_else(|e|if e.kind()==std::io::ErrorKind::AlreadyExists {Ok(())} else {Err(e)})?;}
        if crate::guest::reparse(&folder) || !folder.is_dir(){return err("Unsafe Codex work directory.")}
        let connect=||->Result<Connection> {
            let mut c=Connection::new((self.spawn)(&self.exe,&folder)?,self.stop.clone());
            c.hello()?;
            Ok(c)
        };
        let saved=|version:&str|resume(old,&self.binding_for(version,model),msg);
        // Which client is installed is known only once it has started. The status is for the owner to read meanwhile.
        let likely=[STABLE_VERSION,LEGACY_VERSION,SCHEMA_0180_PREVIEW,SCHEMA_0180_PREVIEW_PATCH].into_iter().any(|v|saved(v).is_some());
        self.tell(Ev::Status(if likely {"Resuming Codex"} else {"Starting Codex"}.into()));
        let mut c=connect()?;
        let version=c.version.expect("successful initialize pins version");
        let saved=saved(version);
        if c.setup(&folder,model,&self.system,saved.as_ref().map(|(id,_)|id.as_str()))? {
            if saved.is_some() && strict_profile(Some(version)) {
                c.turn=ident(&old["turn"]).ok_or_else(||Fail::Error("Missing Codex turn binding.".into()))?.into();
                c.cold_usage=old["last_usage"].as_str().filter(|s|s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())).map(str::to_owned);
            }
            return Ok((c,saved.map_or(0,|(_,n)|n)))
        }
        drop(c);
        self.tell(Ev::Notice("Native Codex history expired. Restoring from the FreeHand conversation.".into()));
        if self.stop.is_set(){return Err(Fail::Stopped)}
        self.tell(Ev::Status("Starting Codex".into()));
        let mut c=connect()?;
        if c.version!=Some(version) {return err("Codex changed versions while reopening the chat.")}
        if !c.setup(&folder,model,&self.system,None)? {return err("Codex could not start a fresh thread.")}
        Ok((c,0))
    }
    /// native.Signed.turn: give Codex what is new in the ledger and read the model's next step. The process that holds a
    /// waiting shell call is the only one that can take its result. Without it, and whenever the ledger or the settings do
    /// not match, the chat starts again from the ledger.
    fn step(&mut self,model:&str,msg:&[V],emit:&mut dyn FnMut(&str))->Result<(Vec<V>,V,String)> {
        use crate::ledger::Ev;
        let (old,held)=(std::mem::take(&mut self.old),self.held.take());
        self.next=None;
        if self.stop.is_set() {return Err(Fail::Stopped)}
        let ready=held.and_then(|mut h|self.goes_on(&mut h,&old,model,msg).map(|(n,said)|(h.conn,n,said)));
        let (mut c,from,said)=match ready {
            Some(ready)=>ready,
            None=>{let (c,from)=self.open(&old,model,msg)?;(c,from,None)}
        };
        c.stop=self.stop.clone();
        c.idle=self.timeout;
        let before=organic::mark();
        let starting=said.is_none();
        let sent=match said {
            Some((said,bad))=>c.answer(said,bad,Instant::now()+self.timeout),
            None=>prompt(&msg[from..]).and_then(|t|c.start(&t,&self.effort)),
        };
        // Until turn/start succeeds, self.turn can still denote the previous turn.
        // An interrupted resume must never charge its buffered usage replay again.
        if starting && sent.is_err() {c.turn.clear()}
        let mut read=sent.and_then(|_|c.listen_stream(Instant::now()+self.timeout,emit));
        if read.is_ok() && self.stop.is_set() {read=Err(Fail::Stopped)}
        let (parts,used,why)=match read {
            Ok(step)=>step,
            Err(e)=>{self.partial=c.unreported();return Err(e)}
        };
        let sink=&self.sink;
        let lost=stripped("Codex",before,&mut self.noted,&mut |words|if let Some(sink)=sink {sink(Ev::Notice(words))}) || !c.odd.is_empty() || c.state!=ThreadState::Live;
        if !lost {
            // SignedCodex.turn: the size a thread still in use reported is kept with its model, and the window hears it for
            // the meter and the catalog. A thread that has been dropped is closed by then (native.py:118), so its size is not.
            if let Some(w)=c.window {
                self.seen=Some((model.to_string(),w));
                self.tell(Ev::Seen(model.to_string(),w));
            }
            let mut rows=msg.to_vec();
            rows.push(json!({"role":"assistant","content":parts}));
            let version=c.version.expect("successful initialize pins version");
            let mut cursor=json!({"kind":KIND,"id":c.thread,"count":rows.len(),"binding":self.binding_for(version,model),"prefix":digest(&rows)});
            if let Some(p)=&c.pending {cursor["pending"]=json!(p.call)}
            else if strict_profile(Some(version)) {
                // The stable client repeats these two when it opens the thread again.
                cursor["turn"]=json!(c.turn);
                cursor["last_usage"]=json!(c.last_usage);
            }
            self.next=Some(cursor.clone());
            self.held=Some(Held{conn:c,cursor,effort:self.effort.clone(),since:Instant::now()});
        }
        Ok((parts,used,why))
    }
}
impl Native for Codex {
    fn status_sink(&mut self, sink: crate::ledger::Emit) { self.sink=Some(sink); }
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>,V,String)> {
        self.partial=None;
        let done=if summary {
            // native.Signed.call(summary=True): SignedCodex.once, given the last message's text. The chat's own thread is not
            // touched: if this handoff comes to nothing, it goes on.
            let Some(asked) = messages.last().and_then(|m| m["content"][0]["text"].as_str()) else { return err("Invalid Codex handoff request.") };
            self.once(asked, model).map(|(said,used)|(vec![crate::text(&said)], used, "end_turn".into()))
        } else {self.step(model,messages,emit)};
        done.map_err(|e| match e {
            Fail::Timeout(_)=>Fail::Timeout("Codex app-server response timed out.".into()), other=>other
        })
    }
    fn accept_held(&mut self,held:Held){self.held=Some(held)}
    fn take_held(&mut self)->Option<Held>{self.held.take()}
    fn durable_cursor(&self)->bool {true}
    fn restore_cursor(&mut self,value:V){self.old=value;}
    fn checkpoint(&self)->Option<V>{self.next.clone()}
    fn take_partial_usage(&mut self)->Option<V>{self.partial.take()}
    // A process that is held is compared with these when it is next needed, so a change here does not have to end it.
    fn set_system(&mut self, value: String) { self.system = value; }
    fn system(&self) -> String { self.system.clone() }
    fn effort(&mut self, value: String) { self.effort = value; }
    fn bind(&mut self, path: Option<&Path>) {
        let path = path.and_then(|p| p.parent().and_then(|dir| dir.canonicalize().ok()).and_then(|dir| p.file_name().map(|n| dir.join(n))));
        if self.chat != path { self.chat = path; self.old=V::Null; self.next=None; self.seen=None; }
    }
    fn seen(&self) -> Option<(String,u64)> { self.seen.clone() }
    fn cancel(&mut self) { self.stop.set(); self.held = None; self.next = None; }
    fn handoff_ok(&self) -> bool { true }
    fn close(&mut self) { self.held = None; self.next = None; }
    fn label(&self) -> &'static str { "Codex" }
}

#[cfg(any(windows,test))]
fn packaged_in(roots:impl IntoIterator<Item=PathBuf>)->Option<PathBuf>{
    roots.into_iter().filter(|p|p.is_absolute()).map(|p|p.join("app/resources/codex.exe")).find(|p|p.is_file())
}
#[cfg(windows)]
fn installed()->Option<PathBuf>{
    use std::{ptr::null_mut,ffi::OsString,os::windows::ffi::OsStringExt};
    #[link(name="kernel32")]
    extern "system" {
        fn GetPackagesByPackageFamily(family:*const u16,n:*mut u32,names:*mut *mut u16,len:*mut u32,buf:*mut u16)->i32;
        fn GetPackagePathByFullName(name:*const u16,len:*mut u32,path:*mut u16)->i32;
    }
    // The Store alias can be disabled. Query one known package family without starting a shell,
    // scanning arbitrary working directories, or reading the user's CLI configuration.
    let family="OpenAI.Codex_2p2nqsd0c76g0\0".encode_utf16().collect::<Vec<_>>();
    let mut roots=Vec::new();
    unsafe {
        let (mut n,mut len)=(0,0);
        if GetPackagesByPackageFamily(family.as_ptr(),&mut n,null_mut(),&mut len,null_mut())==122
            && (1..=128).contains(&n) && (1..=65536).contains(&len) {
            let mut buf=vec![0u16;len as usize];
            let mut names=vec![null_mut();n as usize];
            if GetPackagesByPackageFamily(family.as_ptr(),&mut n,names.as_mut_ptr(),&mut len,buf.as_mut_ptr())==0 {
                for name in names.into_iter().take(n as usize).filter(|p|!p.is_null()) {
                    let mut chars=0;
                    if GetPackagePathByFullName(name,&mut chars,null_mut())!=122 || !(2..=32768).contains(&chars){continue}
                    let mut path=vec![0u16;chars as usize];
                    if GetPackagePathByFullName(name,&mut chars,path.as_mut_ptr())==0 {
                        if let Some(end)=path.iter().position(|c|*c==0){roots.push(PathBuf::from(OsString::from_wide(&path[..end])))}
                    }
                }
            }
        }
    }
    if let Some(found)=packaged_in(roots){return Some(found)}
    for (key,suffix) in [("USERPROFILE",".local/bin/codex.exe"),("LOCALAPPDATA","Microsoft/WindowsApps/codex.exe")] {
        if let Some(base)=std::env::var_os(key) {
            let path=PathBuf::from(base).join(suffix);
            if path.is_absolute() && path.is_file(){return Some(path)}
        }
    }
    None
}
pub(crate) fn executable(cfg: &V) -> Result<PathBuf> {
    let hint=crate::prefs::get_s(cfg, "codex_exe", "");
    #[cfg(windows)]
    if hint.is_empty(){return installed().ok_or_else(||Fail::Error("Install the Codex app or CLI, or set codex_exe in Settings.".into()))}
    let exe = PathBuf::from(hint);
    if !cfg!(windows) || !exe.is_absolute() || !exe.is_file()
        || !exe.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        return err("Set codex_exe to your installed Windows Codex executable before using this route.");
    }
    Ok(exe)
}
pub fn login(cfg:&V)->Result<()> {owner_login(executable(cfg)?,&["login"])}
/// Owner-only interactive sign-in. Use a native console with no captured output and no API-key environment.
#[cfg(windows)]
pub(crate) fn owner_login(exe:PathBuf,args:&[&str])->Result<()> {
    use std::{process::Command,os::windows::process::CommandExt};
    let mut login=Command::new(exe);
    process::clean_environment(&mut login)?;
    let system=std::env::var_os("SystemRoot").ok_or_else(||Fail::Error("No Windows system folder.".into()))?;
    login.current_dir(system).creation_flags(0x0000_0010).args(args);
    let mut handle=login.spawn().map_err(|e|Fail::Error(format!("Could not open the provider's sign-in window. {e}")))?;
    std::thread::spawn(move||{let _=handle.wait();});
    Ok(())
}
#[cfg(not(windows))]
pub(crate) fn owner_login(_:PathBuf,_:&[&str])->Result<()> {err("First-party sign-in requires Windows.")}
pub fn models(cfg: &V, stop: Stop) -> Result<serde_json::Map<String,V>> {
    let exe=executable(cfg)?;
    let root=crate::RunFolder::new("codex-models")?;
    let result=process::discovery(&exe,&root).and_then(|wire|Connection::new(wire,stop).models());
    drop(root);
    result
}
pub fn make(name: &str, stop: Stop, cfg: &V) -> Option<std::result::Result<Box<dyn Native>,String>> {
    if name != "Codex" { return None; }
    let exe=match executable(cfg){Ok(exe)=>exe,Err(e)=>return Some(Err(e.msg()))};
    Some(Ok(Box::new(Codex { partial:None,held:None,stop, exe, chat:None, system:String::new(), effort:String::new(),
        timeout:Duration::from_secs(crate::prefs::get(cfg,"claude_timeout","").as_u64().unwrap_or(300).clamp(30,3600)),
        old:V::Null,next:None,seen:None,noted:Default::default(),sink:None,spawn:process::spawn })))
}

#[cfg(windows)]
pub(crate) mod process {
    use super::*;
    use std::{io::{BufRead, BufReader, Read, Write}, os::windows::process::CommandExt,
        process::{Child, Command, Stdio}, sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender}};
    type WriteJob = (Vec<u8>, mpsc::Sender<bool>);
    struct Pipe { child: Child, outgoing: SyncSender<WriteJob>, incoming: Receiver<Result<V>> }
    impl Drop for Pipe {
        fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
    }
    fn wait<T>(rx: &Receiver<T>, deadline: Instant, stop: &Stop) -> Result<T> {
        loop {
            before(deadline, stop)?;
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(value) => return Ok(value),
                Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => return err("Native CLI closed its pipe."),
            }
        }
    }
    impl Wire for Pipe {
        fn running(&mut self)->bool {matches!(self.child.try_wait(),Ok(None))}
        fn exit_code(&mut self)->Option<i32>{self.child.try_wait().ok().flatten().and_then(|s|s.code())}
        fn send(&mut self, value: V, deadline: Instant, stop: &Stop) -> Result<()> {
            before(deadline, stop)?;
            let mut bytes = serde_json::to_vec(&value).map_err(|_| Fail::Error("Invalid outgoing native CLI frame.".into()))?;
            if bytes.len() >= MAX_FRAME { return err("Native CLI outgoing frame exceeds the safe limit."); }
            bytes.push(b'\n');
            let (tx, rx) = mpsc::channel();
            self.outgoing.try_send((bytes, tx)).map_err(|_| Fail::Error("Native CLI write pipe is busy or closed.".into()))?;
            if wait(&rx, deadline, stop)? { Ok(()) } else { err("Native CLI refused a write.") }
        }
        fn recv(&mut self, deadline: Instant, stop: &Stop) -> Result<V> { wait(&self.incoming, deadline, stop)? }
        fn drain(&mut self)->Vec<V> {std::iter::from_fn(||self.incoming.try_recv().ok()).take(4096).filter_map(Result::ok).collect()}
    }
    struct PrivateCatalog(PathBuf);
    impl Drop for PrivateCatalog {
        fn drop(&mut self){let _=std::fs::remove_file(&self.0);}
    }
    impl PrivateCatalog {
        fn create()->Result<Self> {
            let missing=||Fail::Error("Open Codex and refresh /codex to save its model list. No thread started.".into());
            let source=PathBuf::from(std::env::var_os("USERPROFILE").ok_or_else(missing)?).join(".codex/models_cache.json");
            if !source.is_file() || crate::guest::reparse(&source) {return Err(missing())}
            let mut bytes=Vec::new();
            std::fs::File::open(source)?.take(8*1024*1024+1).read_to_end(&mut bytes)?;
            if bytes.len()>8*1024*1024{return Err(missing())}
            let data=direct_catalog(&bytes)?;
            let path=std::env::temp_dir().join(format!("baryframe-models-{}.json",crate::token_hex(16)));
            let mut file=std::fs::OpenOptions::new().create_new(true).write(true).open(&path)?;
            let catalog=PrivateCatalog(path);
            file.write_all(crate::dumps(&data).as_bytes())?;
            file.sync_all()?;
            Ok(catalog)
        }
    }
    struct CodexProcess {
        inner:Option<Box<dyn Wire>>, exe:PathBuf, cwd:PathBuf, catalog:PrivateCatalog, restarted:bool,
    }
    impl Wire for CodexProcess {
        fn running(&mut self)->bool{self.inner.as_mut().is_some_and(|p|p.running())}
        fn exit_code(&mut self)->Option<i32>{self.inner.as_mut().and_then(|p|p.exit_code())}
        fn restrict(&mut self,settings:&[String])->Result<()> {
            if self.restarted || settings.is_empty(){return err("Unexpected Codex process restart.")}
            self.restarted=true;
            drop(self.inner.take());
            self.inner=Some(start(&self.exe,&self.cwd,Some(&self.catalog),settings)?);
            Ok(())
        }
        fn send(&mut self,v:V,dl:Instant,stop:&Stop)->Result<()>{self.inner.as_mut().unwrap().send(v,dl,stop)}
        fn recv(&mut self,dl:Instant,stop:&Stop)->Result<V>{self.inner.as_mut().unwrap().recv(dl,stop)}
        fn drain(&mut self)->Vec<V> {self.inner.as_mut().map_or(vec![],|p|p.drain())}
    }
    pub fn spawn(exe:&Path,cwd:&Path)->Result<Box<dyn Wire>>{
        let catalog=PrivateCatalog::create()?;
        let inner=Some(start(exe,cwd,Some(&catalog),&[])?);
        Ok(Box::new(CodexProcess{inner,exe:exe.into(),cwd:cwd.into(),catalog,restarted:false}))
    }
    pub fn discovery(exe:&Path,cwd:&Path)->Result<Box<dyn Wire>>{start(exe,cwd,None,&[])}
    #[cfg(test)]
    thread_local! {
        /// What a test of the real client does with a finished command before it is started.
        #[allow(clippy::type_complexity)]
        pub(super) static SCRATCH:std::cell::RefCell<Option<Box<dyn Fn(&mut Command)>>> = const {std::cell::RefCell::new(None)};
    }
    fn start(exe: &Path, cwd: &Path, catalog:Option<&PrivateCatalog>, settings:&[String]) -> Result<Box<dyn Wire>> {
        let mut cmd = Command::new(exe);
        cmd.arg("app-server");
        for name in OFF { cmd.args(["--disable", name]); }
        for setting in [
            "web_search=\"disabled\"", "include_environment_context=false", "include_permissions_instructions=false",
            "include_apps_instructions=false", "include_collaboration_mode_instructions=false",
            "skills.include_instructions=false", "skills.bundled.enabled=false", "project_doc_max_bytes=0",
            "developer_instructions=\"\"", "tools.experimental_request_user_input={enabled=false}", "notify=[]",
            "tool_output_token_limit=1000000","model_provider=\"openai\"",
        ] { cmd.args(["-c", setting]); }
        if let Some(catalog)=catalog {cmd.arg("-c").arg(format!("model_catalog_json={}",json!(&catalog.0)));}
        for setting in settings {cmd.arg("-c").arg(setting);}
        clean_environment(&mut cmd)?;
        #[cfg(test)]
        SCRATCH.with(|s|if let Some(dress)=&*s.borrow() {dress(&mut cmd)});
        launch(cmd,cwd)
    }
    pub(crate) fn clean_environment(cmd: &mut Command) -> Result<()> {
        cmd.env_clear();
        for name in ["SYSTEMROOT","WINDIR","TEMP","TMP","USERPROFILE","APPDATA","LOCALAPPDATA","SYSTEMDRIVE",
            "COMSPEC","PROGRAMDATA","PROGRAMFILES","USERNAME","USERDOMAIN","HOMEDRIVE","HOMEPATH"] {
            if let Some(v) = std::env::var_os(name) { cmd.env(name,v); }
        }
        let system = std::env::var_os("SYSTEMROOT").ok_or_else(|| Fail::Error("No Windows system directory.".into()))?;
        cmd.env("PATH", PathBuf::from(system).join("System32"));
        Ok(())
    }
    pub(crate) fn launch(mut cmd: Command, cwd: &Path) -> Result<Box<dyn Wire>> {
        cmd.current_dir(cwd).creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| Fail::Error(format!("Could not start the installed native CLI: {e}")))?;
        let (Some(mut from), Some(to)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill(); let _ = child.wait(); return err("Native CLI pipes are unavailable.");
        };
        let (tx, outgoing) = mpsc::sync_channel::<WriteJob>(1);
        std::thread::spawn(move || while let Ok((bytes, ack)) = outgoing.recv() {
            let ok = from.write_all(&bytes).and_then(|_| from.flush()).is_ok();
            let _ = ack.send(ok);
            if !ok { break }
        });
        let (incoming, rx) = mpsc::sync_channel::<Result<V>>(8);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(to);
            loop {
                let mut line = Vec::new();
                let result = match reader.by_ref().take(MAX_FRAME as u64).read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(n) if n == MAX_FRAME || !line.ends_with(b"\n") => err("Native CLI frame exceeded its limit or was incomplete."),
                    Ok(_) => serde_json::from_slice(&line).map_err(|_| Fail::Error("Invalid JSON from the native CLI.".into())),
                    Err(_) => err("Could not read from the native CLI."),
                };
                let done = result.is_err();
                if incoming.send(result).is_err() || done { break }
            }
        });
        Ok(Box::new(Pipe { child, outgoing:tx, incoming:rx }))
    }
}

#[cfg(not(windows))]
pub(crate) mod process {
    use super::*;
    pub fn discovery(exe:&Path,cwd:&Path)->Result<Box<dyn Wire>>{spawn(exe,cwd)}
    pub fn spawn(_: &Path, _: &Path) -> Result<Box<dyn Wire>> { err("The native Codex process is supported on Windows only.") }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::{Arc,Mutex}};
    struct Fake { inbound: VecDeque<V>, outbound: Arc<Mutex<Vec<V>>> }
    impl Wire for Fake {
        fn send(&mut self, v: V, _: Instant, _: &Stop) -> Result<()> { self.outbound.lock().unwrap().push(v); Ok(()) }
        fn recv(&mut self, _: Instant, _: &Stop) -> Result<V> { self.inbound.pop_front().ok_or_else(|| Fail::Error("fixture empty".into())) }
    }
    fn conn(inbound: Vec<V>) -> (Connection, Arc<Mutex<Vec<V>>>) {
        let out = Arc::new(Mutex::new(Vec::new()));
        let mut c = Connection::new(Box::new(Fake { inbound:inbound.into(), outbound:out.clone() }), Stop::new());
        c.thread = "native-thread".into(); c.turn = "one-turn".into(); c.verified_account = true;
        (c,out)
    }
    fn call(id: u32, key: &str) -> V {
        json!({"id":id,"method":"item/tool/call","params":{"threadId":"native-thread","turnId":"one-turn","tool":"shell","callId":key,"arguments":{"script":"printf ok"}}})
    }
    fn reply(key: &str) -> Vec<V> {
        vec![json!({"role":"user","content":[{"type":"text","text":"first"}]}),
            json!({"role":"assistant","content":[{"type":"tool_use","id":key}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":key,"content":"ok","is_error":false}]})]
    }
    /// Gives the waiting call the result reply(key) holds, as Codex::step does.
    fn answered(c: &mut Connection, key: &str, dl: Instant) -> Result<()> {
        let (said,bad)=waiting(&reply(key)[2..],key).unwrap();
        c.answer(said,bad,dl)
    }
    #[test]
    fn test_store_package_with_two_registered_versions() {
        let root=scratch("codex-package");
        let exe=root.join("new/app/resources/codex.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe,b"fixture").unwrap();
        assert_eq!(packaged_in([root.join("old"),root.join("new")]),Some(exe));
        assert!(packaged_in([root.join("old")]).is_none());
        let _=std::fs::remove_dir_all(root);
    }
    #[test]
    fn test_models_are_given_plain_tools() {
        let data=json!({"unused":"private","models":[{"slug":"fixture","context_window":2097152,
            "tool_mode":"code_mode_only","apply_patch_tool_type":"freeform","shell_type":"unified_exec","multi_agent_version":"v2",
            "experimental_supported_tools":["unused"],"supports_parallel_tool_calls":true}]});
        let catalog=direct_catalog(data.to_string().as_bytes()).unwrap();
        assert_eq!(catalog,json!({"models":[{"slug":"fixture","context_window":2097152,
            "tool_mode":"direct","apply_patch_tool_type":null,"shell_type":"disabled","multi_agent_version":null,
            "experimental_supported_tools":[],"supports_parallel_tool_calls":false,"supports_search_tool":false}]}));
        for invalid in [json!({}),json!({"models":[]}),json!({"models":[{}]}),json!({"models":[{"slug":"x"},{"slug":"x"}]})] {
            assert!(direct_catalog(invalid.to_string().as_bytes()).is_err());
        }
    }
    #[test]
    fn test_refuses_when_a_tool_stays_on() {
        for feature in OFF.iter().copied().filter(|n|*n!="unified_exec").chain(["remote_control"]) {
            let mut frames=handshake();
            frames[1]["result"]["data"]=json!([{"name":feature,"enabled":true}]);
            for sid in [None,Some("previous")] {
                let (mut c,sent)=conn(frames.clone());
                assert!(c.setup(Path::new("."),"fixture","system",sid).is_err());
                assert_eq!(sent.lock().unwrap().last().unwrap()["method"],"experimentalFeature/list");
            }
        }
        // unified_exec alone may stay on, as the installed client reports it. With shell_tool also on, nothing starts.
        for (shell,starts) in [(false,true),(true,false)] {
            let mut frames=handshake();
            frames[1]["result"]["data"].as_array_mut().unwrap().push(json!({"name":"unified_exec","enabled":true}));
            frames[1]["result"]["data"][0]["enabled"]=json!(shell);
            assert_eq!(frames[1]["result"]["data"][0]["name"],"shell_tool");
            let (mut c,sent)=conn(frames);
            assert_eq!(c.setup(Path::new("."),"fixture","system",None).is_ok(),starts);
            assert_eq!(sent.lock().unwrap().iter().any(|v|v["method"]=="thread/start"),starts);
        }
        for name in CORE {
            let mut frames=handshake();
            frames[1]["result"]["data"].as_array_mut().unwrap().retain(|f|f["name"]!=*name);
            let (mut c,_)=conn(frames);
            assert!(c.setup(Path::new("."),"fixture","system",None).is_err(),"{name}");
        }
    }
    #[test]
    fn test_mcp_servers_and_skills_are_switched_off(){
        let mut cfg=json!({"web_search":"disabled","mcp_servers":{"a-b":{},"off":{"enabled":false}}});
        let skills=json!({"data":[{"skills":[{"name":"local","enabled":true},{"name":"off","enabled":false},{"name":"local"}]}]});
        assert_eq!(disable_extensions(&cfg,&skills).unwrap(),vec!["mcp_servers.a-b.enabled=false",r#"skills.config=[{name="local",enabled=false}]"#]);
        for name in ["a.b","evil=name","line\nbreak","","bad\""] {
            cfg["mcp_servers"]=json!({name:{}});
            assert!(disable_extensions(&cfg,&skills).is_err());
        }
        cfg["mcp_servers"]=json!({});
        assert!(disable_extensions(&cfg,&json!({"data":[{"skills":[],"errors":[{}]}]})).is_err());
        assert!(disable_extensions(&cfg,&json!({"data":[{"skills":[{"name":"multi\nline"}]}]})).is_err());
        let mut frames=handshake();
        frames[3]["result"]=skills;
        let (mut c,sent)=conn(frames);
        assert!(c.setup(Path::new("."),"fixture","system",None).is_err());
        assert_eq!(sent.lock().unwrap().last().unwrap()["method"],"skills/list");
    }
    #[test]
    fn test_requests_are_refused() {
        for (method,denial) in [
            ("item/commandExecution/requestApproval",json!({"decision":"cancel"})),
            ("item/fileChange/requestApproval",json!({"decision":"cancel"})),
            ("item/permissions/requestApproval",json!({"permissions":{}})),
            ("item/tool/requestUserInput",json!({"answers":{}})),
            ("mcpServer/elicitation/request",json!({"action":"cancel"})),
            ("applyPatchApproval",json!({"decision":"abort"})),("execCommandApproval",json!({"decision":"abort"})),
            ("unknown/request",V::Null),("attestation/generate",V::Null)
        ] {
            let (mut c,sent)=conn(vec![json!({"method":method,"id":31,"params":{}}),call(32,"not-run")]);
            assert!(c.listen(Instant::now()+SETUP).is_err());
            assert_eq!(c.state,ThreadState::Retired);
            let out=sent.lock().unwrap();
            assert_eq!(out.len(),1);
            assert_eq!(out[0]["id"],31);
            if denial.is_null(){assert_eq!(out[0]["error"]["code"],-32601)}else{assert_eq!(out[0]["result"],denial)}
            assert!(c.pending.is_none());
        }
    }
    #[test]
    fn test_host_tool_or_request_stops_the_session() {
        for item in ["commandExecution","fileChange","mcpToolCall","webSearch","imageGeneration"] {
            let (mut c,_)=conn(vec![json!({"method":"item/started","params":{"threadId":"native-thread","turnId":"one-turn","item":{"type":item}}}),call(2,"after")]);
            assert!(c.listen(Instant::now()+SETUP).is_err());assert!(c.pending.is_none());
        }
        let mut item=call(1,"bad");item["params"]["tool"]=json!("exec_command");
        let (mut c,sent)=conn(vec![item,call(2,"after")]);
        assert!(c.listen(Instant::now()+SETUP).is_err());assert!(c.pending.is_none());
        assert_eq!(sent.lock().unwrap()[0]["result"]["success"],false);
    }
    #[test]
    fn test_turns_stream_resume_and_usage() {
        let (mut c,_)=conn(vec![
            json!({"method":"item/agentMessage/delta","params":{"threadId":"native-thread","turnId":"one-turn","delta":"word"}}),
            json!({"method":"thread/tokenUsage/updated","params":{"threadId":"native-thread","turnId":"one-turn","tokenUsage":{"last":{"inputTokens":13,"cachedInputTokens":5,"outputTokens":1}}}}),
            json!({"method":"item/completed","params":{"threadId":"native-thread","turnId":"one-turn","item":{"type":"agentMessage","text":"word"}}}),
            json!({"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"one-turn","status":"completed"}}})]);
        let mut text=String::new();
        let (parts,usage,_)=c.listen_stream(Instant::now()+SETUP,&mut |x|text.push_str(x)).unwrap();
        assert_eq!(text,"word");assert_eq!(parts.len(),1);assert_eq!(parts[0]["text"],text);
        assert_eq!(usage,meter([8,1,0,5]));
    }
    /// test_regressions.py::test_version_drift_warns_without_resetting: Python warns once and goes on with another version. Here
    /// only the two checked ones are used.
    #[test]
    fn codex_pin_accepts_exact_stable_and_preview_only() {
        assert_eq!(verified_version("codex_cli_rs/0.179.0 fixture"),Some(STABLE_VERSION));
        assert_eq!(verified_version("codex_cli_rs/0.179.0-alpha.5.1 fixture"),Some(LEGACY_VERSION));
        assert_eq!(verified_version("codex_cli_rs/0.180.0-alpha.5 fixture"),Some(SCHEMA_0180_PREVIEW));
        assert!(strict_profile(Some(SCHEMA_0180_PREVIEW)));
        assert_eq!(verified_version("codex_cli_rs/0.180.0-alpha.5.1 fixture"),Some(SCHEMA_0180_PREVIEW_PATCH));
        assert!(strict_profile(Some(SCHEMA_0180_PREVIEW_PATCH)));
        assert!(schema_0180(Some(SCHEMA_0180_PREVIEW_PATCH)));
        assert!(!strict_profile(Some(LEGACY_VERSION)));
        for other in ["0.179.1","0.179.0-alpha.5.2","0.180.0","0.180.0-alpha.6","0.180.0-alpha.5.2","0.180.0-alpha.5.1+other","0.179.0+other"] {
            assert_eq!(verified_version(&format!("codex_cli_rs/{other} fixture")),None);
        }
        let (mut c,sent)=conn(vec![json!({"id":1,"result":{"userAgent":"codex_cli_rs/0.179.0 stable"}})]);
        c.hello().unwrap();
        c.hello().unwrap();
        assert_eq!(c.version,Some(STABLE_VERSION));
        assert_eq!(sent.lock().unwrap().len(),2);
        let (mut blocked,sent)=conn(vec![json!({"id":1,"result":{"userAgent":"codex_cli_rs/0.179.1 unsupported"}})]);
        assert_eq!(blocked.hello().unwrap_err().msg(), "Codex 0.179.1 has not been verified with Baryframe, which works with 0.179.0, 0.179.0-alpha.5.1, \
            0.180.0-alpha.5, and 0.180.0-alpha.5.1. Set codex_exe in Settings to a copy of one of them.");
        assert!(blocked.version.is_none());
        assert_eq!(sent.lock().unwrap().len(),1);
    }
    #[test]
    fn stable_codex_setup_ignores_only_verified_notification_shapes() {
        let warning = json!({"method":"configWarning","params":{"summary":
            "Codex is ignoring 1 unrecognized configuration setting. Check for typos or deprecated settings.\n  user (config.toml): `computer_use.windows.always_allowed_app_ids` is ignored.","details":null}});
        let remote = json!({"method":"remoteControl/status/changed","params":{
            "status":"disabled","serverName":"fixture","installationId":"local","environmentId":null}});
        let ready = json!({"method":"account/updated","params":{"authMode":"chatgpt","reason":"workspaceRoutingReady"}});
        let hello=json!({"id":1,"result":{"userAgent":"codex/0.179.0 fixture"}});
        let acct=json!({"id":2,"result":{"account":{"type":"chatgpt"}}});
        let list=json!({"id":3,"result":{"data":[],"nextCursor":null}});
        let (mut c,_)=conn(vec![hello.clone(),warning.clone(),remote.clone(),ready.clone(),acct.clone(),list]);
        c.thread.clear();c.verified_account=false;
        assert!(c.models().is_ok());
        let mut changed=remote; changed["params"]["status"]=json!("connected");
        let mut request=warning;request["id"]=json!(29);
        let mut identity=ready;identity["params"]["authMode"]=json!("apikey");
        for untrusted in [changed,request,identity,json!({"method":"configWarning","params":{"summary":"Unknown safety failure","details":null}})] {
            let (mut c,_)=conn(vec![hello.clone(),untrusted,acct.clone()]);
            c.thread.clear();c.verified_account=false;
            assert!(c.models().is_err());
        }
        // Another setting of the owner's, or several, and the app still starts.
        let more=json!({"method":"configWarning","params":{"summary":ignoring(2,&[OWN,"user (config.toml): `desktop.other` is ignored."]),"details":null}});
        let (mut c,_)=conn(vec![hello,more,acct,json!({"id":3,"result":{"data":[],"nextCursor":null}})]);
        c.thread.clear();c.verified_account=false;
        assert!(c.models().is_ok());
    }
    #[test]
    fn list_does_not_spawn_a_thread_or_turn() {
        let (mut c,out)=conn(vec![
            json!({"id":1,"result":{"userAgent":"codex/0.179.0-alpha.5.1 fixture"}}),
            json!({"id":2,"result":{"account":{"type":"chatgpt"}}}),
            json!({"id":3,"result":{"data":[{"model":"gpt-visible","hidden":false,"supportedReasoningEfforts":[{"reasoningEffort":"high"}]},{"model":"gpt-hidden","hidden":true}],"nextCursor":null}}),
        ]);
        let m=c.models().unwrap();
        assert_eq!(m.len(),1);
        assert_eq!(m["gpt-visible"]["efforts"],json!(["high"]));
        let sent=out.lock().unwrap();
        assert_eq!(sent.iter().map(|v|v["method"].as_str().unwrap()).collect::<Vec<_>>(),
            ["initialize","initialized","account/read","model/list"]);
    }
    #[test]
    fn codex_transport_keeps_one_thread_across_two_shell_round_trips() {
        let same_account = json!({"method":"account/updated","params":{"reason":"workspaceRoutingReady","authMode":"chatgpt"}});
        let features:Vec<V> = CORE.iter().map(|n| json!({"name":n,"enabled":false})).collect();
        let (mut c, out) = conn(vec![
            json!({"id":1,"result":{"userAgent":"codex_cli_rs/0.179.0-alpha.5.1 (fixture)"}}),
            json!({"id":2,"result":{"data":features,"nextCursor":null}}),
            json!({"id":3,"result":{"config":{"web_search":"disabled","mcp_servers":{}}}}),
            json!({"id":4,"result":{"data":[{"skills":[]}]}}),
            json!({"id":5,"result":{"account":{"type":"chatgpt"}}}),
            json!({"id":6,"result":{"model":"fixture-model","thread":{"id":"native-thread"},"approvalPolicy":"never","sandbox":{"type":"readOnly","networkAccess":false},"instructionSources":[]}}),
            json!({"id":7,"result":{"turn":{"id":"one-turn","status":"inProgress","error":null}}}),
            same_account, call(9,"a"), call(10,"b"),
            json!({"method":"item/completed","params":{"threadId":"native-thread","turnId":"one-turn","item":{"type":"agentMessage","text":"done"}}}),
            json!({"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"one-turn","status":"completed","error":null}}})]);
        c.thread.clear(); c.turn.clear(); c.verified_account = false;
        c.setup(Path::new("."), "fixture-model", "only use the guest shell",None).unwrap();
        c.start("test the guest shell twice", "").unwrap();
        let dl = Instant::now() + SETUP;
        assert_eq!(c.listen(dl).unwrap().0[0]["id"], "a");
        answered(&mut c,"a",dl).unwrap();
        assert_eq!(c.listen(dl).unwrap().0[0]["id"], "b");
        answered(&mut c,"b",dl).unwrap();
        assert_eq!(c.listen(dl).unwrap().2,"end_turn");
        assert_eq!(c.thread,"native-thread");
        let sent = out.lock().unwrap();
        for method in ["thread/start","turn/start"] {
            assert_eq!(sent.iter().filter(|v| v["method"] == method).count(),1);
        }
        let results:Vec<&V> = sent.iter().filter(|v| v.get("method").is_none()).collect();
        assert_eq!(results.len(),2);
        assert_eq!(results[0]["id"],9);
        assert_eq!(results[1]["id"],10);
    }
    /// test_regressions.py::test_both_adapters_report_unknown_events_the_same_way: Python leaves an unknown event out and goes on.
    /// Here it ends the step, for both clients.
    #[test]
    fn codex_transport_never_returns_a_call_after_unknown_or_moderation() {
        for blocked in [
            json!({"method":"unknown/item","params":{"threadId":"native-thread","turnId":"one-turn"}}),
            json!({"method":"turn/moderationMetadata","params":{"threadId":"native-thread","turnId":"one-turn","metadata":{"blocked":false}}}),
        ] {
            let (mut c,out) = conn(vec![blocked,call(9,"a")]);
            assert!(c.listen(Instant::now()+SETUP).is_err());
            assert_eq!(c.state,ThreadState::Retired);
            assert!(c.pending.is_none());
            assert!(out.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn codex_transport_rejects_cross_turn_or_unmatched_tool_results() {
        let mut wrong = call(9,"a"); wrong["params"]["turnId"] = json!("different-turn");
        let dl = Instant::now() + SETUP;
        assert!(conn(vec![wrong]).0.listen(dl).is_err());
        // Every frame that names a turn names this one, also where only the turn object does.
        let mut done = json!({"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"different-turn","status":"completed","error":null}}});
        let foreign = "Codex returned data for another conversation or turn. No command ran.";
        assert_eq!(conn(vec![done.clone()]).0.listen(dl).unwrap_err().msg(),foreign);
        done["method"]=json!("turn/started");
        assert_eq!(conn(vec![done]).0.listen(dl).unwrap_err().msg(),foreign);
        // The result of another call is no answer, and without a waiting call there is nothing to answer.
        assert_eq!(waiting(&reply("b")[2..],"a"),None);
        let (mut c,out) = conn(vec![]);
        assert!(c.answer(vec![json!("ok")],false,dl).is_err());
        assert!(out.lock().unwrap().is_empty());
    }

    #[test]
    fn saved_cursor_requires_untouched_chat_and_committed_reply(){
        let mut rows=vec![crate::user("original"),json!({"role":"assistant","content":[crate::text("completed")]})];
        let mut cursor=json!({"id":"native-thread","binding":"bound","kind":KIND,"prefix":digest(&rows),"count":2});
        rows.push(crate::user("next"));
        assert_eq!(resume(&cursor,"bound",&rows),Some(("native-thread".into(),2)));
        assert!(resume(&cursor,"other",&rows).is_none());
        rows[0]=crate::user("edited");
        assert!(resume(&cursor,"bound",&rows).is_none());
        rows[0]=crate::user("original");
        cursor["pending"]=json!("unanswered");
        assert_eq!((resume(&cursor,"bound",&rows),kept(&cursor,"bound",&rows)),(None,Some(("native-thread".into(),2))));
    }
    pub(crate) static SENT:Mutex<Vec<Vec<V>>>=Mutex::new(Vec::new());
    struct Server{index:usize,frames:VecDeque<V>}
    impl Wire for Server{
        fn running(&mut self)->bool{self.index==0}
        fn send(&mut self,v:V,_:Instant,_:&Stop)->Result<()>{
            SENT.lock().unwrap()[self.index].push(v); Ok(())
        }
        fn recv(&mut self,_:Instant,_:&Stop)->Result<V>{
            self.frames.pop_front().ok_or_else(||Fail::Error("Fixture exhausted.".into()))
        }
    }
    /// A Codex for tests elsewhere, whose process is what `spawn` makes for this program.
    pub(crate) fn scripted(exe:PathBuf,stop:Stop,spawn:fn(&Path,&Path)->Result<Box<dyn Wire>>)->Box<dyn Native>{
        Box::new(Codex{partial:None,held:None,stop,exe,chat:None,system:String::new(),effort:String::new(),
            timeout:SETUP,old:V::Null,next:None,seen:None,noted:Default::default(),sink:None,spawn})
    }
    pub(crate) fn handshake()->Vec<V>{
        let features:Vec<V>=CORE.iter().map(|n|json!({"name":n,"enabled":false})).collect();
        vec![json!({"id":1,"result":{"userAgent":"codex_cli_rs/0.179.0-alpha.5.1 (fixture)"}}),
             json!({"id":2,"result":{"data":features,"nextCursor":null}}),
             json!({"id":3,"result":{"config":{"web_search":"disabled","mcp_servers":{}}}}),
             json!({"id":4,"result":{"data":[{"skills":[]}]}}),
             json!({"id":5,"result":{"account":{"type":"chatgpt"}}}),
             json!({"id":6,"result":{"model":"fixture","thread":{"id":"native-thread","turns":[]},"approvalPolicy":"never",
                "sandbox":{"type":"readOnly","networkAccess":false},"instructionSources":[]}})]
    }
    fn server(_: &Path, _: &Path)->Result<Box<dyn Wire>> {
        let mut requests=SENT.lock().unwrap();
        let index=requests.len();requests.push(vec![]);
        let mut frames=handshake();
        let turn=format!("turn-{index}");
        if index==3 {
            frames[5]=json!({"id":6,"error":{"code":-32602,"message":"no rollout found for thread: native-thread"}});
        } else if index==5 {
            frames[5]["result"]["thread"]["id"]=json!("different");
        } else {
            frames.push(json!({"id":7,"result":{"turn":{"id":turn,"status":"inProgress","error":null}}}));
            if index==0 {
                for n in 1..=2 {
                    let mut tool=call(n+7,&format!("tool-{n}"));
                    tool["params"]["turnId"]=json!(turn);
                    tool["params"]["arguments"]["script"]=json!(if n==1 {"fh status"} else {"fh unavailable"});
                    frames.push(tool);
                }
                // test_codex.py's fixture reports the model's context size with the turn's usage (nothing counted here).
                frames.push(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"native-thread","turnId":turn,
                    "tokenUsage":{"modelContextWindow":258400,"last":{}}}}));
            }
            frames.extend([json!({"method":"item/completed","params":{"threadId":"native-thread","turnId":turn,
                "item":{"type":"agentMessage","text":format!("answer-{index}")}}}),
                json!({"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":turn,"status":"completed","error":null}}})]);
        }
        if index==6 {
            frames.truncate(7);
            frames.extend([
                json!({"method":"thread/tokenUsage/updated","params":{"threadId":"native-thread","turnId":turn,
                    "tokenUsage":{"last":{"inputTokens":13,"cachedInputTokens":5,"outputTokens":3}}}}),
                json!({"method":"turn/moderationMetadata","params":{"threadId":"native-thread","turnId":turn,"metadata":{}}})]);
        }
        if index==0{
            frames.extend([
                json!({"method":"thread/status/changed","params":{"threadId":"native-thread","status":{"type":"idle"}}}),
                json!({"id":8,"result":{"turn":{"id":"held-owner-turn","status":"inProgress"}}}),
                json!({"method":"item/completed","params":{"threadId":"native-thread","turnId":"held-owner-turn","item":{"type":"agentMessage","text":"held-answer"}}}),
                json!({"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"held-owner-turn","status":"completed"}}})]);
        }
        Ok(Box::new(Server{index,frames:frames.into()}))
    }
    pub(crate) fn factory(name:&str,stop:Stop,_:&V)->Option<std::result::Result<Box<dyn Native>,String>>{
        assert_eq!(name,"Codex");
        Some(Ok(Box::new(Codex{partial:None,held:None,stop,exe:"fixture.exe".into(),chat:None,system:String::new(),effort:String::new(),
            timeout:SETUP,old:V::Null,next:None,seen:None,noted:Default::default(),sink:None,spawn:server})))
    }
    #[test]
    fn resume_rechecks_sandbox_and_rejects_policy_errors_before_input(){
        for bad in [json!({"id":6,"error":{"code":-1,"message":"approval required"}}),
            json!({"id":6,"error":{"code":-32602,"message":"thread not found","data":{"moderation":true}}}),
            json!({"method":"turn/moderationMetadata","params":{"threadId":"native-thread"}}),
            {let mut v=handshake().pop().unwrap();v["result"]["sandbox"]["networkAccess"]=json!(true);v}] {
            let mut frames=handshake();frames[5]=bad;
            let (mut c,sent)=conn(frames);
            assert!(c.setup(Path::new("."),"fixture","system",Some("native-thread")).is_err());
            assert_eq!(sent.lock().unwrap().last().unwrap()["method"],"thread/resume");
        }
    }

    #[derive(Default)]
    struct ScriptState { frames: VecDeque<Vec<V>>, sent: Vec<Vec<V>>, spawns: usize, stop_on_complete: bool }
    thread_local! { static SCRIPTS: std::cell::RefCell<ScriptState> = std::cell::RefCell::new(ScriptState::default()); }
    struct Scripted { index: usize, frames: VecDeque<V>, stop_on_complete: bool }
    impl Wire for Scripted {
        fn running(&mut self) -> bool { true }
        fn send(&mut self, v: V, _: Instant, _: &Stop) -> Result<()> {
            SCRIPTS.with(|s| s.borrow_mut().sent[self.index].push(v));
            Ok(())
        }
        fn recv(&mut self, _: Instant, stop: &Stop) -> Result<V> {
            let v=self.frames.pop_front().ok_or_else(||Fail::Error("fixture empty".into()))?;
            if self.stop_on_complete && v["method"]=="turn/completed" { stop.set(); }
            Ok(v)
        }
        fn drain(&mut self) -> Vec<V> { self.frames.drain(..).collect() }
    }
    pub(super) fn script_spawn(_: &Path, _: &Path) -> Result<Box<dyn Wire>> {
        SCRIPTS.with(|cell| {
            let mut s=cell.borrow_mut();
            let frames=s.frames.pop_front().ok_or_else(||Fail::Error("no scripted thread".into()))?;
            let index=s.sent.len();
            s.sent.push(Vec::new());
            s.spawns+=1;
            Ok(Box::new(Scripted{index,frames:frames.into(),stop_on_complete:s.stop_on_complete}) as Box<dyn Wire>)
        })
    }
    pub(super) fn install(frames: Vec<Vec<V>>) {
        SCRIPTS.with(|s| *s.borrow_mut()=ScriptState{frames:frames.into(),..Default::default()});
    }
    fn stop_next_completion() {
        SCRIPTS.with(|s| s.borrow_mut().stop_on_complete=true);
    }
    pub(super) fn sent_methods(index: usize) -> Vec<String> {
        SCRIPTS.with(|s| s.borrow().sent[index].iter().filter_map(|v|v["method"].as_str().map(String::from)).collect())
    }
    pub(super) fn spawns() -> usize { SCRIPTS.with(|s| s.borrow().spawns) }
    // Captured from the genuine 0.179.0 client with the Python loopback provider,
    // in a guest with no account, project disk or internet. Replace only the fake
    // auth/provider fields and account for the extra sign-in RPC. Never ship this adapter.
    fn stable_frames() -> Vec<Vec<V>> {
        let mut groups=Vec::new();
        let mut frames=Vec::new();
        for line in include_str!("codex_offline_0179.jsonl").lines(){
            if frames.is_empty() {
                let mut h=handshake(); h.pop();
                h[0]["result"]["userAgent"]=json!("codex_cli_rs/0.179.0 (fixture)");
                h[1]["result"]["data"].as_array_mut().unwrap().push(json!({"name":"unified_exec","enabled":true}));
                frames=h;
            }
            let v:V=serde_json::from_str(&line.replace(r#""modelProvider":"fixture""#,r#""modelProvider":"openai""#)).unwrap();
            let done=v["method"]=="turn/completed";
            frames.push(v);
            if done {groups.push(std::mem::take(&mut frames))}
        }
        assert!(frames.is_empty() && groups.len()==2);
        groups
    }
    const TEST_MODEL:&str="gpt-6.3-astra";
    fn stable_two(root:&Path)->(V,Vec<V>) {
        let mut c=codex_at(root,Stop::new());
        let mut messages=vec![crate::user("two calls")];
        for (id,output) in [("call_a","one\n"),("call_b","two\n")] {
            let (parts,_,why)=c.call(TEST_MODEL,&messages,&mut |_|{},false).unwrap();
            assert_eq!(why,"tool_use");
            assert_eq!(parts,json!([{"type":"tool_use","id":id,"name":"shell","input":{"script":format!("printf '{}\\n'",output.trim())}}]).as_array().unwrap().clone());
            messages.push(json!({"role":"assistant","content":parts}));
            messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":output,"is_error":false}]}));
            // The call waits: the cursor names it, and no other process could open this thread.
            let cursor=c.checkpoint().unwrap();
            assert_eq!((&cursor["pending"],cursor.get("turn")),(&json!(id),None));
            c.restore_cursor(cursor);
        }
        let (parts,used,why)=c.call(TEST_MODEL,&messages,&mut |_|{},false).unwrap();
        assert_eq!(why,"end_turn");assert_eq!(parts[0]["text"],"one two");
        assert_eq!(used["input_tokens"],200);
        messages.push(json!({"role":"assistant","content":parts}));
        messages.push(crate::user("repeat outputs"));
        (c.checkpoint().unwrap(),messages)
    }
    #[test]
    fn test_stable_two_shell_calls_and_cold_reopen_with_recorded_frames() {
        let root=scratch("wire");
        install(stable_frames());
        let (old,messages)=stable_two(&root);
        let mut c=codex_at(&root,Stop::new());
        c.restore_cursor(old.clone());
        let (parts,used,why)=c.call(TEST_MODEL,&messages,&mut |_|{},false).unwrap();
        assert_eq!(why,"end_turn");assert_eq!(parts[0]["text"],"one two");
        assert_eq!(used["input_tokens"],100);
        let new=c.checkpoint().unwrap();
        assert_eq!(old["id"],new["id"]); assert_ne!(old["turn"],new["turn"]);
        assert_eq!(spawns(),2);
        assert_eq!(&sent_methods(1)[6..],["thread/resume","turn/start"]);
        SCRIPTS.with(|s|{
            let s=s.borrow();
            let sent=&s.sent[0];
            let replies:Vec<_>=sent.iter().filter_map(|v|v.get("result")).collect();
            assert_eq!(replies.len(),2);
            for (i,expected) in ["one\n","two\n"].iter().enumerate(){
                assert_eq!(replies[i], &json!({"contentItems":[{"type":"inputText","text":expected}],"success":true}));
            }
            assert_eq!(s.sent[1].last().unwrap()["params"]["input"][0]["text"],"repeat outputs");
        });
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn test_stable_rejects_missing_changed_or_unbound_tool_announcements() {
        let root=scratch("badwire");
        for variant in 0..12 {
            let mut all=stable_frames();
            let f=&mut all[0];
            let n=f.iter().position(|v|v["method"]=="item/tool/call").unwrap();
            match variant {
                0=>{f.remove(n-1);},
                1=>f[n]["params"]["supportedResultFormat"]=V::Null,
                2=>f[n]["params"]["supportedResultFormat"]=json!("other"),
                3=>f[n]["params"]["arguments"]["script"]=json!("different"),
                4=>f[n-1]["params"]["item"]["id"]=json!("other"),
                5=>f[n-1]["params"]["item"]["namespace"]=json!("other"),
                6=>f[n-1]["params"]["item"]["extra"]=json!(true),
                7=>f[n-1]["params"]["item"]["status"]=json!("completed"),
                8=>f[n-1]["params"]["item"]["arguments"]["memory"]=json!(true),
                9=>f[n]["params"]["tool"]=json!("exec_command"),
                10=>f[5]["result"]["thread"]["modelProvider"]=json!("another"),
                _=>f[5]["result"]["sandbox"]["networkAccess"]=json!(true),
            }
            install(all);
            assert!(codex_at(&root,Stop::new()).call(TEST_MODEL,&[crate::user("two calls")],&mut |_|{},false).is_err(),"variant {variant}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn test_stable_rejects_inconsistent_echo_or_usage_replay() {
        let root=scratch("echo");
        for variant in 0..5 {
            let mut all=stable_frames(); let f=&mut all[0];
            let n=f.iter().position(|v|v["method"]=="item/tool/call").unwrap()+1;
            match variant {
                0=>f[n]["params"]["item"]["success"]=json!(false),
                1=>f[n]["params"]["item"]["contentItems"][0]["text"]=json!("changed"),
                2=>f[n]["params"]["item"]["arguments"]["script"]=json!("different"),
                3=>f[n]["params"]["item"]["id"]=json!("other"),
                _=>{f.remove(n);},
            }
            install(all);
            let mut c=codex_at(&root,Stop::new());
            let mut messages=vec![crate::user("two calls")];
            let (parts,_,_)=c.call(TEST_MODEL,&messages,&mut |_|{},false).unwrap();
            messages.push(json!({"role":"assistant","content":parts}));
            messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"call_a","content":"one\n","is_error":false}]}));
            c.restore_cursor(c.checkpoint().unwrap());
            assert!(c.call(TEST_MODEL,&messages,&mut |_|{},false).is_err());
            assert!(c.checkpoint().is_none() && c.held.is_none());
            assert_eq!(spawns(),1);
        }
        install(stable_frames());
        let (old,messages)=stable_two(&root);
        for variant in 0..5 {
            let mut frames=stable_frames().pop().unwrap();
            let n=frames.iter().position(|v|v["method"]=="thread/tokenUsage/updated").unwrap();
            match variant {
                0=>frames[n]["params"]["turnId"]=json!("other"),
                1=>frames[n]["params"]["tokenUsage"]["total"]["inputTokens"]=json!(88),
                2=>frames[n]["params"]["threadId"]=json!("other"),
                3=>frames.insert(n,frames[n].clone()),
                _=>frames[6]["params"]["status"]["activeFlags"]=json!(["waitingOnApproval"]),
            }
            install(vec![frames]);
            let mut c=codex_at(&root,Stop::new());
            c.restore_cursor(old.clone());
            assert!(c.call(TEST_MODEL,&messages,&mut |_|{},false).is_err());
            assert!(c.checkpoint().is_none());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    /// A work folder that is there after all when it is to be made is looked at like any other. A link that leads nowhere is such a
    /// one every time, two chats that start at once are one only sometimes. A link is refused.
    #[cfg(unix)]
    #[test]
    fn a_work_folder_that_appears_meanwhile_is_no_fault() {
        let root=scratch("folder");
        std::os::unix::fs::symlink(root.join("nowhere"),root.join("codex-work")).unwrap();
        install(vec![]);
        let e=codex_at(&root,Stop::new()).call("fixture",&[crate::user("go")],&mut |_|{},false).unwrap_err();
        assert_eq!((e.msg().as_str(),spawns()),("Unsafe Codex work directory.",0));
        std::fs::remove_dir_all(root).unwrap();
    }
    fn frame(all:&[V],method:&str,call:&str)->usize {
        all.iter().position(|v|v["method"]==method && (call.is_empty() || v["params"]["item"]["id"]==call || v["params"]["callId"]==call)).unwrap()
    }
    /// The recording, with both calls in one reply as the installed client sends that: the second is announced and asked for while
    /// the first waits for its answer, and one usage report comes behind both.
    fn one_reply()->Vec<Vec<V>> {
        let mut all=stable_frames();
        let f=&mut all[0];
        let done=f.remove(frame(f,"item/completed","call_a"));
        f.remove(frame(f,"thread/tokenUsage/updated",""));
        f.insert(frame(f,"item/tool/call","call_b")+1,done);
        all
    }
    /// Both are answered in their turn. What Codex says of each must still fit it, or the turn ends before anything else runs.
    #[test]
    fn two_calls_in_one_reply_are_answered_in_turn() {
        let root=scratch("reply");
        install(one_reply());
        let (old,messages)=stable_two(&root);
        assert_eq!(spawns(),1);
        let mut c=codex_at(&root,Stop::new());
        c.restore_cursor(old);
        assert_eq!(c.call(TEST_MODEL,&messages,&mut |_|{},false).unwrap().2,"end_turn");
        const UNMATCHED:&str="Unmatched or unsupported Codex guest tool event.";
        type Change=fn(&mut Vec<V>);
        let changes:[(Change,&[&str],&str);6]=[
            (|_|{},&["call_a","call_b"],"end_turn"),
            (|f|{f.remove(frame(f,"item/completed","call_a"));},&["call_a","call_b"],"Codex did not finish the guest tool exchange."),
            (|f|{let n=frame(f,"item/completed","call_a");f[n]["params"]["item"]["contentItems"][0]["text"]=json!("two\n")},&["call_a","call_b"],UNMATCHED),
            (|f|{let n=frame(f,"item/started","call_b");f[n]["params"]["item"]["id"]=json!("call_a")},&["call_a"],UNMATCHED),
            (|f|{f.remove(frame(f,"item/started","call_b"));},&["call_a"],"Codex requested an unsupported tool. No command ran."),
            (|f|{let n=frame(f,"item/tool/call","call_b");f[n]["params"]["arguments"]["script"]=json!("printf 'one\\n'")},&["call_a"],
                "Codex requested an unsupported tool. No command ran."),
        ];
        for (n,(change,ran,end)) in changes.into_iter().enumerate() {
            let mut all=one_reply();
            change(&mut all[0]);
            install(all);
            let mut c=codex_at(&root,Stop::new());
            let mut messages=vec![crate::user("two calls")];
            let mut given=vec![];
            let last=loop {
                let parts=match c.call(TEST_MODEL,&messages,&mut |_|{},false) {
                    Ok((parts,_,why)) if why=="tool_use"=>parts,
                    Ok((_,_,why))=>break why,
                    Err(e)=>break e.msg(),
                };
                let id=crate::s(&parts[0]["id"]).to_string();
                messages.push(json!({"role":"assistant","content":parts}));
                messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":if id=="call_a" {"one\n"} else {"two\n"},"is_error":false}]}));
                given.push(id);
                c.restore_cursor(c.checkpoint().unwrap());
            };
            assert_eq!((given,last.as_str()),(ran.iter().map(|x|x.to_string()).collect::<Vec<_>>(),end),"change {n}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    /// organic.shell's words, and the call gets no answer.
    #[test]
    fn a_shell_call_without_a_script_is_refused_in_plain_words() {
        let root=scratch("script");
        let mut all=stable_frames();
        let other=json!({"command":["bash","-lc","ls"]});
        let (told,asked)=(frame(&all[0],"item/started","call_a"),frame(&all[0],"item/tool/call","call_a"));
        all[0][told]["params"]["item"]["arguments"]=other.clone();
        all[0][asked]["params"]["arguments"]=other;
        install(all);
        let mut c=codex_at(&root,Stop::new());
        let e=c.call(TEST_MODEL,&[crate::user("two calls")],&mut |_|{},false).unwrap_err();
        assert_eq!(e.msg(),"Unexpected or incomplete shell call. No command ran.");
        assert!(c.checkpoint().is_none() && c.held.is_none());
        assert!(SCRIPTS.with(|s|s.borrow().sent[0].iter().all(|v|v.get("result").is_none())));
        std::fs::remove_dir_all(root).unwrap();
    }
    pub(super) fn turn_script(thread: &str, turn: &str, answer: &str) -> Vec<V> {
        let mut frames=handshake();
        frames[5]["result"]["thread"]["id"]=json!(thread);
        frames.extend([
            json!({"id":7,"result":{"turn":{"id":turn,"status":"inProgress","error":null}}}),
            json!({"method":"turn/started","params":{"threadId":thread,"turn":{"id":turn,"status":"inProgress","error":null,"items":[]}}}),
            json!({"method":"item/completed","params":{"threadId":thread,"turnId":turn,"item":{"type":"agentMessage","text":answer}}}),
            json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":turn,"status":"completed","error":null}}}),
        ]);
        frames
    }
    pub(super) fn scratch(tag: &str) -> PathBuf {
        let root=std::env::temp_dir().join(format!("baryframe-codex-{tag}-{}",crate::token_hex(9)));
        std::fs::create_dir_all(&root).unwrap();
        root
    }
    pub(super) fn codex_at(root: &Path, stop: Stop) -> Codex {
        Codex{partial:None,held:None,stop,exe:"fixture.exe".into(),chat:Some(root.join("chat.jsonl")),
            system:"system".into(),effort:String::new(),timeout:SETUP,old:V::Null,next:None,seen:None,
            noted:Default::default(),sink:None,spawn:script_spawn}
    }
    pub(super) fn sink_notes(c: &mut Codex) -> Arc<Mutex<Vec<String>>> {
        let notes=Arc::new(Mutex::new(Vec::new()));
        let seen=notes.clone();
        c.status_sink(Arc::new(move |e| if let crate::ledger::Ev::Notice(text)=e { seen.lock().unwrap().push(text) }));
        notes
    }
    pub(super) fn first_call(root: &Path, thread: &str, answer: &str) -> V {
        install(vec![turn_script(thread,"turn-1",answer)]);
        let mut c=codex_at(root,Stop::new());
        c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
        c.checkpoint().unwrap()
    }
    pub(super) fn resume_messages(answer: &str, next: &str) -> Vec<V> {
        vec![crate::user("original"),json!({"role":"assistant","content":[crate::text(answer)]}),crate::user(next)]
    }

    #[test]
    fn test_lifecycle_with_items_invalidates_native_resume() {
        let root=scratch("lifecycle");
        let mut frames=turn_script("thread-life","turn-life","answer");
        let invalid=json!({"method":"turn/started","params":{"threadId":"thread-life","turn":{"id":"turn-life","status":"inProgress","error":null,"items":[{"type":"agentMessage","text":"not metadata"}]}}});
        frames.insert(8,invalid);
        install(vec![frames]);
        let mut c=codex_at(&root,Stop::new());
        let notes=sink_notes(&mut c);
        // As turn::run does, so that what is stripped is collected.
        let (step,_)=organic::capture("chat",false,||c.call("fixture",&[crate::user("first")],&mut |_|{},false));
        let (parts,_,reason)=step.unwrap();
        assert_eq!(reason,"end_turn");
        assert_eq!(crate::s(&parts[0]["text"]),"answer");
        assert!(c.held.is_none());
        assert!(c.checkpoint().is_none());
        assert_eq!(*notes.lock().unwrap(),["Codex: event turn/started stripped; native resume invalidated."]);
        let _=std::fs::remove_dir_all(&root);
    }
    #[test]
    fn test_missing_thread_rebuilds() {
        let root=scratch("missing");
        let old=first_call(&root,"thread-one","answer");
        assert_eq!(old["id"],"thread-one");
        let mut gone=handshake();
        gone[5]=json!({"id":6,"error":{"code":-32602,"message":"no rollout found for thread id thread-one"}});
        install(vec![gone,turn_script("thread-two","turn-2","rebuilt")]);
        let mut c=codex_at(&root,Stop::new());
        c.restore_cursor(old);
        let notes=sink_notes(&mut c);
        let (_,_,reason)=c.call("fixture",&resume_messages("answer","second"),&mut |_|{},false).unwrap();
        assert_eq!(reason,"end_turn");
        let new=c.checkpoint().unwrap();
        assert_eq!(new["id"],"thread-two");
        assert_ne!(new["id"],"thread-one");
        assert!(notes.lock().unwrap().iter().any(|n|n.contains("Native Codex history expired. Restoring from the FreeHand conversation.")));
        assert_eq!(spawns(),2);
        assert!(sent_methods(0).contains(&"thread/resume".to_string()));
        let sent=SCRIPTS.with(|s|s.borrow().sent[1].clone());
        let input=sent.iter().find(|v|v["method"]=="turn/start").unwrap();
        assert!(crate::s(&input["params"]["input"][0]["text"]).contains("original"));
        let _=std::fs::remove_dir_all(&root);
    }
    #[test]
    fn test_other_resume_error_never_replays() {
        let root=scratch("resume-error");
        let old=first_call(&root,"thread-one","answer");
        let mut bad=handshake();
        bad[5]=json!({"id":6,"error":{"code":-1,"message":"temporary failure"}});
        install(vec![bad]);
        let mut c=codex_at(&root,Stop::new());
        c.restore_cursor(old);
        let err=c.call("fixture",&resume_messages("answer","second"),&mut |_|{},false).unwrap_err();
        assert!(err.msg().contains("temporary failure"),"{}",err.msg());
        assert_eq!(spawns(),1);
        assert!(sent_methods(0).contains(&"thread/resume".to_string()));
        assert!(!sent_methods(0).contains(&"thread/start".to_string()));
        let _=std::fs::remove_dir_all(&root);
    }
    #[test]
    fn test_wrong_thread_cannot_ask_for_shell() {
        let mut wrong=call(9,"a");
        wrong["params"]["threadId"]=json!("other");
        let (result,notices)=organic::capture("test",true,|| {
            let (mut c,_)=conn(vec![wrong]);
            c.listen(Instant::now()+SETUP)
        });
        assert!(result.unwrap_err().msg().contains("another conversation"));
        assert!(notices.iter().any(|n|n["kind"]=="wrong thread or turn"));
    }
    #[test]
    fn test_delayed_usage_does_not_double_the_context() {
        let root=scratch("usage");
        let mut frames=handshake();
        frames[5]["result"]["thread"]["id"]=json!("thread-usage");
        frames.push(json!({"id":7,"result":{"turn":{"id":"turn-usage","status":"inProgress","error":null}}}));
        for _ in 0..2 {
            frames.push(json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-usage","turnId":"turn-usage",
                "tokenUsage":{"modelContextWindow":258400,"last":{"inputTokens":100,"cachedInputTokens":60,"cacheWriteInputTokens":0,"outputTokens":10}}}}));
        }
        frames.extend([
            json!({"method":"item/completed","params":{"threadId":"thread-usage","turnId":"turn-usage","item":{"type":"agentMessage","text":"done"}}}),
            json!({"method":"turn/completed","params":{"threadId":"thread-usage","turn":{"id":"turn-usage","status":"completed","error":null}}}),
        ]);
        install(vec![frames]);
        let mut c=codex_at(&root,Stop::new());
        let (_,usage,_)=c.call("fixture",&[crate::user("test")],&mut |_|{},false).unwrap();
        assert_eq!(usage["context_tokens"],110);
        let mut ledger=crate::ledger::Session::blank(&root.join("usage.jsonl"),crate::ledger::quiet());
        ledger.apply(json!({"kind":"usage","value":usage,"model":"fixture"})).unwrap();
        assert_eq!((ledger.tokens,ledger.cached,ledger.used),(220,120,110));
        let _=std::fs::remove_dir_all(&root);
    }
    #[test]
    fn test_stop_and_failure() {
        let root=scratch("stop");
        let old=first_call(&root,"thread-stop","before-stop");
        install(vec![turn_script("thread-stop","turn-stop","during-stop")]);
        stop_next_completion();
        let mut stopped=codex_at(&root,Stop::new());
        stopped.restore_cursor(old);
        let err=stopped.call("fixture",&resume_messages("before-stop","during-stop"),&mut |_|{},false).unwrap_err();
        assert!(matches!(err,Fail::Stopped));
        assert!(stopped.held.is_none());
        assert!(stopped.checkpoint().is_none());

        stopped.stop=Stop::new();
        install(vec![turn_script("thread-after-stop","turn-after","after")]);
        stopped.call("fixture",&[crate::user("after-stop")],&mut |_|{},false).unwrap();
        assert!(sent_methods(0).contains(&"thread/start".to_string()));
        assert!(!sent_methods(0).contains(&"thread/resume".to_string()));
        let after=stopped.checkpoint().unwrap();

        let mut failed=codex_at(&root,Stop::new());
        failed.restore_cursor(after);
        let mut failure=handshake();
        failure[5]["result"]["thread"]["id"]=json!("thread-after-stop");
        failure.extend([
            json!({"id":7,"result":{"turn":{"id":"turn-fail","status":"inProgress","error":null}}}),
            json!({"method":"turn/completed","params":{"threadId":"thread-after-stop","turn":{"id":"turn-fail","status":"failed","error":{"message":"usage limit reached"}}}}),
        ]);
        install(vec![failure]);
        let err=failed.call("fixture",&resume_messages("after","during-failure"),&mut |_|{},false).unwrap_err();
        assert!(err.msg().contains("usage limit reached"),"{}",err.msg());
        assert!(failed.held.is_none());
        assert!(failed.checkpoint().is_none());

        install(vec![turn_script("thread-fresh","turn-fresh","fresh")]);
        failed.call("fixture",&[crate::user("next")],&mut |_|{},false).unwrap();
        assert!(sent_methods(0).contains(&"thread/start".to_string()));
        assert!(!sent_methods(0).contains(&"thread/resume".to_string()));
        let _=std::fs::remove_dir_all(&root);
    }

    /// test_codex.py::test_compaction_stays_with_codex: with a saved thread, Codex writes the handoff in that thread from
    /// the instruction alone. With none, it writes it in one ephemeral thread that has no tool and is not saved. Each step
    /// has a client of its own, as App.equip gives each turn and each Summarize now.
    #[test]
    fn test_compaction_stays_with_codex() {
        use crate::provider::{Backend,NATIVE_HANDOFF};
        let root=scratch("compact");
        let open=|name:&str|->crate::ledger::Shared{Arc::new(Mutex::new(crate::ledger::Session::open(&root.join(name),crate::ledger::quiet()).unwrap()))};
        let backend=|model:&str|{let stop=Stop::new();Backend::around("Codex",model,&json!({}),stop.clone(),Box::new(codex_at(&root,stop)))};
        let run=|sess:&crate::ledger::Shared,prompt:&str|crate::turn::run(sess,&mut backend("fixture"),crate::turn::Run{model:"fixture".into(),
            prompt:prompt.into(),steps:3,wait:60,mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
            execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("no command runs")}),actions:vec![]});
        let sent=|i:usize,m:&str|SCRIPTS.with(|s|s.borrow().sent[i].iter().filter(|v|v["method"]==m).map(|v|v["params"].clone()).collect::<Vec<V>>());
        let sess=open("chat.jsonl");
        install(vec![turn_script("thread-one","turn-1","VM_OK"),turn_script("thread-one","turn-2","short memo"),turn_script("thread-two","turn-3","VM_OK")]);
        run(&sess,"context-before-handoff").unwrap();
        assert_eq!(sess.lock().unwrap().claude_cursor["id"],"thread-one");
        crate::turn::compact(&sess,&mut backend("fixture"),"fixture","context limit",false,false).unwrap();
        assert_eq!(sent(1,"thread/resume")[0]["threadId"],"thread-one");
        let asked=crate::s(&sent(1,"turn/start")[0]["input"][0]["text"]).to_string();
        assert_eq!(asked,format!("{}{NATIVE_HANDOFF}",crate::prompt::HANDOFF));
        assert!(asked.contains("Write a concise handoff") && !asked.contains("<transcript>"));
        assert_eq!(sess.lock().unwrap().memory,"short memo");
        assert!(sess.lock().unwrap().claude_cursor.is_null());
        run(&sess,"continue").unwrap();
        assert_eq!(sent(2,"thread/start").len(),1);
        let first=crate::s(&sent(2,"turn/start")[0]["input"][0]["text"]).to_string();
        assert!(first.contains("short memo"));
        // The brief keeps the newest two owner messages verbatim; older context is the memo's job.
        assert_eq!(first.matches("context-before-handoff").count(),1);
        // A model with a small-sounding name and no thread to finish: the summary still goes to Codex, in a thread it does not save.
        let other=open("other.jsonl");
        other.lock().unwrap().message("user",vec![crate::text("loose-context")],V::Null).unwrap();
        let mut plain=turn_script("thread-eph","turn-e","plain memo");
        plain[5]["result"]["model"]=json!("gpt-test-mini");
        install(vec![plain.clone()]);
        crate::turn::compact(&other,&mut backend("gpt-test-mini"),"gpt-test-mini","Summarize now",false,false).unwrap();
        assert_eq!(other.lock().unwrap().memory,"plain memo");
        let start=&sent(0,"thread/start")[0];
        assert_eq!((start["model"].as_str(),start["ephemeral"].clone(),start["baseInstructions"].as_str()),(Some("gpt-test-mini"),json!(true),Some(PLAIN)));
        assert!(start.get("dynamicTools").is_none());
        let told=crate::s(&sent(0,"turn/start")[0]["input"][0]["text"]).to_string();
        assert!(told.contains("loose-context") && told.contains("<transcript>"));
        assert_eq!(spawns(),1);
        // A tool call in that thread receives only an explicit denial. No execution result or handoff is saved.
        let third=open("third.jsonl");
        third.lock().unwrap().message("user",vec![crate::text("loose-context")],V::Null).unwrap();
        plain[8]=json!({"id":9,"method":"item/tool/call","params":{"threadId":"thread-eph","turnId":"turn-e","tool":"shell","callId":"x1","arguments":{"script":"ls"}}});
        install(vec![plain]);
        let e=crate::turn::compact(&third,&mut backend("gpt-test-mini"),"gpt-test-mini","Summarize now",false,false).unwrap_err();
        assert_eq!(e.msg(),"Codex called a tool in a plain-text turn. No command ran.");
        assert!(third.lock().unwrap().memory.is_empty());
        let answers=SCRIPTS.with(|s|s.borrow().sent[0].iter().filter(|v|v.get("result").is_some()).cloned().collect::<Vec<_>>());
        assert_eq!(answers,vec![json!({"id":9,"result":{"success":false,"errorMessage":"Not available."}})]);
        let _=std::fs::remove_dir_all(&root);
    }

    /// SignedCodex.turn (codex_cli.py:477-481) and providers.context_limit: the size a thread reports is kept with the
    /// model that thread ran, so a later thread of another model that reports none is not given it. A thread retired in
    /// the same step has been closed by then (native.py:118), so its size is not kept. And a completed turn with no text
    /// is Python's "no answer" (codex_cli.py:412).
    #[test]
    fn the_reported_size_belongs_to_its_model_and_a_thread_still_in_use(){
        let root=scratch("seen");
        let usage=|thread:&str,turn:&str,w:u64|json!({"method":"thread/tokenUsage/updated","params":{"threadId":thread,"turnId":turn,
            "tokenUsage":{"modelContextWindow":w,"last":{}}}});
        let mut sized=turn_script("thread-a","turn-a","one");
        sized.insert(8,usage("thread-a","turn-a",200000));
        let mut other=turn_script("thread-b","turn-b","two");
        other[5]["result"]["model"]=json!("other-model");
        let mut retired=turn_script("thread-c","turn-c","three");
        retired.insert(8,json!({"method":"turn/started","params":{"threadId":"thread-c","turn":{"id":"turn-c","status":"inProgress","error":null,
            "items":[{"type":"agentMessage","text":"not metadata"}]}}}));
        retired.insert(9,usage("thread-c","turn-c",300000));
        install(vec![sized,other,retired,turn_script("thread-d","turn-d","  ")]);
        let mut c=codex_at(&root,Stop::new());
        let heard=Arc::new(Mutex::new(Vec::new()));
        let ear=heard.clone();
        c.status_sink(Arc::new(move|e|if let crate::ledger::Ev::Seen(m,w)=e {ear.lock().unwrap().push((m,w))}));
        let first=("fixture".to_string(),200000u64);
        c.call("fixture",&[crate::user("first")],&mut |_|{},false).unwrap();
        assert_eq!(c.seen(),Some(first.clone()));
        let limit=|mid:&str,seen:Option<&(String,u64)>|crate::provider::context_limit(&json!({}),"Codex",mid,None,seen);
        c.close();
        c.call("other-model",&[crate::user("second")],&mut |_|{},false).unwrap();
        assert_eq!(c.seen(),Some(first.clone()));
        assert_eq!((limit("other-model",c.seen().as_ref()),limit("other-model",None)),(203640,203640));
        assert_eq!((limit("fixture",c.seen().as_ref()),limit("fixture",None)),(154000,203640));
        c.close();
        let (parts,_,why)=c.call("fixture",&[crate::user("third")],&mut |_|{},false).unwrap();
        assert_eq!((crate::s(&parts[0]["text"]),why.as_str()),("three","end_turn"));
        assert!(c.held.is_none() && c.checkpoint().is_none());
        assert_eq!(c.seen(),Some(first.clone()));
        assert_eq!(*heard.lock().unwrap(),vec![first]);
        c.close();
        let e=c.call("fixture",&[crate::user("fourth")],&mut |_|{},false).unwrap_err();
        assert_eq!(e.msg(),"Codex returned no answer. No command ran. If this repeats, open Codex once so it saves its model list, then try again.");
        assert_eq!(spawns(),4);
        let _=std::fs::remove_dir_all(&root);
    }

    // ---- owner turns through turn::run, with scripted processes. The Claude Code tests use the same desk. ----
    use crate::provider::{Active,Backend};
    pub(crate) struct Desk { root:PathBuf, pub(crate) sess:crate::ledger::Shared, pub(crate) ran:Arc<Mutex<Vec<String>>> }
    impl Drop for Desk { fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.root); } }
    impl Desk {
        pub(crate) fn new(tag:&str)->Self {
            let root=scratch(tag);
            Desk{sess:Self::open(&root),root,ran:Default::default()}
        }
        fn open(root:&Path)->crate::ledger::Shared {
            Arc::new(Mutex::new(crate::ledger::Session::open(&root.join("chat.jsonl"),crate::ledger::quiet()).unwrap()))
        }
        /// The chat is read from its file again, as when the app starts.
        pub(crate) fn reopen(&mut self) {self.sess=Self::open(&self.root)}
        pub(crate) fn cursor(&self)->V {self.sess.lock().unwrap().claude_cursor.clone()}
        /// One owner turn. ran keeps every script the model had run.
        pub(crate) fn turn(&self,client:&mut Backend,model:&str,prompt:&str,steps:u32,shell:&dyn Fn(&str)->Result<(String,i32)>)->Result<()> {
            let ran=self.ran.clone();
            crate::turn::run(&self.sess,client,crate::turn::Run{model:model.into(),prompt:prompt.into(),steps,wait:60,
                mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
                execute:Box::new(move|script:&str,_:u64,_:&Stop|{ran.lock().unwrap().push(script.into());shell(script)}),actions:vec![]})
        }
        /// The next turn's client. As in App, what the last turn left running goes back to its chat, and from there to this one.
        pub(crate) fn next(&self,mut last:Backend,mut next:Backend)->Backend {
            crate::app::keep_native(&self.sess,&mut last);
            let mut s=self.sess.lock().unwrap();
            let Active::Native(n)=&mut next.active else {panic!("a native client")};
            if let Some(h)=s.codex.take() {n.accept_held(h)}
            if let Some(h)=s.claude.take() {n.accept_claude(h)}
            drop(s);
            next
        }
        pub(crate) fn effort(client:&mut Backend,level:&str) {
            let Active::Native(n)=&mut client.active else {panic!("a native client")};
            n.effort(level.into())
        }
    }
    pub(super) fn client(k:&Desk)->Backend {
        let stop=Stop::new();
        Backend::around("Codex","fixture",&json!({}),stop.clone(),Box::new(codex_at(&k.root,stop)))
    }
    /// The texts each waiting call of one process was answered with, and whether as a success.
    pub(super) fn given(run:usize)->Vec<(Vec<String>,bool)> {
        SCRIPTS.with(|s|s.borrow().sent[run].iter().filter_map(|v|v["result"]["contentItems"].as_array().map(|xs|
            (xs.iter().map(|x|crate::s(&x["text"]).to_string()).collect(),v["result"]["success"]==true))).collect())
    }
    /// What one process was given to begin its turns with.
    pub(super) fn told(run:usize)->Vec<String> {
        SCRIPTS.with(|s|s.borrow().sent[run].iter().filter(|v|v["method"]=="turn/start")
            .map(|v|crate::s(&v["params"]["input"][0]["text"]).to_string()).collect())
    }
    /// A thread that calls the shell once.
    pub(super) fn calls(thread:&str,turn:&str,id:u32,key:&str,args:V)->Vec<V> {
        let mut frames=turn_script(thread,turn,"unused");
        frames.truncate(8);
        let mut ask=call(id,key);
        ask["params"]["threadId"]=json!(thread);ask["params"]["turnId"]=json!(turn);ask["params"]["arguments"]=args;
        frames.push(ask);
        frames
    }
    /// One thread that calls the shell once and, when it has the result, finishes with these words.
    pub(super) fn call_then(args:V,words:&str)->Vec<V> {
        let mut frames=calls("thread-one","turn-1",9,"a",args);
        frames.extend(turn_script("thread-one","turn-1",words).split_off(8));
        frames
    }
    const MEMO:&str="Goal, decisions, verified state, files and the next action are all written down here.";
    /// session.py:458-470: a handoff sent in a shell call replaces the ledger. The thread that sent it ends, and the next
    /// step opens a new one that is given the handoff, the owner's request and the result of that call.
    #[test]
    fn a_handoff_in_a_shell_call_opens_a_new_thread(){
        let k=Desk::new("memory");
        install(vec![calls("thread-one","turn-1",9,"a",json!({"script":"printf one","memory":MEMO})),turn_script("thread-two","turn-2","finished")]);
        k.turn(&mut client(&k),"fixture","the owner's request",5,&|_|Ok(("one".into(),0))).unwrap();
        assert_eq!(k.sess.lock().unwrap().memory,MEMO);
        assert_eq!((spawns(),told(1).len()),(2,1));
        assert!(sent_methods(1).contains(&"thread/start".to_string()));
        assert!([MEMO,"the owner's request","Exit 0"].iter().all(|x|told(1)[0].contains(x)),"{:?}",told(1));
        assert_eq!(k.cursor()["id"],"thread-two");
    }

    // ---- the thread that waits for a shell result (native.Signed.turn, native.waiting) ----
    const PAUSED:&str="Paused at 1 steps. Send \u{201c}continue\u{201d} to resume.";
    /// A turn that ends while the result is still owed leaves the process waiting, whatever ended it: the step limit, or a
    /// command the host gave up on. The owner's next words go in with that result, and nothing starts again.
    #[test]
    fn an_owed_result_goes_to_the_same_thread_with_the_owners_next_words(){
        for deadline in [false,true] {
            let k=Desk::new("owed");
            install(vec![call_then(json!({"script":"printf one"}),"finished")]);
            let mut first=client(&k);
            let e=k.turn(&mut first,"fixture","work",if deadline {5} else {1},&|_|
                if deadline {Err(Fail::Timeout("Shell deadline exceeded.".into()))} else {Ok(("one".into(),0))}).unwrap_err();
            assert_eq!(e.msg(),if deadline {"Shell deadline exceeded."} else {PAUSED});
            assert_eq!(k.cursor()["pending"],"a");
            let mut next=k.next(first,client(&k));
            k.turn(&mut next,"fixture","continue",5,&|_|panic!("no command runs twice")).unwrap();
            let owed=if deadline {"[Host deadline exceeded. Action started; side effects unconfirmed. Do not blindly replay; verify state first.]"}
                else {"Exit 0\none\n[Step limit reached.]"};
            assert_eq!(given(0),[(vec![owed.to_string(),"continue".into()],!deadline)]);
            assert_eq!((spawns(),told(0)),(1,vec!["work".to_string()]));
            assert_eq!((k.cursor().get("pending").cloned(),k.cursor()["id"].clone()),(None,json!("thread-one")));
        }
    }
    /// Stop ends the process that waits, and another effort makes it the wrong one. Either way the chat starts again from the
    /// ledger, where the interruption or the result is written down, and no result is given to a call that was never made.
    #[test]
    fn a_waiting_thread_that_is_gone_or_was_started_otherwise_is_not_answered(){
        for stopped in [true,false] {
            let k=Desk::new("gone");
            install(vec![call_then(json!({"script":"make all"}),"unused"),turn_script("thread-two","turn-2","finished")]);
            let mut first=client(&k);
            let stop=crate::turn::Client::stop(&first);
            let e=k.turn(&mut first,"fixture","run it",1,&|_|if stopped {stop.set();Err(Fail::Stopped)} else {Ok(("built".into(),0))}).unwrap_err();
            assert_eq!(e.msg(),if stopped {Fail::Stopped.msg()} else {PAUSED.into()});
            let mut next=k.next(first,client(&k));
            if !stopped {Desk::effort(&mut next,"high")}
            k.turn(&mut next,"fixture","what happened",5,&|_|panic!("no command runs twice")).unwrap();
            assert_eq!(spawns(),2);
            assert!(sent_methods(1).contains(&"thread/start".to_string()) && !sent_methods(1).contains(&"thread/resume".to_string()));
            assert!(given(0).is_empty() && given(1).is_empty());
            let words=if stopped {"Interrupted while running."} else {"Exit 0"};
            assert!([words,"run it","make all","what happened"].iter().all(|x|told(1)[0].contains(x)),"{:?}",told(1));
            assert_eq!(*k.ran.lock().unwrap(),["make all"]);
        }
    }
    /// A handoff in the middle of a turn is written by the thread that waits: its call is answered with the result, the meter
    /// and the instruction. Then the chat goes on in a new thread.
    #[test]
    fn a_handoff_in_mid_turn_is_written_by_the_thread_that_waits(){
        let k=Desk::new("handoff");
        let mut run=call_then(json!({"script":"printf one"}),MEMO);
        run.insert(8,json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-one","turnId":"turn-1",
            "tokenUsage":{"last":{"inputTokens":400000,"outputTokens":5}}}}));
        install(vec![run,turn_script("thread-two","turn-2","finished")]);
        k.turn(&mut client(&k),"fixture","the owner's request",5,&|_|Ok(("one".into(),0))).unwrap();
        let (said,good)=given(0).remove(0);
        assert_eq!((said.len(),said[0].as_str(),good),(3,"Exit 0\none",true));
        assert!(said[1].contains("[Meter]"));
        assert_eq!(said[2],format!("{}{}",crate::prompt::HANDOFF,crate::provider::NATIVE_HANDOFF));
        assert_eq!(k.sess.lock().unwrap().memory,MEMO);
        assert_eq!((spawns(),told(0).len()),(2,1));
        assert!(sent_methods(1).contains(&"thread/start".to_string()));
        assert!(told(1)[0].contains(MEMO) && told(1)[0].contains("the owner's request"));
        assert_eq!(k.cursor()["id"],"thread-two");
    }
    /// organic.extras and native.Signed.turn: a timing field is logged and the thread goes on, with the owner told once.
    /// Anything unknown ends the saved thread, its words are never shown, and the chat starts again from the ledger.
    #[test]
    fn a_timing_field_keeps_the_thread_and_an_unknown_one_ends_it(){
        let field=|thread:&str,turn:&str,key:&str,value:V|{
            let mut f=turn_script(thread,turn,"one");
            f[8]["params"]["item"][key]=value;
            f
        };
        let k=Desk::new("fields");
        let mut run=field("thread-one","turn-1","durationMs",json!(12));
        let mut later=field("thread-one","turn-2","durationMs",json!(7)).split_off(6);
        later[0]["id"]=json!(8);
        run.extend(later);
        install(vec![run]);
        let mut c=codex_at(&k.root,Stop::new());
        let notes=sink_notes(&mut c);
        let mut rows=vec![crate::user("first")];
        for next in ["second",""] {
            let (step,stripped)=organic::capture("chat",false,||c.call("fixture",&rows,&mut |_|{},false));
            assert_eq!(stripped.iter().map(|n|(crate::s(&n["kind"]),n["keep"]==true)).collect::<Vec<_>>(),[("durationMs",true)]);
            rows.extend([json!({"role":"assistant","content":step.unwrap().0}),crate::user(next)]);
            c.restore_cursor(c.checkpoint().unwrap());
        }
        assert_eq!((spawns(),told(0)),(1,vec!["first".to_string(),"second".into()]));
        assert_eq!(*notes.lock().unwrap(),["Codex: durationMs stripped; native resume kept."]);

        install(vec![field("thread-one","turn-1","future",json!({"payload":"SECRET-PAYLOAD"})),turn_script("thread-two","turn-2","two")]);
        let mut c=codex_at(&k.root,Stop::new());
        let notes=sink_notes(&mut c);
        let mut rows=vec![crate::user("first")];
        let (step,_)=organic::capture("chat",false,||c.call("fixture",&rows,&mut |_|{},false));
        assert!(c.checkpoint().is_none() && c.held.is_none());
        assert_eq!(*notes.lock().unwrap(),["Codex: future stripped; native resume invalidated."]);
        rows.extend([json!({"role":"assistant","content":step.unwrap().0}),crate::user("second")]);
        c.call("fixture",&rows,&mut |_|{},false).unwrap();
        assert_eq!(spawns(),2);
        assert!(sent_methods(1).contains(&"thread/start".to_string()));
        assert!(told(1)[0].contains("first") && told(1)[0].contains("second") && !told(1)[0].contains("SECRET-PAYLOAD"));
    }
    /// organic.shell: a call with an argument FreeHand does not read runs without it and says so, and the thread that holds
    /// such a call is not used again. One without a script ends the turn, and nothing runs.
    #[test]
    fn a_shell_call_with_odd_arguments_runs_without_them_or_not_at_all(){
        let k=Desk::new("arguments");
        install(vec![call_then(json!({"script":"printf one","description":"Say one"}),"unused"),turn_script("thread-two","turn-2","finished")]);
        k.turn(&mut client(&k),"fixture","work",5,&|_|Ok(("one".into(),0))).unwrap();
        assert_eq!((spawns(),given(0).len()),(2,0));
        assert!(told(1)[0].contains("[Unsupported shell arguments ignored.]\\nExit 0") && !told(1)[0].contains("Say one"),"{:?}",told(1));
        install(vec![calls("thread-two","turn-3",9,"b",json!({"command":"printf two"}))]);
        let e=k.turn(&mut client(&k),"fixture","more",5,&|_|panic!("nothing runs")).unwrap_err();
        assert_eq!(e.msg(),"Unexpected or incomplete shell call. No command ran.");
        assert_eq!(*k.ran.lock().unwrap(),["printf one"]);
        assert!(k.cursor().is_null());
    }
    /// codex_cli.Conversation.reconcile: a stopped step counts what Codex had reported, also in frames that had arrived and
    /// were not read yet, and not what belongs to another thread or turn.
    #[test]
    fn parity_stop_ignores_conflicting_turn_and_rpc_disguised_as_usage(){
        let k=Desk::new("conflicting-usage");
        let mut run=turn_script("thread-one","turn-1","one");
        let usage=json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-one","turnId":"turn-1",
            "tokenUsage":{"last":{"inputTokens":10,"cachedInputTokens":3,"outputTokens":2}}}});
        let mut wrong=usage.clone(); wrong["params"]["turn"]=json!({"id":"other"});
        let mut rpc=usage.clone(); rpc["id"]=json!(55);
        run.splice(8..8,[json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-one","turnId":"turn-1","itemId":"m","delta":"one"}}),
                         wrong,rpc,usage]);
        install(vec![run]);
        let stop=Stop::new();
        let mut c=codex_at(&k.root,stop.clone());
        assert_eq!(c.call("fixture",&[crate::user("go")],&mut |_|stop.set(),false).unwrap_err(),Fail::Stopped);
        assert_eq!(c.take_partial_usage(),Some(meter([7,2,0,3])));
        assert!(c.take_partial_usage().is_none() && c.checkpoint().is_none() && c.held.is_none());
    }
    #[test]
    fn a_stopped_step_counts_the_tokens_that_had_arrived(){
        let k=Desk::new("partial");
        let used=|thread:&str,turn:&str,n:u64|json!({"method":"thread/tokenUsage/updated","params":{"threadId":thread,"turnId":turn,
            "tokenUsage":{"last":{"inputTokens":n,"cachedInputTokens":60,"cacheWriteInputTokens":3,"outputTokens":10}}}});
        for (reports,counted) in [(vec![used("thread-one","turn-1",100),used("other","turn-1",9000),used("thread-one","other",9000),
                used("thread-one","turn-1",200)],Some(meter([180,20,6,120]))),(vec![],None)] {
            let mut run=turn_script("thread-one","turn-1","one");
            run.insert(8,json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-one","turnId":"turn-1","itemId":"m","delta":"one"}}));
            for r in reports.into_iter().rev() {run.insert(9,r)}
            install(vec![run]);
            let stop=Stop::new();
            let mut c=codex_at(&k.root,stop.clone());
            let e=c.call("fixture",&[crate::user("go")],&mut |_|stop.set(),false).unwrap_err();
            assert_eq!(e,Fail::Stopped);
            assert_eq!(c.take_partial_usage(),counted);
            assert!(c.checkpoint().is_none() && c.held.is_none());
        }
    }
    /// test_benchmark.py::test_native_gone_includes_child_exit_code_and_guest_vs_host_labels, the Codex half.
    /// native.gone: a process that ended says with what code, unsigned as Windows has it.
    #[test]
    fn a_codex_process_that_ends_names_its_exit_code(){
        struct Ended(Option<i32>);
        impl Wire for Ended {
            fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()>{err(PIPE_GONE[2])}
            fn recv(&mut self,_:Instant,_:&Stop)->Result<V>{err(PIPE_GONE[0])}
            fn exit_code(&mut self)->Option<i32>{self.0}
        }
        for (code,tail) in [(Some(1)," (exit 1)"),(Some(-1073741819)," (exit 3221225477)"),(None,"")] {
            let mut c=Connection::new(Box::new(Ended(code)),Stop::new());
            let limit=Instant::now()+SETUP;
            assert_eq!(c.receive(limit,false).unwrap_err().msg(),format!("{GONE}{tail}"));
            assert_eq!(c.send(json!({}),limit).unwrap_err().msg(),format!("{GONE}{tail}"));
        }
    }
    /// Codex adds an AGENTS.md of the owner's to every thread and has no setting against it (codex_cli.Conversation.open).
    /// The file is named, and no prompt is sent.
    #[test]
    fn an_instruction_file_codex_would_add_is_named_and_no_turn_starts(){
        let k=Desk::new("instructions");
        for (sources,words) in [(json!(["D:/owner/AGENTS.md"]),"Codex adds your instruction file D:/owner/AGENTS.md to every chat and has no setting to leave it out. \
             FreeHand did not start the session. Rename the file, or move what it says to instructions in Settings."),
            (json!([{"path":"x"}]),"Codex did not confirm that it adds no instruction file. No thread started.")] {
            let mut run=turn_script("thread-one","turn-1","unused");
            run[5]["result"]["instructionSources"]=sources;
            install(vec![run]);
            let e=k.turn(&mut client(&k),"fixture","work",5,&|_|panic!("nothing runs")).unwrap_err();
            assert_eq!(e.msg(),words);
            assert!(told(0).is_empty());
        }
    }
    /// test_regressions.py::test_codex_turn_identity: an event that names no turn, or two, is not part of this one. Its words are
    /// not shown, and the process is not used again.
    #[test]
    fn an_event_without_one_matching_turn_ends_the_step(){
        let k=Desk::new("identity");
        for names in [json!({"turnId":""}),json!({"turnId":null}),json!({"turn":{"id":""}}),json!({"turnId":"other","turn":{"id":"turn-1"}}),
            json!({"turnId":"turn-1","turn":{"id":"other"}})] {
            let mut event=json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-one","itemId":"m","delta":"skip"}});
            for (name,value) in names.as_object().unwrap() {event["params"][name.as_str()]=value.clone()}
            let mut run=turn_script("thread-one","turn-1","unused");
            run.insert(8,event);
            install(vec![run]);
            let mut c=codex_at(&k.root,Stop::new());
            let mut shown=String::new();
            let (step,_)=organic::capture("chat",false,||c.call("fixture",&[crate::user("go")],&mut |t|shown.push_str(t),false));
            assert_eq!(step.unwrap_err().msg(),"Codex returned data for another conversation or turn. No command ran.","{names}");
            assert!(shown.is_empty() && c.checkpoint().is_none() && c.held.is_none(),"{names}");
        }
    }
    /// test_codex.py::test_effort_and_memory: Codex keeps an effort for later turns, so going back to the default starts a new
    /// process on the same thread. A handoff starts a new thread, which is given it and not the words it replaced.
    #[test]
    fn going_back_to_the_default_effort_reopens_the_thread_and_a_handoff_starts_another(){
        let k=Desk::new("effort");
        install(vec![turn_script("thread-one","turn-1","first answer"),turn_script("thread-one","turn-2","second answer"),
            turn_script("thread-two","turn-3","third answer")]);
        let none:&dyn Fn(&str)->Result<(String,i32)>=&|_|panic!("no command runs");
        let effort=|run:usize|SCRIPTS.with(|s|s.borrow().sent[run].iter().find(|v|v["method"]=="turn/start").unwrap()["params"].get("effort").cloned());
        let mut first=client(&k);
        Desk::effort(&mut first,"high");
        k.turn(&mut first,"fixture","opening words",5,none).unwrap();
        assert_eq!(effort(0),Some(json!("high")));
        let mut second=k.next(first,client(&k));
        k.turn(&mut second,"fixture","following words",5,none).unwrap();
        assert_eq!((spawns(),effort(1),told(1),k.cursor()["id"].clone()),(2,None,vec!["following words".to_string()],json!("thread-one")));
        assert!(sent_methods(1).contains(&"thread/resume".to_string()) && !sent_methods(1).contains(&"thread/start".to_string()));
        k.sess.lock().unwrap().add("memory",json!("new-context"),json!({"source":"you"})).unwrap();
        assert!(k.cursor().is_null());
        let mut third=k.next(second,client(&k));
        k.turn(&mut third,"fixture","after the handoff",5,none).unwrap();
        assert_eq!((spawns(),k.cursor()["id"].clone()),(3,json!("thread-two")));
        assert!(sent_methods(2).contains(&"thread/start".to_string()) && !sent_methods(2).contains(&"thread/resume".to_string()));
        let given=told(2).remove(0);
        assert!(given.contains("new-context") && given.contains("after the handoff"),"{given}");
        assert!(["opening words","first answer","following words","second answer"].iter().all(|x|!given.contains(x)),"{given}");
    }
    /// test_codex.py::test_subagent: a Codex subagent answers in a thread of its own, on its own model, that is not saved, has no
    /// tool and is given the question only. The lead gets the answer as the result of its shell call, and its thread goes on.
    #[test]
    fn a_codex_subagent_answers_in_a_thread_of_its_own(){
        const SUB:&str="gpt-sub (ChatGPT)";
        thread_local!{static ROOT:std::cell::RefCell<PathBuf>=Default::default();}
        fn make(name:&str,stop:Stop,_:&V)->Option<std::result::Result<Box<dyn Native>,String>>{
            assert_eq!(name,"Codex");
            Some(Ok(Box::new(codex_at(&ROOT.with(|r|r.borrow().clone()),stop))))
        }
        let k=Desk::new("subagent");
        ROOT.with(|r|*r.borrow_mut()=k.root.clone());
        crate::provider::OWN_NATIVE.with(|m|m.set(Some(make)));
        let mut advice=turn_script("thread-sub","turn-s","SUB-ADVICE-YES");
        advice[5]["result"]["model"]=json!("gpt-sub");
        advice[5]["result"]["thread"]["ephemeral"]=json!(true);
        advice.insert(8,json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-sub","turnId":"turn-s",
            "tokenUsage":{"last":{"inputTokens":30,"outputTokens":4}}}}));
        install(vec![call_then(json!({"script":"consult is-two-plus-two-four"}),"lead-done"),advice]);
        let mut lead=client(&k);
        let sub=crate::helper::Helper::new(SUB,&json!({"catalog":{"Codex":{"fixture":{},"gpt-sub":{}}}}),crate::turn::Client::stop(&lead),
            Arc::new(|_:&str,_:&str|panic!("a signed-in client needs no key"))).unwrap();
        assert_eq!((sub.provider.as_str(),sub.model.as_str(),sub.remaining),("Codex","gpt-sub",2));
        let (act,hint)=sub.action();
        let done=crate::turn::run(&k.sess,&mut lead,crate::turn::Run{model:"fixture".into(),prompt:"ask the subagent".into(),steps:3,wait:60,
            mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,actions:vec![("consult".into(),act)],
            execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("a consult must not reach the VM")})});
        crate::provider::OWN_NATIVE.with(|m|m.set(None));
        done.unwrap();
        assert_eq!(given(0),[(vec![format!("{SUB} (advice only)\nSUB-ADVICE-YES")],true)]);
        let s=k.sess.lock().unwrap();
        assert_eq!(crate::words(&s.messages.last().unwrap()["content"]),"lead-done");
        let asked:Vec<V>=s.events.iter().filter(|e|e["kind"]=="usage" && crate::truthy(&e["helper"])).cloned().collect();
        assert_eq!((asked.len(),asked[0]["helper"].as_str(),asked[0]["model"].as_str(),asked[0]["value"]["input_tokens"].as_u64()),
            (1,Some(SUB),Some("gpt-sub"),Some(30)));
        assert_eq!(s.claude_cursor["id"],"thread-one");
        drop(s);
        assert!(hint().contains(", 1 left"),"{}",hint());
        let start=|run:usize|SCRIPTS.with(|s|s.borrow().sent[run].iter().find(|v|v["method"]=="thread/start").unwrap()["params"].clone());
        let (own,other)=(start(0),start(1));
        assert_eq!((own["model"].as_str(),own["ephemeral"]==true,own["dynamicTools"].as_array().map(Vec::len)),(Some("fixture"),false,Some(1)));
        assert_eq!((other["model"].as_str(),other["ephemeral"]==true,other.get("dynamicTools")),(Some("gpt-sub"),true,None));
        assert_eq!((other["sandbox"].as_str(),other["approvalPolicy"].as_str(),other["baseInstructions"].as_str()),(Some("read-only"),Some("never"),Some(PLAIN)));
        assert_eq!((spawns(),told(1).len()),(2,1));
        assert!(told(1)[0].contains("is-two-plus-two-four") && !told(1)[0].contains("ask the subagent"),"{:?}",told(1));
    }
    /// test_codex.py::test_menu_and_settings: a listed model is in the menu under its own name, needs no key, and offers the
    /// efforts this app knows. Codex stays out of Models & keys.
    #[test]
    fn codex_models_are_chosen_like_any_other_and_need_no_key(){
        use crate::provider::*;
        let cfg=json!({"catalog":{"Codex":{"gpt-a":{"efforts":["low","medium","ultra","persistent"],"reasoning":true},"gpt-b":{"context":100000}}}});
        let own=|model:&str|("Codex".to_string(),model.to_string());
        assert!(options(&cfg,false).contains(&("gpt-a (ChatGPT)".into(),own("gpt-a"))));
        assert_eq!(resolve(&cfg,"gpt-b (ChatGPT)"),Some(own("gpt-b")));
        assert!(!needs_key(&cfg,"Codex","gpt-a",&|_|false));
        assert_eq!(efforts("Codex",&cfg["catalog"]["Codex"]["gpt-a"]),["default","low","medium"]);
        assert_eq!((window(&cfg,"Codex","gpt-a"),window(&cfg,"Codex","gpt-b")),(219640,85000));
        assert!(names().iter().all(|n|n.0!="Codex"));
        assert_eq!(crate::prefs::get_s(&json!({"prefs":{"codex_exe":"C:/x/codex.exe"}}),"codex_exe",""),"C:/x/codex.exe");
    }
    /// Codex shortened its own copy of the chat and cited a memory. Neither reaches the chat, both are on record, and the next turn
    /// starts a new thread from the ledger instead of Codex's rewritten one.
    #[test]
    fn test_two_calls_and_what_codex_adds_is_stripped(){
        let k=Desk::new("two");
        let item=|method:&str,item:V|json!({"method":method,"params":{"threadId":"thread-one","turnId":"turn-1","item":item}});
        let short=json!({"type":"contextCompaction","id":"cc1","summary":"CODEX-MADE-SUMMARY"});
        let mut run=calls("thread-one","turn-1",9,"a",json!({"script":"pwd"}));
        run.extend(calls("thread-one","turn-1",10,"b",json!({"script":"ls","timeout_s":5})).split_off(8));
        run.extend([item("item/started",short.clone()),item("item/completed",short),
            item("item/completed",json!({"type":"agentMessage","id":"a0","text":"note","memoryCitation":{"entries":["CODEX-MEMORY"]}}))]);
        run.extend(turn_script("thread-one","turn-1","done").split_off(8));
        install(vec![run,turn_script("thread-two","turn-2","after")]);
        let mut first=client(&k);
        k.turn(&mut first,"fixture","go",4,&|_|Ok(("fixture-123".into(),0))).unwrap();
        assert_eq!((k.ran.lock().unwrap().clone(),spawns()),(vec!["pwd".to_string(),"ls".into()],1));
        {
            let s=k.sess.lock().unwrap();
            let rows:Vec<String>=s.messages.iter().map(|m|format!("{} {}",crate::s(&m["role"]),
                crate::arr(&m["content"]).iter().map(|b|crate::s(&b["type"])).collect::<Vec<_>>().join("+"))).collect();
            assert_eq!(rows,["user text","assistant tool_use","user tool_result","assistant tool_use","user tool_result","assistant text+text"]);
            assert_eq!(s.messages[3]["content"][0]["input"],json!({"script":"ls","timeout_s":5}));
            assert_eq!(crate::words(&s.messages[5]["content"]),"note\ndone");
        }
        assert_eq!(left_out(&k),["harness compaction","memoryCitation"]);
        assert!(k.cursor().is_null());
        let mut next=k.next(first,client(&k));
        k.turn(&mut next,"fixture","go on",4,&|_|panic!("no command runs twice")).unwrap();
        assert!(sent_methods(1).contains(&"thread/start".to_string()) && !sent_methods(1).contains(&"thread/resume".to_string()));
        assert!(told(1)[0].contains("fixture-123") && told(1)[0].contains("go on"),"{:?}",told(1));
        let saved=std::fs::read_to_string(k.root.join("chat.jsonl")).unwrap();
        assert!(!saved.contains("CODEX-M") && !told(1)[0].contains("CODEX-M"));
        assert_eq!(k.cursor()["id"],"thread-two");
    }

    // ---- what Codex says beside a turn (Conversation.lifecycle, Conversation.listen) ----
    /// The kinds of what was left out of a chat, in the order the chat has them on record.
    fn left_out(k:&Desk)->Vec<String> {
        k.sess.lock().unwrap().events.iter().filter(|e|e["kind"]=="stripped").flat_map(|e|crate::arr(&e["value"]).to_vec())
            .map(|x|crate::s(&x["kind"]).to_string()).collect()
    }
    fn beside(method:&str,params:V)->V {json!({"method":method,"params":params,"emittedAtMs":1})}
    fn ignoring(n:usize,lines:&[&str])->String {
        format!("Codex is ignoring {n} unrecognized configuration setting{}. Check for typos or deprecated settings.{}",
            if n==1 {""} else {"s"},lines.iter().map(|l|format!("\n  {l}")).collect::<String>())
    }
    const OWN:&str="user (config.toml): `computer_use.windows.always_allowed_app_ids` is ignored.";
    /// The words are Codex's own (strict_config.rs). Only a notice that is about the owner's own config.toml throughout is one.
    #[test]
    fn a_notice_about_ignored_settings_is_known_word_for_word(){
        let hint="user (C:\\Users\\owner\\.codex\\config.toml): `windows.sandbox_private_desktop` is ignored. Remove windows.sandbox_private_desktop; \
            legacy Windows sandboxes always use a private desktop.";
        let ours="session-flags: `web_search` is ignored.";
        for good in [ignoring(1,&[OWN]),ignoring(2,&[OWN,hint]),ignoring(3,&[OWN,OWN,hint]),ignoring(5,&[OWN,OWN,hint,"... and 2 more ignored settings."])] {
            assert!(ignored_settings(&json!(good)),"{good}");
        }
        for bad in [ignoring(1,&[ours]),ignoring(2,&[ours,OWN]),ignoring(5,&[ours,OWN,OWN,"... and 2 more ignored settings."]),
            ignoring(1,&["requirements (cloud): `permissions.network.x` is ignored."]),ignoring(1,&["project (a/config.toml): `x` is ignored."]),
            ignoring(0,&[]),ignoring(1,&[]),ignoring(2,&[OWN]),ignoring(1,&[OWN,OWN]),ignoring(1,&[OWN,"Codex runs without a sandbox."]),
            ignoring(4,&[OWN,OWN,OWN]),ignoring(4,&[OWN,OWN,OWN,"... and 2 more ignored settings."]),
            "Codex is ignoring the sandbox.".into(),String::new()] {
            assert!(!ignored_settings(&json!(bad)),"{bad}");
        }
        assert!(!ignored_settings(&V::Null));
    }
    /// The first turn of a process repeats what the thread was opened with. The app goes on only with what it asked for.
    #[test]
    fn a_thread_with_other_limits_than_asked_for_is_stopped(){
        let set=json!({"model":"fixture","modelProvider":"openai","approvalPolicy":"never","approvalsReviewer":"auto_review",
            "sandboxPolicy":{"type":"readOnly","networkAccess":false},"effort":"medium"});
        let k=Desk::new("limits");
        let run=|set:&V|{
            let mut run=call_then(json!({"script":"printf one"}),"finished");
            run.insert(7,beside("thread/settings/updated",json!({"threadId":"thread-one","threadSettings":set})));
            run
        };
        install(vec![run(&set)]);
        k.turn(&mut client(&k),"fixture","go",4,&|_|Ok(("one".into(),0))).unwrap();
        assert_eq!((spawns(),left_out(&k).len(),k.cursor()["id"].clone()),(1,0,json!("thread-one")));
        for (at,other) in [("/model",json!("other")),("/modelProvider",json!("fixture")),("/approvalPolicy",json!("on-request")),
            ("/sandboxPolicy/type",json!("workspaceWrite")),("/sandboxPolicy/type",json!("dangerFullAccess")),("/sandboxPolicy/networkAccess",json!(true)),("/sandboxPolicy",V::Null)] {
            let k=Desk::new("limits");
            let mut set=set.clone();
            *set.pointer_mut(at).unwrap()=other;
            install(vec![run(&set)]);
            let e=k.turn(&mut client(&k),"fixture","go",4,&|_|panic!("no command runs")).unwrap_err();
            assert_eq!(e.msg(),"Codex changed the thread's model or its read-only, no-network limits. The turn was stopped.","{at}");
            assert!(given(0).is_empty() && k.cursor().is_null());
        }
    }
    /// codex_cli.py:415-418. A connection that is tried again, a warning, a skill file that changed: the turn goes on, and its call runs.
    /// It is on record once, and the next step starts a new thread from the ledger. While the turn starts it is the same.
    #[test]
    fn a_notice_is_put_on_record_and_the_thread_is_not_used_again(){
        let t=|p:V|{let mut p=p;p["threadId"]=json!("thread-one");p};
        let again=t(json!({"turnId":"turn-1","willRetry":true,"error":{"message":"Reconnecting... 2/5","codexErrorInfo":null,"additionalDetails":"SECRET-PAYLOAD","misalignment":null}}));
        let slow=t(json!({"message":"Falling back from WebSockets to HTTPS transport. SECRET-PAYLOAD"}));
        let old=json!({"summary":"SECRET-PAYLOAD","details":null});
        for (at,method,p) in [(8,"error",again),(8,"warning",slow.clone()),(6,"warning",slow),(8,"deprecationNotice",old.clone()),(6,"deprecationNotice",old.clone()),
            (8,"configWarning",old),(8,"skills/changed",json!({})),(6,"skills/changed",json!({}))] {
            let k=Desk::new("notice");
            let mut run=calls("thread-one","turn-1",9,"a",json!({"script":"printf one"}));
            for _ in 0..2 {run.insert(at,beside(method,p.clone()));}
            install(vec![run,turn_script("thread-two","turn-2","finished")]);
            k.turn(&mut client(&k),"fixture","go",4,&|_|Ok(("one".into(),0))).unwrap_or_else(|e|panic!("{method} at {at}: {}",e.msg()));
            assert_eq!((k.ran.lock().unwrap().clone(),spawns()),(vec!["printf one".to_string()],2),"{method} at {at}");
            assert_eq!(left_out(&k),[format!("event {method}")]);
            assert!(sent_methods(1).contains(&"thread/start".to_string()) && told(1)[0].contains("printf one") && told(1)[0].contains("Exit 0"));
            assert_eq!(k.cursor()["id"],"thread-two");
            let saved=std::fs::read_to_string(k.root.join("chat.jsonl")).unwrap();
            assert!(!saved.contains("SECRET-PAYLOAD") && !told(1)[0].contains("SECRET-PAYLOAD"));
        }
    }
    /// What is not named, not of this thread or turn, not of the known form, or a request, ends the turn. No call behind it is given out.
    #[test]
    fn any_other_event_ends_the_turn(){
        let mine=|p:V|{let mut p=p;p["threadId"]=json!("native-thread");p};
        let error=json!({"message":"x"});
        for (method,p) in [("model/rerouted",mine(json!({"turnId":"one-turn","fromModel":"a","toModel":"b","reason":"highRiskCyberActivity"}))),
            ("model/safetyBuffering/updated",mine(json!({"turnId":"one-turn"}))),("guardianWarning",mine(json!({"message":"x"}))),
            ("item/commandExecution/outputDelta",mine(json!({"turnId":"one-turn","itemId":"a","delta":"x"}))),("hook/started",mine(json!({"turnId":"one-turn"}))),
            ("warning",json!({"threadId":"other","message":ignoring(1,&[OWN])})),("warning",mine(json!({"message":ignoring(1,&[OWN]),"more":1}))),
            ("warning",json!({"message":ignoring(1,&[OWN])})),("skills/changed",json!({"skills":[]})),
            ("error",mine(json!({"turnId":"other-turn","willRetry":true,"error":error}))),("error",mine(json!({"turnId":"one-turn","willRetry":true,"error":error,"more":1}))),
            ("thread/status/changed",mine(json!({"status":{"type":"active","activeFlags":["waitingOnApproval"]}}))),
            ("thread/status/changed",mine(json!({"status":{"type":"notLoaded"}}))),
            ("thread/settings/updated",mine(json!({"threadSettings":{},"more":1})))] {
            let (mut c,out)=conn(vec![beside(method,p.clone()),call(9,"a")]);
            assert!(c.listen(Instant::now()+SETUP).is_err(),"{method} {p}");
            assert!(c.pending.is_none() && out.lock().unwrap().is_empty(),"{method} {p}");
        }
        let mut asks=beside("warning",mine(json!({"message":ignoring(1,&[OWN])})));
        asks["id"]=json!(31);
        let (mut c,out)=conn(vec![asks,call(9,"a")]);
        assert!(c.listen(Instant::now()+SETUP).is_err() && c.pending.is_none());
        assert_eq!(out.lock().unwrap().iter().map(|v|v["id"].clone()).collect::<Vec<_>>(),[31]);
    }
    /// The owner reads which event it was, and Codex's own first line about it.
    #[test]
    fn an_event_that_stops_the_start_is_named(){
        let hello=json!({"id":1,"result":{"userAgent":"codex/0.179.0 fixture"}});
        for (frame,said) in [
            (json!({"method":"configWarning","params":{"summary":"Invalid configuration; using defaults.\nmore","details":null}}),
                "Codex sent configWarning while it started, which Baryframe does not accept. No command ran. It says: Invalid configuration; using defaults."),
            (json!({"method":"hook/started","params":{}}),"Codex sent hook/started while it started, which Baryframe does not accept. No command ran."),
            (json!({"method":"odd name\n","params":{}}),"Codex sent an event without a name while it started, which Baryframe does not accept. No command ran.")] {
            let (mut c,_)=conn(vec![hello.clone(),frame]);
            c.thread.clear();c.verified_account=false;
            assert_eq!(c.models().unwrap_err().msg(),said);
        }
    }
    /// A turn/started that holds more than it should is left out. The reply is shown as it comes, all the same.
    #[test]
    fn an_odd_turn_start_hides_nothing_of_the_reply(){
        let root=scratch("shown");
        let mut run=turn_script("thread-one","turn-1","whole reply");
        run.insert(8,json!({"method":"turn/started","params":{"threadId":"thread-one","turn":{"id":"turn-1","status":"inProgress","error":null,"items":[{}]}}}));
        for (i,part) in ["whole ","reply"].into_iter().enumerate() {
            run.insert(9+i,json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-one","turnId":"turn-1","itemId":"a","delta":part}}));
        }
        install(vec![run]);
        let mut c=codex_at(&root,Stop::new());
        let mut shown=String::new();
        let (step,_)=organic::capture("chat",false,||c.call("fixture",&[crate::user("first")],&mut |s|shown.push_str(s),false));
        assert_eq!((crate::words(&json!(step.unwrap().0)).as_str(),shown.as_str()),("whole reply","whole reply"));
        assert!(c.held.is_none() && c.checkpoint().is_none());
        let _=std::fs::remove_dir_all(&root);
    }

    // ---- the frames of the signed-in 0.179.0 client on Windows, as harness/codex_shapes.py records them ----
    /// Every text is a stand-in, equal where the text was. The sign-in and the checks before it are handshake's.
    fn signed_in(file:&str)->Vec<Vec<V>> {
        let runs:Vec<Vec<V>>=serde_json::from_str(file).unwrap();
        runs.into_iter().map(|run|{
            let mut all=handshake();
            all.pop();
            all[0]["result"]["userAgent"]=json!("codex_cli_rs/0.179.0 (Windows)");
            all.extend(run);
            all
        }).collect()
    }
    /// The plan's usage limit was reached. The owner reads Codex's reason, the chat goes on from the ledger, and nothing is used again.
    #[test]
    fn a_turn_the_provider_refused_ends_with_its_reason(){
        let runs=signed_in(include_str!("codex_limit_0179.json"));
        let model=crate::s(&runs[0][5]["result"]["model"]).to_string();
        for run in runs {
            assert!(["thread/settings/updated","warning","error"].iter().all(|m|run.iter().any(|f|f["method"]==*m)));
            // The second process opened the thread again. Its first frames come before the answer.
            let resumed=run.iter().take(7).any(|f|f["method"]=="warning");
            let why=run.iter().find(|f|f["method"]=="turn/completed").map(|f|crate::s(&f["params"]["turn"]["error"]["message"]).to_string()).unwrap();
            let (mut c,_)=conn(run);
            c.thread.clear();c.turn.clear();c.verified_account=false;
            let sid="id-6";
            assert!(c.setup(Path::new("."),&model,"system",resumed.then_some(sid)).unwrap());
            assert_eq!(c.thread,sid);
            c.start("go","medium").unwrap();
            assert_eq!(c.listen(Instant::now()+SETUP).unwrap_err().msg(),
                format!("Codex failed. {why} Check /codex, model access, effort and plan limits. The next turn will rebuild from FreeHand history."));
        }
    }
    /// One recorded process: the thread is started or opened again, then each turn makes this many shell calls before it answers.
    fn played(run:Vec<V>,resumed:Option<(String,Option<String>)>,turns:&[usize])->(Connection,Result<Vec<String>>) {
        let model=crate::s(&run.iter().find(|f|f["id"]==6 && f.get("method").is_none()).unwrap()["result"]["model"]).to_string();
        let (mut c,_)=conn(run);
        c.thread.clear();c.turn.clear();c.verified_account=false;
        let sid="id-6";
        assert!(c.setup(Path::new("."),&model,"system",resumed.is_some().then_some(sid)).unwrap());
        assert_eq!(c.thread,sid);
        if let Some((turn,usage))=resumed {c.turn=turn;c.cold_usage=usage}
        let said=(||{
            let mut said=vec![];
            for calls in turns {
                c.start("go","high")?;
                for _ in 0..*calls {
                    let (parts,_,why)=c.listen(Instant::now()+SETUP)?;
                    assert_eq!((why.as_str(),crate::s(&parts.last().unwrap()["name"])),("tool_use","shell"));
                    c.answer(vec![json!("Exit 0\ntoken-4f2a91")],false,Instant::now()+SETUP)?;
                }
                let (parts,_,why)=c.listen(Instant::now()+SETUP)?;
                assert_eq!(why,"end_turn");
                said.push(crate::words(&json!(parts)));
            }
            Ok(said)
        })();
        (c,said)
    }
    /// A plan that answered: a turn with one call, a turn with two on the same process, and the thread opened again by a new one.
    /// Keep the actual notices in place, including the four empty stages on cold resume.
    #[test]
    fn an_answered_chat_plays_through_as_recorded(){
        const REPORT:&str="turn/moderationMetadata";
        let runs=signed_in(include_str!("codex_live_0179.json"));
        assert!(runs.iter().all(|r|["thread/settings/updated","warning","thread/tokenUsage/updated",REPORT].iter().all(|m|r.iter().any(|f|f["method"]==*m))));
        let (c,said)=played(runs[0].clone(),None,&[1,2]);
        assert_eq!(said.unwrap(),["delta-22","delta-32"]);
        assert!(c.odd.is_empty() && c.state==ThreadState::Live && c.pending.is_none(),"{:?}",c.odd);
        let (d,said)=played(runs[1].clone(),Some((c.turn.clone(),c.last_usage.clone())),&[0]);
        assert_eq!(said.unwrap(),["delta-43"]);
        assert!(d.odd.is_empty() && d.state==ThreadState::Live && d.cold_usage.is_none(),"{:?}",d.odd);
    }
    /// Schema-compatibility synthetic replay; not evidence of a real 0.180 provider turn.
    #[test]
    fn current_codex_schema_profile_keeps_strict_tools_usage_and_resume() {
        for version in [SCHEMA_0180_PREVIEW,SCHEMA_0180_PREVIEW_PATCH] {
        check_current_codex_schema_profile(version);
        }
    }
    fn check_current_codex_schema_profile(version:&'static str) {
        let mut runs=signed_in(include_str!("codex_live_0179.json"));
        for run in &mut runs {
            run[0]["result"]["userAgent"]=json!(format!("codex_cli_rs/{version} synthetic"));
            for f in run {
                if f["method"]=="thread/tokenUsage/updated" {
                    for part in ["last","total"] {
                        let row=f["params"]["tokenUsage"][part].as_object_mut().unwrap();
                        if row["cacheWriteInputTokens"]==0 {row.remove("cacheWriteInputTokens");}
                    }
                }
                if f["method"]=="item/tool/call" {f["params"].as_object_mut().unwrap().remove("namespace");}
                if f["params"]["item"]["type"]=="dynamicToolCall" {f["params"]["item"].as_object_mut().unwrap().remove("namespace");}
            }
        }
        let (c,said)=played(runs[0].clone(),None,&[1,2]);
        assert_eq!(said.unwrap(),["delta-22","delta-32"]);
        assert_eq!(c.version,Some(version));
        assert!(c.state==ThreadState::Live && c.pending.is_none());
        let (d,said)=played(runs[1].clone(),Some((c.turn.clone(),c.last_usage.clone())),&[0]);
        assert_eq!(said.unwrap(),["delta-43"]);
        assert!(d.state==ThreadState::Live && d.cold_usage.is_none());
        // Embedded schema default is permitted only for a missing field, never malformed or negative usage.
        let p=runs[0].iter().find(|f|f["method"]=="thread/tokenUsage/updated").unwrap()["params"].clone();
        assert!(stable_usage(&p,Some(version)).is_some());
        let mut bad=p.clone(); bad["tokenUsage"]["last"]["cacheWriteInputTokens"]=json!(-1);
        assert!(stable_usage(&bad,Some(version)).is_none());
        bad=p.clone(); bad["tokenUsage"]["last"].as_object_mut().unwrap().remove("outputTokens");
        assert!(stable_usage(&bad,Some(version)).is_none());
        // The exact schema profile must not skip stable announced-call validation.
        let mut foreign=runs[0].clone();
        let call=foreign.iter_mut().find(|f|f["method"]=="item/tool/call").unwrap();
        call["params"]["namespace"]=json!("host");
        let model=crate::s(&foreign.iter().find(|f|f["id"]==6 && f.get("method").is_none()).unwrap()["result"]["model"]).to_string();
        let (mut blocked,_)=conn(foreign);
        blocked.thread.clear();blocked.turn.clear();blocked.verified_account=false;
        assert!(blocked.setup(Path::new("."),&model,"system",None).unwrap());
        blocked.start("go","high").unwrap();
        assert!(blocked.listen(Instant::now()+SETUP).is_err());
        assert!(blocked.pending.is_none());
    }
    /// Any block, flag, foreign ID or unverifiable report ends the turn before its first call.
    #[test]
    fn an_unverified_moderation_report_ends_the_turn(){
        let run=signed_in(include_str!("codex_live_0179.json")).remove(0);
        let at=run.iter().position(|f|f["method"]=="turn/moderationMetadata").unwrap();
        assert!(run[at..].iter().any(|f|f["method"]=="item/tool/call"));
        for (path,value) in [
            ("/params/metadata/prompt/omnimod/outputs/0/is_blocked",json!(true)),
            ("/params/metadata/prompt/omnimod/outputs/0/results/0/category_flags/REFUSED",json!(true)),
            ("/params/metadata/generation",json!({"blocked":false})),
            ("/params/turnId",json!("id-24")),("/params/threadId",json!("id-7")),
        ] {
            let mut altered=run.clone();
            *altered[at].pointer_mut(path).unwrap()=value;
            let (c,said)=played(altered,None,&[1,2]);
            assert!(said.unwrap_err().msg().contains("turn/moderationMetadata"),"{path}");
            assert!(c.state==ThreadState::Retired && c.pending.is_none() && c.seen.is_empty(),"{path}");
        }
        // The same notice cannot stand in for an approval, or be replayed during a later setup.
        let report=run[at].clone();
        for (version,listening) in [(Some(LEGACY_VERSION),true),(Some(STABLE_VERSION),false)] {
            let (mut c,out)=conn(vec![report.clone(),call(9,"a")]);
            c.version=version;
            c.thread=crate::s(&report["params"]["threadId"]).into();
            c.turn=crate::s(&report["params"]["turnId"]).into();
            assert!(c.receive(Instant::now()+SETUP,listening).is_err());
            assert_eq!(c.state,ThreadState::Retired);
            assert!(out.lock().unwrap().is_empty());
        }
    }
}
#[cfg(test)]
#[path = "ported/codex_session.rs"]
mod ported_codex_session;
#[cfg(all(test,windows))]
#[path = "ported/codex_client.rs"]
mod ported_codex_client;
#[cfg(test)]
#[path = "ported/native_steps.rs"]
pub(crate) mod ported_native_steps;
