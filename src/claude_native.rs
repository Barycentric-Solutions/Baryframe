//! Stateful Claude Code subscription transport, ported from the installed Python reference.
//! Only the existing guest shell is bridged. The CLI owns OAuth and native session files.
use crate::{codex_native::{stripped,waiting,Wire}, err, organic, prompt::TOOL_JSON, provider::Native, Fail, Result, Stop, V};
use serde_json::json;
use std::{collections::{HashMap,HashSet,VecDeque}, path::{Path,PathBuf}, time::{Duration,Instant}};

const VERSION: &str = "2.1.337";
const CURRENT:&str="2.1.354";
#[cfg(any(windows,test))]
fn pin(raw:&[u8])->Result<&'static str> {
    match std::str::from_utf8(raw).ok().and_then(|s|s.split_ascii_whitespace().next()).unwrap_or("") {
        VERSION=>Ok(VERSION),CURRENT=>Ok(CURRENT),
        said=>err(format!("Claude Code{} has not been verified with Baryframe, which works with {CURRENT} and {VERSION}. Set claude_exe in Settings \
            to a copy of one of them.",crate::codex_native::named(said)))
    }
}
/// Claude Code replaces itself with newer versions, and its installer keeps earlier ones in a folder of their own. The version
/// this was last checked with is used from there while it is kept, so that an update does not end the route.
fn installed(home:&Path)->PathBuf {
    let kept=home.join(".local/share/claude/versions").join(CURRENT);
    if kept.is_file() {kept} else {home.join(".local/bin/claude.exe")}
}
const SERVER: &str = "freehand";
const TOOL: &str = "mcp__freehand__shell";
/// Claude Code tells the model about the PC it runs on, under "# Environment". This goes right behind FreeHand's own prompt.
pub(crate) const CLIENT_NOTE: &str = " # Environment describes the client only, not the workspace.";
/// claude_cli.EFFORT: the one part of the owner's own Claude Code settings a chat still follows.
const EFFORT: [&str;3] = ["effortLevel","maxEffortLevel","modelSettings"];
/// claude_cli.unread: those defaults out of the owner's settings.json, as the --settings argument. None when there are none.
#[cfg(any(windows,test))]
fn effort_defaults(raw:&[u8])->Option<String> {
    let own:V=serde_json::from_slice(raw).ok()?;
    let kept:serde_json::Map<String,V>=EFFORT.iter().filter_map(|k|Some((k.to_string(),own.get(*k)?.clone()))).collect();
    (!kept.is_empty()).then(||crate::dumps(&V::Object(kept)))
}
const U: [&str;4] = ["input_tokens","output_tokens","cache_creation_input_tokens","cache_read_input_tokens"];

fn strid(v:&V)->Option<&str> { v.as_str().filter(|s| !s.is_empty() && s.len()<=160 && !s.chars().any(char::is_control)) }
fn id_ok(v:&V)->bool { v.is_u64() || strid(v).is_some() }
fn uuid(s:&str)->bool {
    s.len()==36 && s.bytes().enumerate().all(|(n,c)| if [8,13,18,23].contains(&n) { c==b'-' } else { c.is_ascii_hexdigit() })
}
fn fresh_sid()->String {
    let s=crate::token_hex(16);
    format!("{}-{}-4{}-8{}-{}",&s[0..8],&s[8..12],&s[13..16],&s[17..20],&s[20..32])
}
fn keys(v:&V, names:&[&str])->bool {
    v.as_object().is_some_and(|o| o.keys().all(|k| names.contains(&k.as_str())))
}
fn digest(messages:&[V])->String { crate::guest::sha256_hex(crate::dumps(&json!(messages)).as_bytes()) }
/// native.Signed.turn's binding: the chat, the model and the system prompt. Effort, cache time and reply cap are the
/// process's shape, not the conversation's: a new process resumes the same conversation with them, as Python does.
/// The executable and the pinned version are kept in the binding as well, so another install never resumes it.
fn binding(chat:&Path, model:&str, system:&str, exe:&Path, version:&str)->String {
    crate::guest::sha256_hex(crate::dumps(&json!(["rust-claude-1",chat,model,system,exe,version])).as_bytes())
}
/// The ledger still begins, word for word, with what this conversation was given, and has only new user messages behind it.
fn kept<'a>(cursor:&'a V, key:&str, messages:&[V])->Option<(&'a str,usize)> {
    let sid=strid(&cursor["id"]).filter(|s| uuid(s))?;
    let n=usize::try_from(cursor["count"].as_u64()?).ok()?;
    if cursor["kind"]!="rust-claude-1" || cursor["binding"]!=key || n==0 || n>=messages.len()
        || cursor["prefix"]!=digest(&messages[..n]) || messages[n..].iter().any(|m| m["role"]!="user") { return None }
    Some((sid,n))
}
/// A conversation that a new process can open. With a shell call waiting it is not one: only the process that made the call
/// can take its result (native.Signed.turn).
fn resume<'a>(cursor:&'a V, key:&str, messages:&[V])->Option<(&'a str,usize)> {
    if cursor.get("pending").is_some() {return None}
    kept(cursor,key,messages)
}
fn input(messages:&[V])->Result<V> {
    let blocks:Option<Vec<&str>>=messages.iter().try_fold(Vec::new(),|mut acc,m|{
        if m["role"]!="user" {return None}
        for b in m["content"].as_array()? { if b["type"]!="text" {return None} acc.push(b["text"].as_str()?); }
        Some(acc)
    });
    // native.prompt: json.dumps(new, ensure_ascii=False, separators=(',',':')) after REBUILD, with @ escaped so no harness
    // reads model text or tool output as a file reference.
    let p=match blocks { Some(xs)=>xs.join("\n\n"), None=>format!("{}{}",crate::codex_native::REBUILD,
        serde_json::to_string(messages).map_err(|_|Fail::Error("Could not encode committed history.".into()))?.replace('@',"\\u0040")) };
    if p.trim().is_empty(){ return err("Claude Code needs a nonempty committed user prompt."); }
    let content=if p.starts_with('/') && p.len()>1 {vec![json!({"type":"text","text":"/"}),json!({"type":"text","text":&p[1..]})]}
        else {vec![json!({"type":"text","text":p})]};
    Ok(json!({"type":"user","message":{"role":"user","content":content}}))
}
fn meter(count:[u64;4])->V { json!({U[0]:count[0],U[1]:count[1],U[2]:count[2],U[3]:count[3]}) }
fn usage(v:&V)->[u64;4] { U.map(|k|v[k].as_u64().unwrap_or(0)) }
// Rejected replies may only contribute independently validated cumulative meter fields.
// The four counters may be sparse, as on a stream delta; malformed counters are not partially accepted.
fn valid_meter(v:&V, metadata:&[&str])->bool {
    v.as_object().is_some_and(|o| o.keys().all(|k|U.contains(&k.as_str()) || metadata.contains(&k.as_str()))
        && U.iter().any(|k|o.contains_key(*k))
        && U.iter().all(|k|o.get(*k).is_none_or(V::is_u64)))
}
fn add(out:&mut [u64;4],delta:[u64;4]) { for (a,b) in out.iter_mut().zip(delta){*a=a.saturating_add(b)} }

// Only validated partial text can reach the transient UI. The signed assistant
// message remains the sole source of committed text and MCP supplies commands.
#[derive(Clone, Copy)]
enum Block { Text, Thinking, Redacted, Shell }

fn unsafe_fields(v:&V)->bool {
    ["moderation","moderation_metadata","security","security_event","error","stop_details","refusal","permission_denied","safety"]
        .iter().any(|k|!v[*k].is_null())
}
fn accepted_stop(v:&V)->bool {
    v.is_null() || matches!(v.as_str(),Some("end_turn"|"tool_use"|"stop_sequence"))
}
fn stream_failure(event:&V)->Fail {
    // Fingerprint the discriminator only. Never copy provider strings into the ledger.
    let tag=event["type"].as_str().unwrap_or("");
    let hash=crate::guest::sha256_hex(tag.as_bytes());
    Fail::Error(format!("Unsupported Claude Code stream event (type hash {}, {} fields). Checkpoint discarded.",
        &hash[..12],event.as_object().map_or(0,|o|o.len())))
}
/// An event outside the known set always stops the step. Name it by fingerprint only, so that a report can identify it
/// without copying provider text into the ledger. harness/claude_wire_shapes.py --hash prints the same fingerprints.
fn unknown_event(v:&V)->Fail {
    let tag=|k:&str|v[k].as_str().filter(|x|!x.is_empty())
        .map_or_else(||"none".to_string(),|x|crate::guest::sha256_hex(x.as_bytes())[..12].to_string());
    Fail::Error(format!("Unknown or unsafe Claude Code event. The native checkpoint was not saved. (type hash {}, subtype hash {}, {} fields)",
        tag("type"),tag("subtype"),v.as_object().map_or(0,|o|o.len())))
}
/// Up to this many characters a failed result reaches the model whole.
const CUT:usize=10_000;
/// claude_cli.GONE
const GONE:&str="Claude Code closed before the turn finished. Check /claude. The next turn will rebuild from FreeHand history.";
const FLAGGED:&str="Claude Code failed. The model's safeguards flagged this message. Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history.";
const INSERTED:&str="Claude Code inserted a message. FreeHand stopped the turn.";
fn claude_io(e:Fail)->Fail {
    match e {
        Fail::Timeout(_)=>Fail::Timeout("Claude Code response timed out while waiting for native CLI activity.".into()),
        other=>other,
    }
}
/// claude_cli.synthetic: Claude Code's own words in the model's place (a limit, an error, a refusal). They explain a failure
/// and are never passed off as the model's answer. A frame of another session or a nested one is left to the usual checks.
fn own_words(v:&V,sid:&str)->Option<String> {
    let m=&v["message"];
    if v["type"]!="assistant" || m["model"]!="<synthetic>" || !v["parent_tool_use_id"].is_null()
        || !(v["session_id"].is_null() || v["session_id"]==sid) {return None}
    organic::drop(ROUTE,"harness answer",&m["content"],false);
    let said=crate::arr(&m["content"]).iter().filter_map(|b|b["text"].as_str()).collect::<Vec<_>>().join(" ");
    let said:String=said.chars().filter(|c|*c=='\n' || !c.is_control()).collect();
    let said=if said.trim().is_empty() {"nothing"} else {said.trim()};
    Some(format!("Claude Code failed. Claude Code said: {}. Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history.",
        said.chars().take(300).collect::<String>().trim_end().trim_end_matches('.')))
}
/// What the signed messages of a turn said and no step has returned yet, in the order it was written.
enum Said { Text(V), Call(String) }

struct Pending { request: V, rpc: V, call: String }
const POST_TOOL_WAIT: &str = "Tool finished. Waiting for Claude…";

fn response_idle(cfg: &V) -> Duration {
    Duration::from_secs(crate::prefs::get(cfg,"claude_timeout","").as_u64().unwrap_or(300).clamp(30,3600))
}

fn post_tool_idle(configured: Duration) -> Duration {
    // The guest already finished. Bound consecutive CLI silence, never total
    // reasoning time. Keep the user's longer allowance when configured.
    configured.max(Duration::from_secs(600))
}

struct Session {
    version:&'static str,
    /// The shell tool, as the chat's system prompt calls for it (site.rs).
    tool:&'static str,
    fork_of:Option<String>,
    io: Box<dyn Wire>, stop: Stop, sid:String, initialized:bool, pending:Option<Pending>, echo:Option<String>,
    seen:HashSet<String>, counted:HashMap<String,[u64;4]>, spent:[u64;4],
    fresh:[u64;4], latest:u64,
    stream:Option<String>, stream_ended:bool, block:Option<(u64,Block)>, allowed_model:String,
    /// Text and shell calls not yet returned by a step. A reply can hold several calls, and Claude Code asks for the next one
    /// only when the one before is answered: what the reply wrote after a call belongs to the step after it.
    said:VecDeque<Said>,
    /// The shell calls of the reply being streamed that are written in full, and the one being written.
    written:HashSet<String>, writing:Option<String>,
    /// Claude Code reported that the model declined to answer. Its next frame says so in words.
    refused:bool,
    /// native.MissingSession: Claude Code ended the turn saying it has no conversation with this ID.
    missing:bool,
    /// Claude Code announces its session (system/init) at the start of every owner turn, not once per process. True from
    /// sending an owner prompt until that announcement or the model's first output, so a turn has at most one.
    awaiting_init:bool,
}
/// claude_cli.Conversation.listen: a failed result whose words say the conversation is not there. Only a result, which
/// ends the turn whatever it says, is read this way. Nothing it carries is kept: the caller starts again from the ledger.
fn missing_session(v:&V)->bool {
    if v["type"]!="result" || !(crate::truthy(&v["is_error"]) || v["subtype"]!="success") {return false}
    let said=[&v["result"],&v["errors"]].into_iter().find(|x|crate::truthy(x))
        .map(|x|x.as_str().map_or_else(||crate::dumps(x),str::to_string)).unwrap_or_default();
    let said=said.chars().take(1000).collect::<String>().to_lowercase();
    said.contains("no conversation found") || said.contains("session not found")
}
impl Session {
    fn new(io:Box<dyn Wire>, stop:Stop, sid:String, model:String)->Self {
        Self{io,stop,sid,version:VERSION,tool:TOOL_JSON,fork_of:None,initialized:false,pending:None,echo:None,seen:Default::default(),counted:Default::default(),
             spent:[0;4],fresh:[0;4],latest:0,stream:None,stream_ended:false,block:None,allowed_model:model,
             said:Default::default(),written:Default::default(),writing:None,refused:false,missing:false,awaiting_init:true}
    }
    /// The words a step returns: all that is left, or what was written before one call.
    fn take_said(&mut self,call:Option<&str>)->Vec<V> {
        let end=call.and_then(|id|self.said.iter().position(|s|matches!(s,Said::Call(c) if c==id))).map_or(self.said.len(),|n|n+1);
        self.said.drain(..end).filter_map(|s|match s {Said::Text(t)=>Some(t),Said::Call(_)=>None}).collect()
    }
    fn dispatch(&mut self,call:V)->(Vec<V>,V,String) {
        let mut parts=self.take_said(Some(crate::s(&call["id"])));
        parts.push(call);
        (parts,self.report(),"tool_use".into())
    }
    /// native.gone: a process that ended is given a moment to say with what code.
    fn io_fail(&mut self,e:Fail)->Fail {
        match e {
            Fail::Error(s) if crate::codex_native::PIPE_GONE.contains(&s.as_str())=>Fail::Error(crate::codex_native::gone(GONE,&mut *self.io)),
            other=>claude_io(other),
        }
    }
    fn observe(&mut self,id:&str,u:&V) {
        if !u.is_object(){return}
        let counts=self.counted.entry(id.into()).or_default();
        let n=usage(u);
        let bump=std::array::from_fn(|i|n[i].saturating_sub(counts[i]));
        add(counts,bump);add(&mut self.fresh,bump);add(&mut self.spent,bump);
        self.latest=counts.iter().copied().fold(0,u64::saturating_add);
    }
    /// A terminal delta that has already been dequeued can be metered without accepting its reply.
    /// Only an established, same-session/model-owned stream with the parser's supported envelope qualifies.
    fn observe_rejected_delta(&mut self,v:&V) {
        let Some(id)=self.stream.clone() else{return};
        let e=&v["event"];let d=&e["delta"];let edits=&e["context_management"];
        if !self.initialized || self.refused || self.stream_ended || self.block.is_some()
            || v["type"]!="stream_event" || v["session_id"]!=self.sid || !v["parent_tool_use_id"].is_null()
            || unsafe_fields(v) || unsafe_fields(e) || unsafe_fields(d)
            || !keys(v,&["type","event","session_id","parent_tool_use_id","uuid","timestamp","api_message_id"])
            || v.get("api_message_id").is_some_and(|x|x.as_str()!=Some(id.as_str()))
            || e["type"]!="message_delta" || !keys(e,&["type","delta","usage","context_management"])
            || !keys(d,&["stop_reason","stop_sequence","stop_details","container"])
            || !matches!(d["stop_reason"].as_str(),Some("end_turn"|"tool_use"|"stop_sequence"|"refusal"|"max_tokens"|"model_context_window_exceeded"))
            || !(d["stop_sequence"].is_null() || d["stop_sequence"].is_string())
            || !d["container"].is_null()
            || !(edits.is_null() || (keys(edits,&["applied_edits"]) && edits["applied_edits"].as_array().is_some_and(Vec::is_empty)))
            || !valid_meter(&e["usage"],&[]){return}
        self.observe(&id,&e["usage"]);
    }
    /// Only the recognized successful, same-session result can reconcile a terminal limit report.
    /// Failed/unknown result shapes remain unmetered here; none of their text is accepted.
    fn observe_rejected_limit_result(&mut self,v:&V) {
        if !self.initialized || self.refused || self.stream.is_some() || v["session_id"]!=self.sid
            || !v["parent_tool_use_id"].is_null() || v["type"]!="result" || v["subtype"]!="success" || v["is_error"]!=false
            || !v["permission_denials"].as_array().is_some_and(Vec::is_empty) || unsafe_fields(v)
            || !v["api_error_status"].is_null() || !(v["safety_stops"].is_null() || v["safety_stops"].as_u64()==Some(0))
            || !keys(v,&["type","subtype","session_id","parent_tool_use_id","is_error","permission_denials","stop_reason","usage",
                "uuid","written_at","result","api_error_status","begun_message_ids","fast_mode_disabled_reason","fast_mode_state",
                "first_content_frame_ms","model_usage_since_last_result","num_turns","queued_turn_count","result_index","safety_stops",
                "terminal_reason","time_to_request_ms","ttft_stream_ms"])
            || !matches!(v["stop_reason"].as_str(),Some("max_tokens"|"model_context_window_exceeded"))
            || !valid_meter(&v["usage"],&["cache_creation","fallback_credit","inference_geo","iterations","output_tokens_details",
                "server_tool_use","service_tier","speed"]){return}
        let total=usage(&v["usage"]);
        let rest=std::array::from_fn(|i|total[i].saturating_sub(self.spent[i]));
        add(&mut self.fresh,rest);add(&mut self.spent,rest);
    }
    fn report(&self)->V {
        let mut value=meter(self.fresh);
        let total=self.fresh.iter().copied().fold(0,u64::saturating_add);
        if total>0 && self.latest>0 && total!=self.latest {value["context_tokens"]=json!(self.latest)}
        value
    }
    fn send(&mut self,v:V,d:Instant)->Result<()> { let sent=self.io.send(v,d,&self.stop);sent.map_err(|e|self.io_fail(e)) }
    fn response(&mut self, request:V, rpc:V, data:V,d:Instant)->Result<()> {
        self.send(json!({"type":"control_response","response":{"subtype":"success","request_id":request,
              "response":{"mcp_response":{"jsonrpc":"2.0","id":rpc,"result":data}}}}),d)
    }
    /// Gives the waiting call its result, and with it whatever the ledger gained behind that result (native.waiting).
    /// Of a result it is told has failed, Claude Code passes on the first and the last 5,000 characters. A failed build or test run is
    /// longer, and the runner names the file with all of the output in the middle. Such a result begins with "Exit N", so it says
    /// itself that it failed: a long one is given as a plain result and arrives whole. Python marks it, and loses the middle.
    fn answer(&mut self,said:Vec<V>,bad:bool,d:Instant)->Result<()> {
        let Some(p)=self.pending.take() else {return err("Claude Code is not waiting for a shell result.");};
        let bad=bad && said.iter().map(|t|crate::s(t).encode_utf16().count()).sum::<usize>()<=CUT;
        let content:Vec<V>=said.into_iter().map(|t|json!({"type":"text","text":t})).collect();
        self.echo=Some(p.call);
        self.response(p.request,p.rpc,json!({"content":content,"isError":bad}),d)
    }
    fn echo_valid(&self,v:&V)->bool {
        let Some(id)=self.echo.as_deref() else { return false };
        keys(v,&["type","message","parent_tool_use_id","session_id","uuid","timestamp","tool_use_result","tool_result_meta"])
            && v["parent_tool_use_id"].is_null() && keys(&v["message"],&["role","content"]) && v["message"]["role"]=="user"
            && v["message"]["content"].as_array().is_some_and(|bs|!bs.is_empty() && bs.iter().all(|b|
                b["type"]=="tool_result" && b["tool_use_id"]==id && keys(b,&["type","tool_use_id","content","is_error"])))
    }
    fn control(&mut self,v:&V,d:Instant)->Result<Option<V>> {
        let r=&v["request"]; let m=&r["message"]; let p=&m["params"];
        if !keys(r,&["subtype","server_name","message"]) || !id_ok(&v["request_id"]) || r["subtype"]!="mcp_message" || r["server_name"]!=SERVER
            || m["jsonrpc"]!="2.0" || !keys(m,&["jsonrpc","id","method","params"]) {
            return err("Claude Code requested unsupported host access. No command ran.");
        }
        let request=v["request_id"].clone();
        let rpc=m["id"].clone();
        match m["method"].as_str() {
            Some("initialize") if id_ok(&rpc) && matches!(p["protocolVersion"].as_str(),Some("2025-06-18" | "2025-03-26" | "2025-11-25")) => {
                self.response(request,rpc,json!({"protocolVersion":p["protocolVersion"],"capabilities":{"tools":{}},
                    "serverInfo":{"name":SERVER,"version":"1"}}),d)?;
            }
            Some("notifications/initialized") if rpc.is_null() => { self.response(request,rpc,json!({}),d)?; }
            Some("tools/list") if id_ok(&rpc) => {
                let spec:V=serde_json::from_str(self.tool).map_err(|_|Fail::Error("Invalid Baryframe shell schema.".into()))?;
                self.response(request,rpc,json!({"tools":[{"name":"shell","description":spec["description"],
                    "inputSchema":spec["input_schema"],"_meta":{"anthropic/maxResultSizeChars":500000}}]}),d)?;
            }
            Some("tools/call") if self.fork_of.is_none() && self.initialized && id_ok(&rpc) && p["name"]=="shell"
                && keys(p,&["name","arguments","_meta"]) => {
                let call=strid(&p["_meta"]["claudecode/toolUseId"])
                    .ok_or_else(||Fail::Error("Claude Code shell call has no stable ID.".into()))?.to_string();
                if self.pending.is_some() || !self.seen.insert(call.clone()) {return err("Claude Code repeated a shell call.");}
                self.awaiting_init=false;
                if !p["arguments"]["script"].is_string() {
                    // Answered like any other bad call, and the model sends it again. Nothing ran.
                    organic::drop(ROUTE,"unexpected tool call",p,false);
                    self.echo=Some(call);
                    self.response(request,rpc,json!({"content":[{"type":"text","text":"Use shell with a script string."}],"isError":true}),d)?;
                    return Ok(None)
                }
                let b=organic::shell(ROUTE,&json!(call),&p["name"],&p["arguments"])
                    .map_err(|_|Fail::Error("Unexpected or incomplete shell call. No command ran.".into()))?;
                self.pending=Some(Pending{request,rpc,call});
                return Ok(Some(b));
            }
            _=>return err("Claude Code requested an unsupported tool. No command ran."),
        }
        Ok(None)
    }
    fn after_tool(&mut self, said: Vec<V>, bad: bool, write_deadline: Instant, idle: Duration,
                  status: &crate::ledger::Emit, emit: &mut dyn FnMut(&str)) -> Result<(Vec<V>,V,String)> {
        // answer returns only after the matching MCP result has been flushed.
        self.answer(said, bad, write_deadline)?;
        if self.stop.is_set() { return Err(Fail::Stopped); }
        status(crate::ledger::Ev::Status(POST_TOOL_WAIT.into()));
        let mut waiting = true;
        // Only the validated text path can replace the wait with a reply.
        // App::stop, the next tool and Msg::Done own the other transitions.
        self.read_step(idle, &mut |text| {
            if waiting && !text.trim().is_empty() {
                waiting = false;
                status(crate::ledger::Ev::Status("Receiving reply…".into()));
            }
            emit(text);
        })
    }
    #[cfg(test)]
    fn listen(&mut self,d:Instant)->Result<(Vec<V>,V,String)> {
        self.read_step(d.saturating_duration_since(Instant::now()),&mut |_|{})
    }
    /// native.Signed.turn, when a step failed or was stopped: the tokens already reported in it, and those in frames that
    /// had arrived and were not read yet (claude_cli.Conversation.reconcile). None when there are none.
    fn unreported(&mut self)->Option<V> {
        for v in self.io.drain() {
            if !v["parent_tool_use_id"].is_null() || !(v["session_id"].is_null() || v["session_id"]==self.sid) {continue}
            let (e,m)=(&v["event"],if v["type"]=="assistant" {&v["message"]} else {&v["event"]["message"]});
            let model=m["model"]!="<synthetic>" && (m["role"].is_null() || m["role"]=="assistant");
            match (v["type"].as_str(),e["type"].as_str()) {
                (Some("stream_event"),Some("message_start"))=>{
                    self.stream=strid(&m["id"]).filter(|_|model).map(str::to_string);
                    if let Some(id)=self.stream.clone() {self.observe(&id,&m["usage"])}
                }
                (Some("stream_event"),Some("message_delta"))=>if let Some(id)=self.stream.clone() {self.observe(&id,&e["usage"])},
                (Some("stream_event"),Some("message_stop"))=>self.stream=None,
                (Some("assistant"),_) if model=>if let Some(id)=strid(&m["id"]) {self.observe(id,&m["usage"])},
                (Some("result"),_) if v["is_error"]==false && v["subtype"]=="success" && v["session_id"]==self.sid=>{
                    let total=usage(&v["usage"]);
                    let rest=std::array::from_fn(|i|total[i].saturating_sub(self.spent[i]));
                    add(&mut self.fresh,rest);add(&mut self.spent,rest);
                }
                _=>{}
            }
        }
        (self.fresh!=[0;4]).then(||meter(self.fresh))
    }
    fn read_step(&mut self,idle:Duration,emit:&mut dyn FnMut(&str))->Result<(Vec<V>,V,String)> {
        self.fresh=[0;4];self.latest=0;
        // The reply went on after the call that was just answered. Those words are shown now, in the order it wrote them.
        for said in &self.said { match said {Said::Text(t)=>emit(crate::s(&t["text"])),Said::Call(_)=>break} }
        let mut waiting:Option<V>=None;
        loop {
            let got=self.io.recv(Instant::now()+idle,&self.stop);
            let v=got.map_err(|e|self.io_fail(e))?;
            if self.stop.is_set(){self.observe_rejected_delta(&v);return Err(Fail::Stopped)}
            if missing_session(&v) {self.missing=true;return err("Claude Code could not open this conversation.")}
            // Only the unsaved refresh fork can introduce a new ID. It gets no
            // shell results, cannot dispatch a command, and never writes a cursor.
            if let Some(original)=&self.fork_of {
                if self.sid.is_empty() && !v["session_id"].is_null() {
                    let sid=crate::s(&v["session_id"]);
                    if !uuid(sid) || sid==original || !(v["type"]=="system" || v["type"]=="control_request") {
                        return err("Claude Code did not confirm a separate cache refresh session.")
                    }
                    self.sid=sid.to_owned();
                }
            }
            // Claude Code's own words end the turn at once, before a waiting call can run. Python reads on to the failed
            // result they announce and then says the same.
            if let Some(why)=own_words(&v,&self.sid) {return Err(Fail::Error(why))}
            if self.refused {return err(FLAGGED)}
            // claude_cli.Conversation.listen: a result that ends the turn without an answer is told in Python's words and
            // order. A result behind a waiting shell call stays a tool-sequence failure below.
            if v["type"]=="result" && waiting.is_none() {
                if crate::truthy(&v["is_error"]) || v["subtype"]!="success" {
                    return err("Claude Code failed. Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history.");
                }
                if v["session_id"]!=self.sid || !self.said.iter().any(|s|matches!(s,Said::Text(_))) {
                    return err("Claude Code returned no answer or a different session ID. No command ran.");
                }
                if matches!(v["stop_reason"].as_str(),Some("max_tokens"|"model_context_window_exceeded")) {
                    self.observe_rejected_limit_result(&v);
                    return err("Claude Code reached a limit. Incomplete response discarded. No command ran.");
                }
            }
            let d=Instant::now()+idle;
            let kind=v["type"].as_str().unwrap_or("");
            let subtype=v["subtype"].as_str().unwrap_or("");
            // Claude Code asks the API again by itself. Its notice of that names the error it met and is no part of a reply.
            if unsafe_fields(&v) && (kind,subtype)!=("system","api_retry") || !accepted_stop(&v["stop_reason"]) {
                return err("Claude Code returned an unsafe or incomplete response.");
            }
            if (v.get("subtype").is_some_and(|x|!x.is_null() && !x.is_string()))
                || (kind!="system" && kind!="result" && !subtype.is_empty())
                || (kind!="result" && v.get("permission_denials").is_some_and(|x|!x.as_array().is_some_and(Vec::is_empty)))
                // While one call waits for its reply to end, only the rest of that reply may arrive.
                || waiting.is_some() && matches!(kind,"user"|"result"|"control_request") {
                return err("Unsupported Claude Code status or tool sequence.");
            }
            // The notice that a shell call still runs names that call as its parent. Nothing else here may have one.
            if !v["parent_tool_use_id"].is_null() && kind!="tool_progress" || (!v["session_id"].is_null() && v["session_id"]!=self.sid) {
                return err("Claude Code returned data outside the expected session.");
            }
            if ["attachment","attachments","date_change","session_context","auto_mode_rules","sandbox_instructions","coordinator_context","context_sections"]
                 .iter().any(|k| v.get(*k).is_some()) {return err("Claude Code added unsupported host context.");}
            match (kind,subtype) {
                // The first announcement, and the one that opens each later turn of a held process, pass the same checks.
                ("system","init") if self.awaiting_init && self.stream.is_none() && self.block.is_none() && self.pending.is_none()
                    && v["session_id"]==self.sid && v["claude_code_version"]==self.version
                    && v["tools"].as_array().is_some_and(|a|a.len()==1 && a[0]==TOOL)
                    && v["mcp_servers"].as_array().is_some_and(|a|a.len()==1 && a[0]["name"]==SERVER && a[0]["status"]=="connected") => {
                    if !v["model"].as_str().is_some_and(|m| m==self.allowed_model
                        || m.starts_with(&(self.allowed_model.clone()+"-"))){return err("Claude Code selected an unapproved model.");}
                    self.initialized=true;self.awaiting_init=false;
                }
                ("system","init")=>return err("Claude Code announced an unexpected session, version or tool list. The native checkpoint was not saved."),
                ("control_request",_) => {
                    // The request for a call that is written in full can arrive when the reply's next block is already open.
                    // Nothing else may arrive inside a block.
                    let ask=&v["request"]["message"];
                    let written=ask["method"]=="tools/call"
                        && strid(&ask["params"]["_meta"]["claudecode/toolUseId"]).is_some_and(|id|self.written.contains(id));
                    if self.block.is_some() && !written || unsafe_fields(&v["request"]) || unsafe_fields(&ask["params"]) {
                        return err("Unsafe Claude Code control request.");
                    }
                    if let Some(b)=self.control(&v,d)? {
                        // A control request can precede the terminal usage/stop delta, and the reply's other calls.
                        // Never dispatch an unfinished stream ahead of a refusal.
                        if self.stream.is_some() && !self.stream_ended {waiting=Some(b);}
                        else {return Ok(self.dispatch(b));}
                    }
                }
                ("assistant",_) if self.initialized => {
                    let m=&v["message"];
                    let Some(id)=strid(&m["id"]) else {return err("Claude Code returned no assistant message id.");};
                    let Some(model)=m["model"].as_str() else {return err("Claude Code returned no assistant model.");};
                    if self.stream.as_deref().is_some_and(|open| open!=id) || unsafe_fields(m) || !accepted_stop(&m["stop_reason"]) || m["role"]!="assistant" || !(model==self.allowed_model || model.starts_with(&(self.allowed_model.clone()+"-"))) {
                        return err("Claude Code did not return output from the selected model.");
                    }
                    self.awaiting_init=false;
                    self.observe(id,&m["usage"]);
                    let Some(bs)=m["content"].as_array() else {return err("Invalid Claude Code assistant message.");};
                    for b in bs {
                        if unsafe_fields(b){return err("Unsafe Claude Code content.");}
                        if !organic::assistant(ROUTE,b) {continue}
                        match b["type"].as_str() {
                            Some("text") if b["text"].is_string() => {
                                organic::extras(ROUTE,b,&["type","role","text"]);
                                let t=b["text"].as_str().unwrap();
                                if !t.trim().is_empty() {self.said.push_back(Said::Text(crate::text(t)))}
                            }
                            Some("thinking"|"redacted_thinking")=>{}
                            Some("tool_use") if b["name"]==TOOL=>{
                                organic::extras(ROUTE,b,&["type","role","id","name","input","caller"]);
                                if let Some(call)=strid(&b["id"]) {self.said.push_back(Said::Call(call.into()))}
                            }
                            _=>return err("Claude Code returned an unsupported content block."),
                        }
                    }
                }
                ("stream_event","") if self.initialized && v["session_id"]==self.sid => {
                    let event=&v["event"];
                    let i=event["index"].as_u64();
                    let delta=&event["delta"];
                    // Recorded from Claude Code 2.1.337: every frame names the API message it belongs to, the opening
                    // frame adds its latency, and the opening frame and a thinking block's frames add a display mode.
                    let opening=event["type"]=="message_start";
                    let owner=if opening {event["message"]["id"].as_str()} else {self.stream.as_deref()};
                    let thinking=opening || (event["type"]=="content_block_start" && event["content_block"]["type"]=="thinking")
                        || (event["type"]=="content_block_delta" && delta["type"]=="thinking_delta");
                    if unsafe_fields(event) || unsafe_fields(delta) || !v["subtype"].is_null()
                        || !keys(&v,&["type","event","session_id","parent_tool_use_id","uuid","timestamp","api_message_id","ttft_ms","thinking_display"])
                        || v.get("api_message_id").is_some_and(|x|owner.is_none() || x.as_str()!=owner)
                        || v.get("ttft_ms").is_some_and(|x|!opening || !x.is_number())
                        || v.get("thinking_display").is_some_and(|x|!thinking || !x.is_string()) {
                        return Err(stream_failure(event));
                    }
                    if self.stream_ended && !matches!(event["type"].as_str(),Some("message_delta"|"message_stop"|"ping")){
                        return Err(stream_failure(event));
                    }
                    match event["type"].as_str() {
                        Some("ping") if keys(event,&["type"])=>{}
                        Some("message_start") if self.stream.is_none() && keys(event,&["type","message"])=>{
                            let m=&event["message"];
                            let id=strid(&m["id"]).ok_or_else(||stream_failure(event))?;
                            if unsafe_fields(m) || !m["stop_reason"].is_null() || m["role"]!="assistant"
                                || !m["model"].as_str().is_some_and(|x|x==self.allowed_model
                                || x.starts_with(&(self.allowed_model.clone()+"-"))) {return Err(stream_failure(event));}
                            self.awaiting_init=false;self.written.clear();self.writing=None;
                            self.stream=Some(id.into());self.observe(id,&m["usage"]);
                        }
                        Some("message_delta") if !self.stream_ended && self.block.is_none() && keys(event,&["type","delta","usage","context_management"])
                            && keys(delta,&["stop_reason","stop_sequence","stop_details","container"])=>{
                            let id=self.stream.clone().ok_or_else(||stream_failure(event))?;
                            // Claude Code 2.1.337 lists the context edits the API applied. Only an empty list is a reply left as written.
                            let edits=&event["context_management"];
                            let unedited=edits.is_null() || (keys(edits,&["applied_edits"]) && edits["applied_edits"].as_array().is_some_and(Vec::is_empty));
                            // claude_cli.py:463-464: stop before the CLI can supply a continuation on the user's behalf.
                            if matches!(delta["stop_reason"].as_str(),Some("max_tokens"|"model_context_window_exceeded")) {
                                // This is still a validated same-message usage meter, even though its reply is rejected.
                                self.observe(&id,&event["usage"]);
                                return err("Claude Code reached a limit. Incomplete response discarded.");
                            }
                            if !accepted_stop(&delta["stop_reason"]) || !unedited || !delta["container"].is_null() {
                                if delta["stop_reason"]=="refusal" {self.observe_rejected_delta(&v);}
                                return err("Claude Code returned an incomplete, rewritten or refused response.");
                            }
                            self.observe(&id,&event["usage"]);
                            self.stream_ended=!delta["stop_reason"].is_null();
                            if let Some(call)=waiting.take_if(|_|self.stream_ended) {
                                if delta["stop_reason"]!="tool_use"{return Err(stream_failure(event))}
                                return Ok(self.dispatch(call));
                            }
                        }
                        Some("message_stop") if self.stream.is_some() && self.block.is_none() && waiting.is_none() && keys(event,&["type"])=>{
                            self.stream=None;self.stream_ended=false;
                        }
                        Some("content_block_start") if self.stream.is_some() && self.block.is_none()
                            && keys(event,&["type","index","content_block"])=>{
                            let b=&event["content_block"];
                            if unsafe_fields(b){return Err(stream_failure(event));}
                            let block=match b["type"].as_str() {
                                Some("text") if b["text"].is_string() && keys(b,&["type","text","citations"])=>Block::Text,
                                Some("thinking") if b["thinking"].is_string() && keys(b,&["type","thinking","signature"])=>Block::Thinking,
                                Some("redacted_thinking") if b["data"].is_string() && keys(b,&["type","data"])=>Block::Redacted,
                                Some("tool_use") if b["name"]==TOOL && strid(&b["id"]).is_some() && b["input"].is_object()
                                    && keys(b,&["type","id","name","input","caller"]) && (b["caller"].is_null() ||
                                    (keys(&b["caller"],&["type"]) && b["caller"]["type"]=="direct"))=>Block::Shell,
                                _=>return Err(stream_failure(event)),
                            };
                            self.block=Some((i.ok_or_else(||stream_failure(event))?,block));
                            self.writing=matches!(block,Block::Shell).then(||crate::s(&b["id"]).to_string());
                        }
                        Some("content_block_delta") if keys(event,&["type","index","delta"])=>{
                            let (_,block)=self.block.filter(|(idx,_)|Some(*idx)==i).ok_or_else(||stream_failure(event))?;
                            match (block,delta["type"].as_str()) {
                                (Block::Text,Some("text_delta")) if keys(delta,&["type","text"]) => {
                                    let t=delta["text"].as_str().ok_or_else(||stream_failure(event))?;
                                    // Words behind a call are shown when that call has run, with the step they belong to.
                                    if self.written.is_empty() {emit(t)}
                                }
                                (Block::Thinking,Some("thinking_delta")) if keys(delta,&["type","thinking","estimated_tokens"]) && delta["thinking"].is_string()
                                    && (delta["estimated_tokens"].is_null() || delta["estimated_tokens"].is_u64())=>{},
                                (Block::Thinking,Some("signature_delta")) if keys(delta,&["type","signature"]) && delta["signature"].is_string()=>{},
                                (Block::Shell,Some("input_json_delta")) if keys(delta,&["type","partial_json"]) && delta["partial_json"].is_string()=>{},
                                _=>return Err(stream_failure(event)),
                            }
                        }
                        Some("content_block_stop") if keys(event,&["type","index"]) && self.block.is_some_and(|(idx,_)|Some(idx)==i)=>{
                            self.block=None;
                            self.written.extend(self.writing.take());
                        }
                        _=>return Err(stream_failure(event)),
                    }
                }
                ("user",_) if self.initialized && self.echo_valid(&v) => {self.echo=None;}
                ("user",_) => {organic::drop(ROUTE,"harness message",&v,false);return err(INSERTED)}
                ("result","success") if self.initialized && self.stream.is_none() && v["session_id"]==self.sid
                    && v["is_error"]==false && v["permission_denials"].as_array().is_some_and(Vec::is_empty)
                    && !matches!(v["stop_reason"].as_str(),Some("max_tokens"|"model_context_window_exceeded"|"refusal"|"pause_turn")) => {
                    let total=usage(&v["usage"]);
                    add(&mut self.fresh,std::array::from_fn(|i|total[i].saturating_sub(self.spent[i])));
                    let parts=self.take_said(None);
                    if parts.is_empty(){return err("Claude Code returned no answer or a different session ID. No command ran.");}
                    return Ok((parts,self.report(),"end_turn".into()));
                }
                ("result",_)=>return err("Claude Code did not complete successfully. The native checkpoint was not saved."),
                ("system","status") if v["status"].is_null() && v["permissionMode"].is_null()=>{}
                // Claude Code 2.1.337 announces each API request it starts, between replies. Compaction and
                // every other status still stop the step.
                ("system","status") if self.initialized && self.stream.is_none() && v["status"]=="requesting"
                    && v["session_id"]==self.sid && keys(&v,&["type","subtype","status","session_id","uuid","written_at"])=>{}
                ("system","model_refusal_no_fallback") if self.initialized && v["session_id"]==self.sid => {self.refused=true}
                ("system","ui_invalidate"|"api_retry"|"thinking_tokens")
                    |("rate_limit_event"|"keep_alive"|"tool_progress",_)=>{}
                _=>return Err(unknown_event(&v)),
            }
        }
    }
}

/// process::spawn, or a test's stand-in for Claude Code: (exe, folder, model, system, effort, ttl, cap, sid, resume, stop).
type Spawn = fn(&Path,&Path,&str,&str,&str,&str,u64,&str,bool,bool,&Stop)->Result<Box<dyn Wire>>;
type Verify = fn(&Path,&Path,&Stop)->Result<&'static str>;
#[derive(Clone)]
pub struct Warm {
    exe:PathBuf, folder:PathBuf, system:String, model:String, sid:String, effort:String, ttl:String, cap:u64,
    version:&'static str, verify:Verify, spawn:Spawn,
}
pub const KEEP:Duration=Duration::from_secs(50*60);
const PING:&str="Cache refresh only. There is nothing to do. Reply with the word ok and do not call the tool.";
impl Warm {
    pub(crate) fn refresh(&self,stop:&Stop)->Result<u64>{
        if stop.is_set(){return Err(Fail::Stopped)}
        if self.ttl!="1h" || !uuid(&self.sid) || self.version!=(self.verify)(&self.exe,&self.folder,stop)? {
            return err("The Claude cache refresh settings no longer match the saved session.")
        }
        let io=(self.spawn)(&self.exe,&self.folder,&self.model,&self.system,&self.effort,&self.ttl,self.cap,&self.sid,true,true,stop)?;
        let mut s=Session::new(io,stop.clone(),String::new(),self.model.clone());
        s.fork_of=Some(self.sid.clone());s.version=self.version;s.tool=crate::site::tool(&self.system);
        let limit=Duration::from_secs(180);
        s.send(spoken(PING),Instant::now()+limit)?;
        let (_,usage,reason)=s.read_step(limit,&mut |_|{})?;
        if reason!="end_turn" || stop.is_set() || s.pending.is_some() {return err("Claude cache refresh did not finish.")}
        Ok(usage["cache_read_input_tokens"].as_u64().unwrap_or(0))
    }
}
/// The process that wrote a chat's cursor, kept between turns or while one of its shell calls waits for a result.
pub struct Held {
    session:Session, cursor:V, shape:Warm, since:Instant,
}
impl Held {
    /// Unused for this long. App.poll closes it then.
    pub fn idle(&self,limit:Duration)->bool { self.since.elapsed()>=limit }
    pub fn available(&mut self,limit:Duration)->bool { !self.idle(limit) && self.session.io.running() }
    pub fn live_id(&mut self)->Option<String>{self.session.io.running().then(||self.session.sid.clone())}
    pub fn exit_code(&mut self)->Option<i32>{self.session.io.exit_code()}
    /// The ledger still ends where this conversation does.
    pub(crate) fn fits(&self,cursor:&V)->bool {self.cursor==*cursor}
    /// SignedClaude.warm: what reads this conversation's cache again. Not while a shell call waits: its turn is still open.
    pub(crate) fn warm(&self)->Option<Warm> {self.session.pending.is_none().then(||self.shape.clone())}
}
/// process::ask, or a test's stand-in: (exe, folder, model, system, ttl, body, helper, limit, stop) -> (output, exit code).
type Ask = fn(&Path,&Path,&str,&str,&str,&str,bool,Duration,&Stop)->Result<(Vec<u8>,i32)>;
/// What SignedClaude.once tells the one question that writes a handoff.
const ONCE: &str = "Write only the requested handoff.";
struct Claude {
    status: crate::ledger::Emit,
    stop:Stop, exe:PathBuf, chat:Option<PathBuf>, system:String, effort:String, ttl:String, cap:u64,
    partial:Option<V>, timeout:Duration,
    /// The cursor the ledger holds, which the caller gives before each step, and the one the last step left to be saved.
    old:V, next:Option<V>,
    /// The process that left it (native.py's chat.claude).
    held:Option<Held>,
    /// native.Signed.noted: what was stripped and already shown to the owner, with whether the conversation was kept.
    noted:HashSet<(String,bool)>,
    spawn:Spawn, ask:Ask, verify:Verify,
}
impl Claude {
    /// native.Signed.turn: give Claude Code what is new in the ledger and read the model's next step. The process that holds
    /// a waiting shell call is the only one that can take its result. Without it, and whenever the ledger or the settings do
    /// not match, the chat starts again from the ledger.
    fn step(&mut self,model:&str,msg:&[V],emit:&mut dyn FnMut(&str))->Result<(Vec<V>,V,String)> {
        let (old,held)=(std::mem::take(&mut self.old),self.held.take());
        self.next=None;
        if self.stop.is_set() {return Err(Fail::Stopped)}
        let chat=self.chat.clone().ok_or_else(||Fail::Error("Claude Code requires a bound Baryframe chat.".into()))?;
        let folder=chat.parent().ok_or_else(||Fail::Error("Claude Code requires a private work folder.".into()))?.join("claude-rust-work");
        let system=self.system.clone();
        // A held process counts only while it runs, for the cursor it left, with the settings it was started with.
        let mut live=held.filter(|h|h.fits(&old) && h.shape.model==model && h.shape.system==system && h.shape.effort==self.effort
                && h.shape.ttl==self.ttl && h.shape.cap==self.cap && h.shape.exe==self.exe && h.shape.folder==folder)
            .and_then(|mut h|h.session.io.running().then_some(h));
        let waits=old.get("pending").is_some();
        let mut answer=live.as_ref().filter(|_|waits).and_then(|h|{
            let (_,n)=kept(&old,&binding(&chat,model,&system,&self.exe,h.shape.version),msg)?;
            let call=&h.session.pending.as_ref()?.call;
            if old["pending"]!=call.as_str() {return None}
            waiting(&msg[n..],call)
        });
        if waits && answer.is_none() {live=None}
        let answers=answer.is_some();
        let version=match live.as_ref().filter(|_|answers) {
            Some(h)=>h.shape.version,
            None=>{
                let version=(self.verify)(&self.exe,&folder,&self.stop)?;
                if model==crate::provider::OPUS56 && version!=CURRENT {return err("Opus 5.6 requires the verified Claude Code 2.1.354 client.")}
                version
            }
        };
        let key=binding(&chat,model,&system,&self.exe,version);
        let mut known=if answers {kept(&old,&key,msg)} else {resume(&old,&key,msg)}.map(|(id,n)|(id.to_string(),n));
        live=live.filter(|h|known.is_some() && h.shape.version==version && h.session.pending.is_some()==answers);
        loop {
            let from=known.as_ref().map_or(0,|(_,n)|*n);
            let (mut talk,shape)=if let Some(h)=live.take() {
                let mut talk=h.session;
                talk.stop=self.stop.clone();
                talk.fresh=[0;4];talk.latest=0;
                if !answers {
                    // A new owner turn: Claude Code counts from nothing again, and announces its session again.
                    talk.spent=[0;4];talk.counted.clear();talk.awaiting_init=true;
                }
                (talk,h.shape)
            } else {
                let sid=known.as_ref().map_or_else(fresh_sid,|(id,_)|id.clone());
                (self.status)(crate::ledger::Ev::Status(format!("{}{ROUTE}",if known.is_some() {"Resuming "} else {"Starting "})));
                let io=(self.spawn)(&self.exe,&folder,model,&system,&self.effort,&self.ttl,self.cap,&sid,known.is_some(),false,&self.stop)?;
                let mut talk=Session::new(io,self.stop.clone(),sid.clone(),model.into());
                talk.version=version;talk.tool=crate::site::tool(&system);
                (talk,Warm{exe:self.exe.clone(),folder:folder.clone(),system:system.clone(),model:model.into(),sid,effort:self.effort.clone(),
                    ttl:self.ttl.clone(),cap:self.cap,version,verify:self.verify,spawn:self.spawn})
            };
            let before=organic::mark();
            let mut read=match answer.take() {
                Some((said,bad))=>{
                    // The wait is named when the result is all that is new. With the owner's next words or a handoff
                    // instruction behind it, the status the turn has set stays.
                    let status=if msg.len()==from+1 {self.status.clone()} else {crate::ledger::quiet()};
                    talk.after_tool(said,bad,Instant::now()+self.timeout,post_tool_idle(self.timeout),&status,&mut *emit)
                }
                None=>input(&msg[from..]).and_then(|said|talk.send(said,Instant::now()+self.timeout))
                    .and_then(|_|talk.read_step(self.timeout,&mut *emit)),
            };
            if read.is_ok() && self.stop.is_set() {read=Err(Fail::Stopped)}
            let (parts,used,why)=match read {
                Ok(step)=>step,
                // A resumed conversation Claude Code no longer has is started again, once, from the whole ledger. One that was
                // not resumed, or the second try, is a failure.
                Err(_) if talk.missing && known.is_some() && !answers=>{
                    (self.status)(crate::ledger::Ev::Notice(format!("Native {ROUTE} history expired. Restoring from the FreeHand conversation.")));
                    if self.stop.is_set() {return Err(Fail::Stopped)}
                    known=None;
                    continue
                }
                Err(e)=>{self.partial=talk.unreported();return Err(e)}
            };
            let status=&self.status;
            let lost=stripped(ROUTE,before,&mut self.noted,&mut |words|status(crate::ledger::Ev::Notice(words)));
            if !lost {
                let mut committed=msg.to_vec();
                committed.push(json!({"role":"assistant","content":parts}));
                let mut cursor=json!({"kind":"rust-claude-1","id":talk.sid,"binding":key,"count":committed.len(),"prefix":digest(&committed)});
                if let Some(p)=&talk.pending {cursor["pending"]=json!(p.call)}
                self.next=Some(cursor.clone());
                self.held=Some(Held{session:talk,cursor,shape,since:Instant::now()});
            }
            return Ok((parts,used,why))
        }
    }
}
impl Native for Claude {
    fn status_sink(&mut self, sink: crate::ledger::Emit) { self.status = sink; }
    fn call(&mut self,model:&str,msg:&[V],emit:&mut dyn FnMut(&str),summary:bool)->Result<(Vec<V>,V,String)> {
        self.partial=None;
        if !crate::provider::claude_subscription_model(model) {return err("The Claude Code route only accepts configured Claude models.");}
        if !summary {return self.step(model,msg,emit)}
        // native.Signed.call(summary=True): SignedClaude.once, one `claude -p` with no tools that saves nothing, given the last
        // message's text. The chat's own conversation is not touched: if this handoff comes to nothing, it goes on.
        let Some(prompt)=msg.last().and_then(|m|m["content"][0]["text"].as_str()) else {return err("Invalid Claude Code handoff request.")};
        let (said,used)=one_shot(self.ask,&self.exe,prompt,&crate::site::beside(&self.system,ONCE),&self.stop,model,&self.ttl,false,self.timeout)?;
        Ok((vec![crate::text(&said)],used,"end_turn".into()))
    }
    // A process that is held is compared with these when it is next needed, so a change here does not have to end it.
    fn set_system(&mut self,system:String){self.system=system;}
    fn system(&self)->String{self.system.clone()}
    fn effort(&mut self,effort:String){self.effort=effort;}
    fn bind(&mut self,path:Option<&Path>){
        let p=path.and_then(|p|p.parent().and_then(|x|x.canonicalize().ok()).and_then(|dir|p.file_name().map(|n|dir.join(n))));
        if self.chat!=p{self.old=V::Null;self.next=None;self.chat=p;}
    }
    fn reply_max(&mut self,cap:u64){self.cap=cap;}
    fn durable_cursor(&self)->bool {true}
    fn restore_cursor(&mut self,v:V){self.old=v;}
    fn accept_claude(&mut self,held:Held){self.held=Some(held)}
    fn take_claude(&mut self)->Option<Held>{self.held.take()}
    fn checkpoint(&self)->Option<V>{self.next.clone()}
    fn take_partial_usage(&mut self)->Option<V>{self.partial.take()}
    fn cancel(&mut self){self.stop.set();self.held=None;self.next=None;}
    fn handoff_ok(&self)->bool {true}
    fn close(&mut self){self.held=None;self.next=None;}
    fn label(&self)->&'static str {ROUTE}
}

pub(crate) fn executable(cfg:&V)->Result<PathBuf>{
    if !cfg!(windows) {return err("Claude Code subscription sessions are available on Windows only in this build.");}
    let hint=crate::prefs::get_s(cfg,"claude_exe","");
    let own=hint.is_empty();
    let exe=if own{ std::env::var_os("USERPROFILE").map(|x|installed(Path::new(&x))).unwrap_or_default() } else{PathBuf::from(hint)};
    // The installer's kept copies are named by version alone. What the owner names must be an .exe.
    if !exe.is_absolute() || !exe.is_file() || !(own || exe.extension().and_then(|x|x.to_str()).is_some_and(|x|x.eq_ignore_ascii_case("exe"))) {
        return err("Install Claude Code or set claude_exe to the installed Windows executable.");
    }
    Ok(exe)
}
/// claude_cli.model_choices: the exact model each menu entry resolves to, with the efforts it takes.
fn model_choices(rows:&V)->serde_json::Map<String,V> {
    let mut found=serde_json::Map::new();
    for row in crate::arr(rows) {
        let Some(mid)=row["resolvedModel"].as_str().filter(|m|crate::provider::claude_subscription_model(m)) else {continue};
        let mut item=json!({});
        if let Some(offered)=row["supportedEffortLevels"].as_array() {
            item["efforts"]=["low","medium","high","xhigh","max"].iter().filter(|e|offered.iter().any(|o|o==*e)).map(|e|json!(e)).collect();
        }
        found.insert(mid.into(),item);
    }
    found
}
const CATALOG_REQUEST:&str="model-catalog";
/// The reply to one `initialize` control request. Anything that looks like a conversation is refused.
fn catalog_reply(raw:&[u8],code:i32)->Result<serde_json::Map<String,V>> {
    let missing=||Fail::Error("Claude Code did not return its model list.".into());
    if code!=0 || raw.len()>4*1024*1024 {return Err(missing())}
    let records=raw.split(|b|*b==b'\n').filter(|l|!l.trim_ascii().is_empty()).map(serde_json::from_slice::<V>)
        .collect::<std::result::Result<Vec<_>,_>>().map_err(|_|missing())?;
    if records.iter().any(|r|matches!(r["type"].as_str(),Some("user"|"assistant"|"control_request"))) {
        return err("Unexpected Claude Code catalog data.");
    }
    records.iter().find(|r|r["type"]=="control_response" && r["response"]["request_id"]==CATALOG_REQUEST && r["response"]["subtype"]=="success")
        .map(|r|model_choices(&r["response"]["response"]["models"])).ok_or_else(missing)
}
/// claude_cli.models: the subscription's model list, asked for with a control request and never a prompt.
pub fn models(cfg:&V,stop:&Stop)->Result<serde_json::Map<String,V>> {
    let exe=executable(cfg)?;
    let dir=crate::RunFolder::new("claude-models")?;
    let (raw,code)=process::catalog(&exe,&dir,stop)?;
    catalog_reply(&raw,code)
}
pub fn login(cfg:&V)->Result<()> {crate::codex_native::owner_login(executable(cfg)?,&["auth","login"])}
#[cfg(windows)]
pub fn status(cfg:&V,stop:&Stop)->Result<()> {
    let exe=executable(cfg)?;
    let dir=crate::RunFolder::new("claude-status")?;
    process::verified(&exe,&dir,stop)?;
    Ok(())
}
#[cfg(not(windows))]
pub fn status(_: &V,_: &Stop)->Result<()> {err("Claude Code subscription status requires Windows.")}
pub fn native_factory(name:&str,stop:Stop,cfg:&V)->Option<std::result::Result<Box<dyn Native>,String>> {
    if name!="Claude Code" {return crate::codex_native::make(name,stop,cfg);}
    let exe=match executable(cfg){Ok(exe)=>exe,Err(e)=>return Some(Err(e.msg()))};
    let cache=crate::prefs::get(cfg,"claude_cache","").as_u64().unwrap_or(60);
    let ttl=if cache==0{"off"}else if cache<=5{"5m"}else{"1h"};
    Some(Ok(Box::new(Claude{stop,exe,chat:None,system:String::new(),effort:String::new(),ttl:ttl.into(),cap:0,
        status:crate::ledger::quiet(), timeout:response_idle(cfg),
        partial:None,old:V::Null,next:None,held:None,noted:Default::default(),
        spawn:process::spawn,ask:process::ask,verify:process::verified})))
}

const ROUTE: &str = "Claude Code";
const WORKSPACE: &str = "Workspace: Alpine Linux x86_64, /data/project.";
/// claude_cli.describe: what a cache time in minutes does.
pub fn describe(minutes:i64)->String {
    if minutes<=0 {"Prompt caching is off. Saved conversations still resume.".into()}
    else if minutes<=5 {"Uses the 5-minute cache. Lowest write cost, for closely spaced turns.".into()}
    else if minutes<=60 {"Uses the 1-hour cache, the longest Claude offers. Cache writes can cost more.".into()}
    else {
        let rest=if minutes%60==0{String::new()}else{format!(" {} min",minutes%60)};
        format!("Uses the 1-hour cache and reads it again about every 50 minutes while FreeHand is open, for up to {} h{rest} after a chat's last turn. Each refresh rereads that chat from the cache and uses a little of your plan.",minutes/60)
    }
}
/// claude_cli.spoken: the user's words as Claude Code is given them. A list of blocks, never a bare string, which Claude
/// Code would search for "@name" file references. A leading "/" is a block of its own, or it is read as a command.
fn spoken(text:&str)->V {
    let content=if text.starts_with('/') && text.len()>1 {vec![json!({"type":"text","text":"/"}),json!({"type":"text","text":&text[1..]})]}
        else {vec![json!({"type":"text","text":text})]};
    json!({"type":"user","message":{"role":"user","content":content}})
}
/// What one `claude -p` run printed, reduced to the model's text and its usage. None is every way claude_cli.invoke gives
/// up: output that is not JSON events, Claude Code's own words in the model's place, an error, a cut reply, anything but text.
fn answer(raw:&[u8],code:i32)->Result<Option<(String,V)>> {
    let mut events=vec![];
    for line in raw.split(|b|matches!(*b,b'\n'|b'\r')) {
        if line.iter().all(u8::is_ascii_whitespace) {continue}
        let Ok(event)=serde_json::from_slice::<V>(line) else {return Ok(None)};
        if !event.is_object() {return Ok(None)}
        events.push(event);
    }
    let Some(data)=events.iter().rev().find(|e|e["type"]=="result") else {return Ok(None)};
    let mut parts=vec![];
    for event in &events {
        let message=&event["message"];
        if crate::truthy(message) && !message.is_object() {return Ok(None)}
        if event["type"]!="assistant" {continue}
        if message["model"]=="<synthetic>" {
            organic::drop(ROUTE,"harness answer",&message["content"],false);
            return Ok(None)
        }
        if event.get("message").is_none() {return Ok(None)}
        if organic::assistant(ROUTE,message) {
            match organic::blocks(ROUTE,crate::arr(&message["content"]),None) {
                Ok(kept)=>parts.extend(kept),
                Err(_)=>return err("Unexpected or incomplete shell call. No command ran."),
            }
        }
    }
    if code!=0 || crate::truthy(&data["is_error"]) || matches!(data["stop_reason"].as_str(),Some("max_tokens"|"model_context_window_exceeded")) {return Ok(None)}
    if parts.is_empty() || parts.iter().any(|p|p["type"]!="text") {return Ok(None)}
    let Some(used)=data.get("usage").filter(|u|u.is_object() || !crate::truthy(u)) else {return Ok(None)};
    Ok(Some((parts.iter().map(|p|crate::s(&p["text"])).collect::<Vec<_>>().join("\n"),meter(usage(used)))))
}
/// claude_cli.invoke(helper=True): one question to Claude Code for a project's subagent, with no tools, no saved session
/// and a spending cap. It runs in an empty folder of its own, under the same sign-in checks as a turn on this route.
pub fn invoke(payload:&str,system:&str,stop:&Stop,model:&str,cfg:&V)->Result<(String,V)> {
    if stop.is_set() {return Err(Fail::Stopped);}
    let exe=executable(cfg)?;
    let ttl=crate::prefs::lifetime(crate::prefs::get_n(cfg,"claude_cache",""));
    one_shot(process::ask,&exe,payload,system,stop,model,ttl,true,Duration::from_secs(120))
}
/// claude_cli.invoke: a helper's question has a spending cap and two minutes. A handoff (SignedClaude.once) has neither
/// cap nor helper deadline: it has the chat's own response time.
#[allow(clippy::too_many_arguments)]
fn one_shot(ask:Ask,exe:&Path,payload:&str,system:&str,stop:&Stop,model:&str,ttl:&str,helper:bool,limit:Duration)->Result<(String,V)> {
    if stop.is_set() {return Err(Fail::Stopped);}
    let dir=crate::RunFolder::new("claude-ask")?;
    // A question beside a chat that has another workspace names that one itself (site.rs).
    let system=if system.starts_with(crate::site::WORKSPACE) {system.to_string()} else {format!("{WORKSPACE}{CLIENT_NOTE} {system}")};
    let ran=ask(exe,&dir,model,&system,ttl,&(crate::dumps(&spoken(payload))+"\n"),helper,limit,stop);
    drop(dir);
    let (raw,code)=ran?;
    if stop.is_set() {return Err(Fail::Stopped);}
    answer(&raw,code)?.ok_or_else(||Fail::Error(format!("Claude Code did not return an answer{}. Check Windows Claude sign-in, model access, \
        effort level and plan limits. Type /claude in the chat box to check the sign-in.",if code!=0 {format!(" (exit {code})")} else {String::new()})))
}

#[cfg(windows)]
mod process {
    use super::*;
    use std::{io::Read, os::windows::process::CommandExt, process::{Command,Stdio}};
    /// claude_cli.LEAN: Claude Code's own switches for what it would otherwise add to a conversation or do on the side.
    const LEAN: [(&str,&str);10] = [
        ("DISABLE_AUTOUPDATER","1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC","1"),("CLAUDE_CODE_ATTRIBUTION_HEADER","0"),
        ("CLAUDE_CODE_TOTAL_TOKENS_REMINDER","off"),("ENABLE_TOOL_SEARCH","false"),("CLAUDE_CODE_DISABLE_ATTACHMENTS","1"),
        ("DISABLE_AUTO_COMPACT","1"),("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK","1"),("CLAUDE_CODE_DISABLE_REFUSAL_RETRY","1"),
        ("MAX_MCP_OUTPUT_TOKENS","1000000"),
    ];
    #[cfg(test)]
    thread_local!{
        /// What a test of the real client adds to its environment: a scratch profile, a loopback address and a synthetic key.
        pub(super) static SCRATCH:std::cell::RefCell<Vec<(&'static str,std::ffi::OsString)>> = const {std::cell::RefCell::new(Vec::new())};
    }
    /// claude_cli.environment: Claude Code with its own sign-in and nothing inherited: no API key, no other address, no project.
    fn client(exe:&Path)->Result<Command> {
        let mut c=Command::new(exe);
        crate::codex_native::process::clean_environment(&mut c)?;
        for (k,v) in LEAN {c.env(k,v);}
        #[cfg(test)]
        SCRATCH.with(|s|for (k,v) in s.borrow().iter() {c.env(k,v);});
        Ok(c)
    }
    /// claude_cli.unread: the owner's Claude Code settings files stay unread, apart from their effort defaults. Safe mode alone
    /// lets an output style, a language and extra folders from there into every conversation. Managed settings still apply.
    fn unread(c:&mut Command) {
        let own=c.get_envs().find(|(k,_)|k.eq_ignore_ascii_case("USERPROFILE")).and_then(|(_,v)|v)
            .and_then(|home|std::fs::read(Path::new(home).join(".claude").join("settings.json")).ok());
        c.args(["--setting-sources",""]);
        if let Some(kept)=own.and_then(|raw|effort_defaults(&raw)) {c.args(["--settings",&kept]);}
    }
    /// claude_cli.invoke's process, under the same sign-in check as a turn.
    #[allow(clippy::too_many_arguments)]
    pub fn ask(exe:&Path,folder:&Path,model:&str,system:&str,ttl:&str,body:&str,helper:bool,limit:Duration,stop:&Stop)->Result<(Vec<u8>,i32)> {
        verified(exe,folder,stop)?;
        question(exe,folder,model,system,ttl,body,helper,limit,stop)
    }
    /// One `claude -p` with the question on its input. Returns all it printed and its exit code. Stop ends it, and so does
    /// limit without an end. Only a helper's question carries the spending cap.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn question(exe:&Path,folder:&Path,model:&str,system:&str,ttl:&str,body:&str,helper:bool,limit:Duration,stop:&Stop)->Result<(Vec<u8>,i32)> {
        let mut c=client(exe)?;
        if ttl=="off"{c.env("DISABLE_PROMPT_CACHING","1");}else{c.env("CLAUDE_CODE_PROMPT_CACHE_TTL",ttl);}
        c.args(["-p","--model",model,"--safe-mode","--strict-mcp-config","--tools","","--disable-slash-commands",
            "--no-session-persistence","--permission-mode","dontAsk","--input-format","stream-json","--output-format","stream-json",
            "--verbose","--system-prompt",system]);
        unread(&mut c);
        if helper {c.args(["--max-budget-usd","0.50"]);}
        drive(c,folder,body,limit,stop)
    }
    /// claude_cli.models: the same signed-in client, given one control request and no model, system prompt or question.
    pub fn catalog(exe:&Path,folder:&Path,stop:&Stop)->Result<(Vec<u8>,i32)> {
        verified(exe,folder,stop)?;
        let mut c=client(exe)?;
        c.args(["-p","--safe-mode","--strict-mcp-config","--tools","","--disable-slash-commands","--permission-mode","dontAsk",
            "--setting-sources","","--no-session-persistence","--input-format","stream-json","--output-format","stream-json","--verbose"]);
        let ask=json!({"type":"control_request","request_id":CATALOG_REQUEST,"request":{"subtype":"initialize"}});
        drive(c,folder,&(crate::dumps(&ask)+"\n"),Duration::from_secs(25),stop)
    }
    fn drive(mut c:Command,folder:&Path,body:&str,limit:Duration,stop:&Stop)->Result<(Vec<u8>,i32)> {
        let mut p=c.current_dir(folder).creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|e|Fail::Error(e.to_string()))?;
        let (Some(mut to),Some(mut from))=(p.stdin.take(),p.stdout.take()) else {
            let _=p.kill();let _=p.wait();return err("Claude Code pipes are unavailable.");
        };
        let body=body.as_bytes().to_vec();
        // The pipe closes when the question is written, which is what tells Claude Code there is no more to read.
        std::thread::spawn(move||{use std::io::Write;let _=to.write_all(&body);});
        let (tx,rx)=std::sync::mpsc::channel();
        std::thread::spawn(move||{let mut buf=Vec::new();let _=from.read_to_end(&mut buf);let _=tx.send(buf);});
        let until=Instant::now()+limit;
        let mut raw=None;
        loop {
            if stop.is_set() || Instant::now()>until {
                let _=p.kill();let _=p.wait();
                return if stop.is_set(){Err(Fail::Stopped)}else{err("Claude Code response timed out.")};
            }
            if raw.is_none() {
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(buf)=>raw=Some(buf),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)=>{}
                    Err(_)=>raw=Some(Vec::new()),
                }
                continue;
            }
            match p.try_wait() {
                Ok(Some(status))=>return Ok((raw.unwrap_or_default(),status.code().unwrap_or(1))),
                Ok(None)=>std::thread::sleep(Duration::from_millis(30)),
                Err(e)=>{let _=p.kill();let _=p.wait();return Err(Fail::Error(e.to_string()));}
            }
        }
    }
    fn probe(exe:&Path, args:&[&str],cwd:&Path,stop:&Stop)->Result<Vec<u8>> {
        let mut p=client(exe)?.args(args).current_dir(cwd).creation_flags(0x08000000).stdin(Stdio::null())
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e|Fail::Error(e.to_string()))?;
        let Some(output)=p.stdout.take() else {let _=p.kill();let _=p.wait();return err("No Claude Code status pipe.");};
        let (tx,rx)=std::sync::mpsc::channel();
        std::thread::spawn(move||{
            let mut buf=Vec::new();
            let r=output.take(65536).read_to_end(&mut buf).map(|_|buf);
            let _=tx.send(r);
        });
        let until=Instant::now()+Duration::from_secs(10);
        loop {
            if stop.is_set() || Instant::now()>=until{
                let _=p.kill();let _=p.wait();
                return if stop.is_set(){Err(Fail::Stopped)}else{err("Claude Code status check timed out.")};
            }
            match p.try_wait() {
                Ok(Some(s)) if s.success()=>return match rx.recv_timeout(Duration::from_millis(500)){
                    Ok(Ok(b)) if b.len()<65536=>Ok(b), _=>err("Claude Code status output was malformed."),
                },
                Ok(Some(_))=>return err("Claude Code status check failed."),
                Err(e)=>{let _=p.kill();let _=p.wait();return Err(Fail::Error(e.to_string()));}
                _=>std::thread::sleep(Duration::from_millis(30)),
            }
        }
    }
    pub(super) fn verified(exe:&Path,folder:&Path,stop:&Stop)->Result<&'static str> {
        // Another chat may start here at the same time and make it first.
        if std::fs::symlink_metadata(folder).is_err(){std::fs::create_dir(folder).or_else(|e|if e.kind()==std::io::ErrorKind::AlreadyExists {Ok(())} else {Err(e)}).map_err(|e|Fail::Error(e.to_string()))?;}
        if crate::guest::reparse(folder) || !folder.is_dir(){return err("Claude Code work folder is not a private normal directory.");}
        let version=pin(&probe(exe,&["--version"],folder,stop)?)?;
        let auth:V=serde_json::from_slice(&probe(exe,&["auth","status","--json"],folder,stop)?)
            .map_err(|_|Fail::Error("Claude Code auth status was malformed.".into()))?;
        if auth["loggedIn"]!=true || auth["authMethod"]!="claude.ai" || auth["apiProvider"]!="firstParty" {
            return err("Sign into Claude Code with a Claude subscription first. No API-key fallback was used.");
        }
        Ok(version)
    }
    pub fn spawn(exe:&Path,folder:&Path,model:&str,system:&str,effort:&str,ttl:&str,cap:u64,sid:&str,resume:bool,fork:bool,stop:&Stop)->Result<Box<dyn Wire>> {
        if !matches!(effort,""|"low"|"medium"|"high"|"xhigh"|"max") {return err("The chosen effort is not available through Claude Code.");}
        if stop.is_set(){return Err(Fail::Stopped)}
        if crate::guest::reparse(folder) || !folder.is_dir(){return err("Claude Code work folder is not a private normal directory.");}
        if fork && !resume {return err("A cache refresh requires an existing conversation.")}
        let mut c=client(exe)?;
        if ttl=="off"{c.env("DISABLE_PROMPT_CACHING","1");}else{c.env("CLAUDE_CODE_PROMPT_CACHE_TTL",ttl);}
        if cap>0 {c.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS",cap.to_string());}
        c.args(["--model",model,"--safe-mode","--strict-mcp-config","--mcp-config",
            r#"{"mcpServers":{"freehand":{"type":"sdk","name":"freehand"}}}"#,
            "--tools","","--allowedTools",TOOL,"--disable-slash-commands","--permission-mode","dontAsk",
            "--input-format","stream-json","--output-format","stream-json","--verbose","--include-partial-messages",
            "--prompt-suggestions","false","--system-prompt",system]);
        unread(&mut c);
        c.args([if resume{"--resume"}else{"--session-id"},sid]);
        if !effort.is_empty(){c.args(["--effort",effort]);}
        if fork {c.args(["--fork-session","--no-session-persistence"]);}
        crate::codex_native::process::launch(c,folder)
    }
}
#[cfg(not(windows))]
mod process {
    use super::*;
    pub(super) fn verified(_: &Path,_:&Path,_:&Stop)->Result<&'static str> {err("Claude Code subscription status requires Windows.")}
    pub fn spawn(_: &Path,_:&Path,_:&str,_:&str,_:&str,_:&str,_:u64,_:&str,_:bool,_:bool,_:&Stop)->Result<Box<dyn Wire>> {
        err("The Claude Code subscription process is supported on Windows only.")
    }
    pub fn catalog(_: &Path,_:&Path,_:&Stop)->Result<(Vec<u8>,i32)> {err("Claude Code subscription status requires Windows.")}
    #[allow(clippy::too_many_arguments)]
    pub fn ask(_: &Path,_:&Path,_:&str,_:&str,_:&str,_:&str,_:bool,_:Duration,_:&Stop)->Result<(Vec<u8>,i32)> {
        err("The Claude Code subscription process is supported on Windows only.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque,sync::{Arc,Mutex}};
    pub(super) const SID:&str="01234567-89ab-4def-8123-456789abcdef";
    pub(super) const MODEL:&str="claude-opus-5-5";
    struct Fake{events:VecDeque<V>,sent:Arc<Mutex<Vec<V>>>}
    impl Wire for Fake{
        fn send(&mut self,v:V,_:Instant,_:&Stop)->Result<()>{self.sent.lock().unwrap().push(v);Ok(())}
        fn recv(&mut self,_:Instant,_:&Stop)->Result<V>{self.events.pop_front().ok_or_else(||Fail::Error("fixture ended".into()))}
    }
    pub(super) fn session(events:Vec<V>)->(Session,Arc<Mutex<Vec<V>>>){
        let sent=Arc::new(Mutex::new(Vec::new()));
        (Session::new(Box::new(Fake{events:events.into(),sent:sent.clone()}),Stop::new(),SID.into(),MODEL.into()),sent)
    }
    pub(super) fn init()->V{json!({"type":"system","subtype":"init","session_id":SID,"claude_code_version":VERSION,"model":MODEL,
        "tools":[TOOL],"mcp_servers":[{"name":SERVER,"status":"connected"}]})}
    pub(super) fn call(id:&str,n:u64)->V{json!({"type":"control_request","session_id":SID,"request_id":format!("r{n}"),"request":{
        "subtype":"mcp_message","server_name":SERVER,"message":{"jsonrpc":"2.0","id":n,"method":"tools/call",
             "params":{"name":"shell","arguments":{"script":"printf ok"},"_meta":{"claudecode/toolUseId":id}}}}})}
    fn ask()->V {json!({"role":"user","content":[{"type":"text","text":"test"}]})}
    fn committed(key:&str)->[V;2]{
        [json!({"role":"assistant","content":[{"type":"tool_use","id":key}]}),
         json!({"role":"user","content":[{"type":"tool_result","tool_use_id":key,"content":"ok","is_error":false}]})]
    }
    /// Gives the waiting call the result committed(key) holds, as Claude::step does.
    pub(super) fn reply(c:&mut Session,key:&str)->Result<()> {
        let (said,bad)=waiting(&committed(key)[1..],key).unwrap();
        c.answer(said,bad,Instant::now()+Duration::from_secs(1))
    }
    /// test_regressions.py::test_version_drift_warns_without_resetting: Python warns once and goes on with another version. Here
    /// only the two checked versions are used. Another is named, with what to do about it; output that is no version is not repeated.
    #[test]
    fn another_client_version_is_refused_by_name() {
        assert_eq!(pin(b"2.1.354 (Claude Code)\r\n"),Ok("2.1.354"));
        assert_eq!(pin(b"2.1.337 (Claude Code)\n"),Ok("2.1.337"));
        let says=|raw:&[u8]|pin(raw).unwrap_err().msg();
        assert_eq!(says(b"2.1.360 (Claude Code)\n"),"Claude Code 2.1.360 has not been verified with Baryframe, which works with 2.1.354 and 2.1.337. \
            Set claude_exe in Settings to a copy of one of them.");
        for odd in [&b""[..],b"\xff\xfe",b"error: no such thing",b"2.1.3540000000000000000000000000000000000000000000",b"12.1.354x\x1b[2J"] {
            assert!(says(odd).starts_with("Claude Code has not been verified"),"{odd:?}");
        }
    }
    /// The checked version is taken from the installer's own folder while it is there, whatever claude.exe has become.
    #[test]
    fn the_checked_client_outlives_an_update() {
        let home=std::env::temp_dir().join(format!("bf-home-{}",crate::token_hex(6)));
        let (bin,kept)=(home.join(".local/bin"),home.join(".local/share/claude/versions"));
        std::fs::create_dir_all(&bin).unwrap();std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(bin.join("claude.exe"),"newer").unwrap();std::fs::write(kept.join("2.1.360"),"newer").unwrap();
        assert_eq!(installed(&home),bin.join("claude.exe"));
        std::fs::create_dir(kept.join(CURRENT)).unwrap();
        assert_eq!(installed(&home),bin.join("claude.exe"),"a folder of that name is no client");
        std::fs::remove_dir(kept.join(CURRENT)).unwrap();
        std::fs::write(kept.join(CURRENT),"checked").unwrap();
        assert_eq!(installed(&home),kept.join(CURRENT));
        std::fs::remove_dir_all(&home).unwrap();
    }
    /// claude_cli.invoke: what one question's run printed becomes the model's text and its usage, or no answer at all.
    #[test]
    fn one_shot_answer_is_the_models_text_or_nothing(){
        let said=|t:&str|json!({"type":"assistant","message":{"role":"assistant","model":MODEL,"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":t}]}});
        let done=|extra:V|{let mut v=json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn",
            "usage":{"input_tokens":7,"output_tokens":3,"cache_read_input_tokens":2}});for (k,x) in extra.as_object().unwrap(){v[k.as_str()]=x.clone();} v};
        let run=|events:&[V],code:i32|answer(events.iter().map(|e|crate::dumps(e)+"\r\n").collect::<String>().as_bytes(),code);
        let init=json!({"type":"system","subtype":"init","session_id":SID});
        let usage=json!({"input_tokens":7,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":2});
        assert_eq!(run(&[init.clone(),said("First."),said("Second."),done(json!({}))],0),Ok(Some(("First.\nSecond.".into(),usage))));
        // An exit code, an error, a cut reply, a missing result or usage, and output that is not events: no answer.
        assert_eq!(run(&[said("Text."),done(json!({}))],1),Ok(None));
        assert_eq!(run(&[said("Text."),done(json!({"is_error":true}))],0),Ok(None));
        for cut in ["max_tokens","model_context_window_exceeded"] { assert_eq!(run(&[said("Text."),done(json!({"stop_reason":cut}))],0),Ok(None)); }
        assert_eq!(run(&[said("Text.")],0),Ok(None));
        assert_eq!(run(&[done(json!({}))],0),Ok(None));
        assert_eq!(run(&[said("Text."),json!({"type":"result","is_error":false})],0),Ok(None));
        assert_eq!(answer(b"not json\n",0),Ok(None));
        assert_eq!(answer(b"[]\n",0),Ok(None));
        // Claude Code's own words in the model's place are never passed off as the model's answer.
        let own=json!({"type":"assistant","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"Usage limit reached."}]}});
        assert_eq!(run(&[own,done(json!({}))],0),Ok(None));
        // A subagent has no tools. A call is no answer, and one FreeHand would not run says so.
        let call=|name:&str|json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Let me look."},
            {"type":"tool_use","id":"t1","name":name,"input":{"script":"ls"}}]}});
        assert_eq!(run(&[call("shell"),done(json!({}))],0),Ok(None));
        assert_eq!(run(&[call("Bash"),done(json!({}))],0),Err(Fail::Error("Unexpected or incomplete shell call. No command ran.".into())));
        // The question goes in as blocks, and a leading slash is a block of its own so that it is not read as a command.
        assert_eq!(spoken("/clear this")["message"]["content"],json!([{"type":"text","text":"/"},{"type":"text","text":"clear this"}]));
        assert_eq!(spoken("why @file?")["message"],json!({"role":"user","content":[{"type":"text","text":"why @file?"}]}));
        assert!(crate::prompt::SYSTEM.starts_with(WORKSPACE));
    }
    #[test]
    fn claude_native_two_shell_steps_share_one_cli_session() {
        let (mut c,sent)=session(vec![init(),call("u1",1),call("u2",2),
            json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"a3","model":MODEL,
                "content":[{"type":"text","text":"done"}],"usage":{"input_tokens":2,"output_tokens":4}}}),
            json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[],
                "usage":{"input_tokens":2,"output_tokens":4}})]);
        let d=Instant::now()+Duration::from_secs(1);
        c.send(input(&[ask()]).unwrap(),d).unwrap();
        assert_eq!(c.listen(d).unwrap().0[0]["id"],"u1");
        reply(&mut c,"u1").unwrap();
        assert_eq!(c.listen(d).unwrap().0[0]["id"],"u2");
        reply(&mut c,"u2").unwrap();
        let (p,u,reason)=c.listen(d).unwrap();
        assert_eq!(c.sid,SID);assert_eq!(reason,"end_turn");assert_eq!(p[0]["text"],"done");assert_eq!(u["output_tokens"],4);
        let sent=sent.lock().unwrap();
        assert_eq!(sent.len(),3);
        assert_eq!(sent.iter().filter(|x|x["type"]=="user").count(),1);
        assert_eq!(sent[1]["response"]["response"]["mcp_response"]["id"],1);
        assert_eq!(sent[2]["response"]["response"]["mcp_response"]["id"],2);
    }
    #[test]
    fn claude_native_resume_requires_the_exact_committed_prefix_and_binding() {
        let mut rows=vec![ask(),json!({"role":"assistant","content":[{"type":"text","text":"done"}]})];
        let cur=json!({"kind":"rust-claude-1","id":SID,"count":2,"binding":"mine","prefix":digest(&rows)});
        rows.push(ask());
        assert_eq!(resume(&cur,"mine",&rows),Some((SID,2)));
        // With a shell call waiting it is no conversation another process can open.
        let mut open=cur.clone();open["pending"]=json!("u1");
        assert_eq!((resume(&open,"mine",&rows),kept(&open,"mine",&rows)),(None,Some((SID,2))));
        assert_eq!(resume(&cur,"other",&rows),None);
        rows[1]["content"][0]["text"]=json!("tampered");
        assert_eq!(resume(&cur,"mine",&rows),None);
        assert_eq!(resume(&V::Null,"mine",&rows),None);
    }
    #[test]
    fn claude_native_never_dispatches_host_or_wrong_session_requests() {
        let mut host=call("u1",1);
        host["request"]["server_name"]=json!("foreign");
        let mut wrong=call("u1",1);
        wrong["session_id"]=json!("foreign");
        let mut toxic=init();
        toxic["tools"]=json!([TOOL,"Bash"]);
        for frames in [vec![init(),host],vec![init(),wrong],vec![toxic,call("u1",1)]]{
            let (mut c,s)=session(frames);
            assert!(c.listen(Instant::now()+Duration::from_secs(1)).is_err());
            assert!(c.pending.is_none());assert!(s.lock().unwrap().is_empty());
        }
    }

    pub(super) fn stream(e:V)->V { json!({"type":"stream_event","event":e,"session_id":SID,"parent_tool_use_id":null}) }
    pub(super) fn start(id:&str)->V {stream(json!({"type":"message_start","message":{"id":id,"role":"assistant",
        "type":"message","model":MODEL,"content":[],"usage":{"input_tokens":100,"output_tokens":1}}}))}
    /// Record only independently validated meter fields of a consumed, rejected frame;
    /// the reply, checkpoint and any waiting tool must still be rejected.
    #[test]
    fn meter_repro_consumed_terminal_frames(){
        let total=json!({"input_tokens":100,"output_tokens":16000});
        let terminal=stream(json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_sequence":null},"usage":total}));
        let altered=stream(json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"context_management":{"applied_edits":[{}]},"usage":total}));
        let mut malformed=terminal.clone();malformed["event"]["usage"]["cache_read_input_tokens"]=json!(-1);
        let mut wrong=terminal.clone();wrong["session_id"]=json!("00000000-0000-4000-8000-00000000dead");
        let mut child=terminal.clone();child["parent_tool_use_id"]=json!("child");
        let mut owner=terminal.clone();owner["api_message_id"]=json!("wrong");
        let mut extra=terminal.clone();extra["event"]["usage"]["unknown"]=json!(1);
        for (frame,want) in [(terminal,16000),(altered,1),(malformed,1),(wrong,1),(child,1),(owner,1),(extra,1)] {
            let (mut c,sent)=session(vec![init(),start("meter-repro"),frame]);
            assert!(c.listen(Instant::now()+Duration::from_secs(1)).is_err());
            let u=c.unreported().unwrap();
            assert_eq!(u["output_tokens"],want);
            assert!(sent.lock().unwrap().is_empty());
        }
        let limit=json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"max_tokens","session_id":SID,"permission_denials":[],"usage":total});
        let mut bad=limit.clone();bad["usage"]["input_tokens"]=json!("100");
        let mut wrong=limit.clone();wrong["session_id"]=json!("00000000-0000-4000-8000-00000000dead");
        let mut denied=limit.clone();denied["permission_denials"]=json!([{}]);
        let mut unknown=limit.clone();unknown["unknown"]=json!(true);
        let failed=json!({"type":"result","subtype":"error_during_execution","is_error":true,"session_id":SID,"usage":total});
        for (terminal,want) in [(limit,16000),(bad,1),(wrong,1),(denied,1),(unknown,1),(failed,1)] {
            let said=json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","model":MODEL,
                "id":"m","content":[{"type":"text","text":"uncommitted partial"}],"usage":{"input_tokens":100,"output_tokens":1}}});
            let (mut c,sent)=session(vec![init(),said,terminal]);
            assert!(c.listen(Instant::now()+Duration::from_secs(1)).is_err());
            assert_eq!(c.unreported().unwrap()["output_tokens"],want);
            assert!(sent.lock().unwrap().is_empty());
        }
        struct Race{frames:VecDeque<V>,sent:Arc<Mutex<Vec<V>>>}
        impl Wire for Race{
            fn send(&mut self,v:V,_:Instant,_:&Stop)->Result<()>{self.sent.lock().unwrap().push(v);Ok(())}
            fn recv(&mut self,_:Instant,stop:&Stop)->Result<V>{
                let f=self.frames.pop_front().ok_or_else(||Fail::Error("fixture ended".into()))?;
                if f["event"]["type"]=="message_delta"{stop.set();}
                Ok(f)
            }
        }
        let terminal=stream(json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":total}));
        let mut malformed=terminal.clone();malformed["event"]["usage"]["output_tokens"]=json!("16000");
        let mut wrong=terminal.clone();wrong["session_id"]=json!("00000000-0000-4000-8000-00000000dead");
        for (frame,want) in [(terminal,16000),(malformed,1),(wrong,1)]{
            let sent=Arc::new(Mutex::new(Vec::new()));
            let mut c=Session::new(Box::new(Race{frames:vec![init(),start("race"),frame].into(),sent:sent.clone()}),Stop::new(),SID.into(),MODEL.into());
            assert!(matches!(c.listen(Instant::now()+Duration::from_secs(1)),Err(Fail::Stopped)));
            assert_eq!(c.unreported().unwrap()["output_tokens"],want);
            assert!(sent.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn opus_xhigh_21337_typed_stream_after_21_steps(){
        let mut frames=vec![init()];
        assert_eq!(frames[0]["claude_code_version"],"2.1.337");
        for n in 1..=21 {
            let id=format!("call{n}");
            frames.extend([start(&format!("m{n}")),
                stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":TOOL,"id":id,"input":{}}})),
                stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}})),
                stream(json!({"type":"content_block_stop","index":0})),
                stream(json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":8}})),
                stream(json!({"type":"message_stop"})),call(&id,n)]);
        }
        frames.extend([start("last"),
            stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})),
            stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}})),
            stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture"}})),
            stream(json!({"type":"content_block_stop","index":0})),
            stream(json!({"type":"ping"})),
            stream(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})),
            stream(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"done"}})),
            stream(json!({"type":"content_block_stop","index":1})),
            json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"last","model":MODEL,
                "content":[{"type":"text","text":"done"}],"usage":{"input_tokens":100,"output_tokens":4}}}),
            stream(json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":8}})),
            stream(json!({"type":"message_stop"})),
            json!({"type":"result","session_id":SID,"subtype":"success","is_error":false,"permission_denials":[],
                "usage":{"input_tokens":2200,"output_tokens":176}})]);
        let (mut c,sent)=session(frames);
        let mut visible=String::new();
        for n in 1..=22 {
            let (parts,usage,why)=c.read_step(Duration::from_secs(1),&mut |s|visible.push_str(s)).unwrap();
            assert_eq!(usage["input_tokens"],100);
            assert_eq!(usage["output_tokens"],8);
            if n==22 {assert_eq!(why,"end_turn");assert_eq!(parts,vec![crate::text("done")]);break}
            let id=format!("call{n}");
            assert_eq!(parts[0]["id"],id);
            reply(&mut c,&id).unwrap();
        }
        assert_eq!(visible,"done");
        assert_eq!(sent.lock().unwrap().len(),21);
    }
    #[test]
    fn rejected_stream_frames_cannot_reach_shell_or_leak_payload(){
        let mut foreign=stream(json!({"type":"ping"}));
        foreign["session_id"]=json!("foreign");
        for e in [foreign,stream(json!({"type":"ping","extra":"private"})),
            stream(json!({"type":"private"})),stream(json!({"type":"moderation"})),
            stream(json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"private"}}})),
            stream(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"private"}})),
            stream(json!({"type":"message_delta","delta":{"stop_reason":"security"}}))] {
            let (mut c,sent)=session(vec![init(),start("m"),e,call("bad",1)]);
            let e=c.read_step(Duration::from_secs(1),&mut |_|panic!()).unwrap_err();
            assert!(!e.msg().contains("private"));
            assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn failure_keeps_received_usage_but_no_text_or_checkpoint(){
        let (mut c,_)=session(vec![init(),start("m"),stream(json!({"type":"moderation"}))]);
        assert!(c.read_step(Duration::from_secs(1),&mut |_|panic!()).is_err());
        assert_eq!(c.report()["input_tokens"],100);
        assert_eq!(c.report()["output_tokens"],1);
        c.fresh=[0;4];
        c.observe("m",&json!({"input_tokens":100,"output_tokens":9}));
        assert_eq!(c.report()["output_tokens"],8);
        assert_eq!(c.report()["context_tokens"],109);
    }
    #[test]
    fn early_shell_request_waits_for_usage_and_refusal_check(){
        for reason in ["tool_use","refusal","max_tokens","security","end_turn"]{
            let (mut c,sent)=session(vec![init(),start("m"),call("u",1),
                stream(json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":8}}))]);
            let out=c.read_step(Duration::from_secs(1),&mut |_|{});
            if reason=="tool_use" {
                let (parts,u,_)=out.unwrap();
                assert_eq!(parts[0]["id"],"u");assert_eq!(u["output_tokens"],8);
            }else{assert!(out.is_err());}
            assert!(sent.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn claude_idle_deadline_renews_and_timeout_names_provider(){
        struct Timed(Option<Instant>);
        impl Wire for Timed {
            fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()>{panic!()}
            fn recv(&mut self,d:Instant,_:&Stop)->Result<V>{
                if let Some(first)=self.0 {
                    assert!(d>first);
                    return Err(Fail::Timeout("Codex app-server deadline exceeded.".into()))
                }
                self.0=Some(d);
                std::thread::sleep(Duration::from_millis(3));
                Ok(init())
            }
        }
        let mut c=Session::new(Box::new(Timed(None)),Stop::new(),SID.into(),MODEL.into());
        let e=c.read_step(Duration::from_secs(1),&mut |_|{}).unwrap_err();
        assert!(matches!(e,Fail::Timeout(_)) && e.msg().contains("Claude Code") && !e.msg().contains("Codex"));
    }

    // Frame shapes recorded from the signed-in Claude Code 2.1.337 by checks/live-claude/shape_probe.py: types,
    // subtypes, field names and JSON kinds in the order they arrived. Every value below is synthetic.
    const UNKNOWN:&str="Unknown or unsafe Claude Code event. The native checkpoint was not saved.";
    const STAMP:&str="2026-12-20T00:00:00.000Z";
    const FRAME:&str="00000000-0000-4000-8000-000000000000";
    fn with(mut v:V,extra:V)->V { for (k,x) in extra.as_object().unwrap() {v[k.as_str()]=x.clone();} v }
    fn live(id:&str,e:V)->V { with(stream(e),json!({"uuid":FRAME,"api_message_id":id})) }
    fn requesting()->V { json!({"type":"system","subtype":"status","status":"requesting","session_id":SID,"uuid":FRAME,"written_at":STAMP}) }
    fn rpc(n:u64,m:V)->V { json!({"type":"control_request","flush":false,"request_id":format!("live{n}"),
        "request":{"subtype":"mcp_message","server_name":SERVER,"message":m}}) }
    fn opened(id:&str,usage:V)->V { with(live(id,json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant",
        "model":MODEL,"content":[],"stop_reason":null,"stop_sequence":null,"stop_details":null,"container":null,
        "context_management":null,"diagnostics":null,"input_transformations":[],"usage":usage}})),
        json!({"thinking_display":"fixture","ttft_ms":700})) }
    fn said(id:&str,block:V,usage:V,extra:V)->V { with(json!({"type":"assistant","session_id":SID,"parent_tool_use_id":null,
        "request_id":"req_fixture","uuid":FRAME,"timestamp":STAMP,"message":{"id":id,"type":"message","role":"assistant","model":MODEL,
        "content":[block],"stop_reason":null,"stop_sequence":null,"stop_details":null,"container":null,"context_management":null,
        "diagnostics":null,"input_transformations":[],"usage":usage}}),extra) }
    fn closed(id:&str,reason:&str,usage:V)->V { live(id,json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null,
        "stop_details":null,"container":null},"usage":usage,"context_management":{"applied_edits":[]}})) }
    fn handshake()->Vec<V> { vec![
        rpc(0,json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{}}})),
        json!({"type":"system","subtype":"ui_invalidate","event":"fixture","session_id":SID,"uuid":FRAME,"written_at":STAMP}),
        rpc(1,json!({"jsonrpc":"2.0","method":"notifications/initialized"})),
        rpc(2,json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})),
        with(init(),json!({"permissionMode":"dontAsk","apiKeySource":"none","cwd":"fixture","output_style":"default","agents":[],
            "skills":[],"plugins":[],"slash_commands":[],"capabilities":[],"sandbox_enabled":false,"uuid":FRAME,"written_at":STAMP})),
        requesting()] }
    fn live_turn()->Vec<V> {
        let first=json!({"input_tokens":3,"output_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":20});
        let second=json!({"input_tokens":4,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":33});
        let thinking=json!({"thinking_display":"fixture"});
        let shell=json!({"type":"tool_use","id":"toolu_live","name":TOOL,"input":{},"caller":{"type":"direct"}});
        let mut frames=handshake();
        frames.extend([opened("msg_1",first.clone()),
            with(live("msg_1",json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}})),thinking.clone()),
            json!({"type":"system","subtype":"thinking_tokens","estimated_tokens":12,"estimated_tokens_delta":12,"session_id":SID,"uuid":FRAME}),
            with(live("msg_1",json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private","estimated_tokens":12}})),thinking.clone()),
            with(live("msg_1",json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private","estimated_tokens":null}})),thinking.clone()),
            live("msg_1",json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture"}})),
            said("msg_1",json!({"type":"thinking","thinking":"private","signature":"fixture"}),first.clone(),
                json!({"thinking_display":"fixture","thinking_duration_ms":900})),
            live("msg_1",json!({"type":"content_block_stop","index":0})),
            live("msg_1",json!({"type":"content_block_start","index":1,"content_block":shell.clone()})),
            live("msg_1",json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}})),
            live("msg_1",json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{}"}})),
            said("msg_1",shell,first,json!({"tool_use_meta":[]})),
            live("msg_1",json!({"type":"content_block_stop","index":1})),
            rpc(3,json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"shell","arguments":{"script":"printf ok"},
                "_meta":{"claudecode/toolUseId":"toolu_live","progressToken":2}}})),
            closed("msg_1","tool_use",json!({"input_tokens":3,"output_tokens":40,"cache_creation_input_tokens":10,
                "cache_read_input_tokens":20,"output_tokens_details":{"thinking_tokens":12}})),
            live("msg_1",json!({"type":"message_stop"})),
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed"},"session_id":SID,"uuid":FRAME,"written_at":STAMP}),
            json!({"type":"user","session_id":SID,"parent_tool_use_id":null,"uuid":FRAME,"timestamp":STAMP,"tool_use_result":[],
                "tool_result_meta":[],"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_live","content":[]}]}}),
            requesting(),
            opened("msg_2",second.clone()),
            live("msg_2",json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
            live("msg_2",json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}})),
            said("msg_2",json!({"type":"text","text":"ok"}),second,json!({})),
            live("msg_2",json!({"type":"content_block_stop","index":0})),
            closed("msg_2","end_turn",json!({"input_tokens":4,"output_tokens":5,"cache_creation_input_tokens":0,
                "cache_read_input_tokens":33,"output_tokens_details":{"thinking_tokens":0}})),
            live("msg_2",json!({"type":"message_stop"})),
            json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[],"stop_reason":"end_turn",
                "terminal_reason":"completed","api_error_status":null,"safety_stops":0,"num_turns":2,"result":"ok","uuid":FRAME,
                "written_at":STAMP,"usage":{"input_tokens":7,"output_tokens":45,"cache_creation_input_tokens":10,"cache_read_input_tokens":53}})]);
        frames
    }
    #[test]
    fn live_21337_frames_stream_dispatch_one_shell_call_and_finish(){
        let (mut c,sent)=session(live_turn());
        let mut visible=String::new();
        let (parts,usage,why)=c.read_step(Duration::from_secs(1),&mut |s|visible.push_str(s)).unwrap();
        assert_eq!(why,"tool_use");assert_eq!(parts.len(),1);assert_eq!(parts[0]["id"],"toolu_live");
        assert_eq!(usage,json!({"input_tokens":3,"output_tokens":40,"cache_creation_input_tokens":10,"cache_read_input_tokens":20}));
        assert!(visible.is_empty());
        reply(&mut c,"toolu_live").unwrap();
        let (parts,usage,why)=c.read_step(Duration::from_secs(1),&mut |s|visible.push_str(s)).unwrap();
        assert_eq!(why,"end_turn");assert_eq!(parts,vec![crate::text("ok")]);assert_eq!(visible,"ok");
        assert_eq!(usage,json!({"input_tokens":4,"output_tokens":5,"cache_creation_input_tokens":0,"cache_read_input_tokens":33}));
        let sent=sent.lock().unwrap();
        assert_eq!(sent.len(),4);
        assert_eq!(sent[3]["response"]["request_id"],"live3");
        assert_eq!(sent[3]["response"]["response"]["mcp_response"]["result"]["content"][0]["text"],"ok");
    }
    /// test_regressions.py::test_both_adapters_report_unknown_events_the_same_way: Python leaves an unknown event out and goes on.
    /// Here it ends the step, for both clients. Its name is told and its contents are not.
    #[test]
    fn only_the_recorded_request_status_is_quiet(){
        let fails=|frames:Vec<V>|{
            let (mut c,sent)=session(frames);
            let e=c.read_step(Duration::from_secs(1),&mut |_|panic!()).unwrap_err();
            assert!(c.pending.is_none() && sent.lock().unwrap().iter().all(|x|x["response"]["response"]["mcp_response"]["result"]["content"].is_null()));
            e.msg()
        };
        let mut compacting=requesting();compacting["status"]=json!("compacting");
        let mut other=requesting();other["status"]=json!("private");
        for odd in [compacting,other,with(requesting(),json!({"advisor_in_play":true})),with(requesting(),json!({"permissionMode":"default"})),
            with(requesting(),json!({"compact_result":"private"}))] {
            let mut frames=handshake();frames.pop();frames.push(odd);
            let said=fails(frames);assert!(said.starts_with(UNKNOWN) && !said.contains("private"),"{said}");
        }
        // Before the CLI has reported its tools, and while a reply is still streaming, a new request is not expected.
        assert!(fails(vec![requesting()]).starts_with(UNKNOWN));
        let mut frames=handshake();frames.extend([opened("msg_1",json!({})),requesting()]);
        let said=fails(frames);assert!(said.starts_with(UNKNOWN) && !said.contains("private"),"{said}");
        let mut foreign=requesting();foreign["session_id"]=json!("foreign");
        let mut frames=handshake();frames.pop();frames.push(foreign);
        assert!(!fails(frames).contains("private"));
    }
    /// Python marks every failed result. The client keeps the two ends of a long one, so a long one is not marked here.
    #[test]
    fn a_long_result_of_a_failed_command_is_given_whole(){
        for (said,marked) in [("Exit 1\n".to_string(),true),("x".repeat(CUT),true),("x".repeat(CUT+1),false),("\u{1F600}".repeat(CUT/2+1),false)] {
            let (mut c,sent)=session(live_turn());
            c.read_step(Duration::from_secs(1),&mut |_|{}).unwrap();
            c.answer(vec![json!(said.clone())],true,Instant::now()+Duration::from_secs(1)).unwrap();
            let given=sent.lock().unwrap().last().unwrap()["response"]["response"]["mcp_response"]["result"].clone();
            assert_eq!(given,json!({"content":[{"type":"text","text":said}],"isError":marked}));
        }
    }
    /// Recorded from Claude Code 2.1.354 with a stand-in for the API. One says that a shell call still runs and names it as its
    /// parent, the other that a busy API is asked again and names the error. Nothing else may have such a field.
    #[test]
    fn a_call_that_runs_on_and_a_busy_api_do_not_end_the_turn(){
        let running=json!({"type":"tool_progress","tool_use_id":"toolu_live-heartbeat-0","tool_name":TOOL,"parent_tool_use_id":"toolu_live",
            "elapsed_time_seconds":30,"heartbeat":true,"session_id":SID,"uuid":FRAME,"written_at":STAMP});
        let again=json!({"type":"system","subtype":"api_retry","attempt":1,"max_retries":2,"retry_delay_ms":614,"error_status":529,
            "error":"overloaded","session_id":SID,"uuid":FRAME,"written_at":STAMP});
        let foreign=json!({"session_id":"foreign"});
        // Each comes where Claude Code writes it: behind the notice of a request, and before the echo of the call's result.
        for (first,then,good) in [(again.clone(),running.clone(),true),(with(again.clone(),foreign.clone()),running.clone(),false),
            (again.clone(),with(running.clone(),foreign),false),(with(again.clone(),json!({"parent_tool_use_id":"toolu_live"})),running.clone(),false),
            (with(requesting(),json!({"error":"overloaded"})),running.clone(),false),(again,with(running,json!({"error":"private"})),false)] {
            let mut frames=live_turn();
            for (kind,notice) in [("stream_event",first),("user",then)] {
                let at=frames.iter().position(|f|f["type"]==kind).unwrap();
                frames.insert(at,notice);
            }
            let (mut c,_)=session(frames);
            let ran=c.read_step(Duration::from_secs(1),&mut |_|{}).and_then(|_|{
                reply(&mut c,"toolu_live").unwrap();
                c.read_step(Duration::from_secs(1),&mut |_|{})
            });
            match ran {
                Ok((parts,_,why))=>assert!(good && parts==[crate::text("ok")] && why=="end_turn"),
                Err(e)=>assert!(!good && e.msg().starts_with("Claude Code returned ") && !e.msg().contains("private"),"{e}"),
            }
        }
    }
    #[test]
    fn live_stream_metadata_is_accepted_only_where_it_was_recorded(){
        let text=json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}});
        let delta=|d:V|live("msg_1",json!({"type":"content_block_delta","index":0,"delta":d}));
        let thought=json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}});
        let edited=|c:V|{let mut v=closed("msg_1","end_turn",json!({}));v["event"]["context_management"]=c;v};
        let mut renamed=opened("msg_1",json!({}));renamed["api_message_id"]=json!("msg_other");
        let mut unnamed=opened("msg_1",json!({}));unnamed["api_message_id"]=json!(7);
        let mut timed=opened("msg_1",json!({}));timed["ttft_ms"]=json!("private");
        let mut shown=opened("msg_1",json!({}));shown["thinking_display"]=json!({"private":1});
        for tail in [vec![renamed],vec![unnamed],vec![timed],vec![shown],
            vec![opened("msg_1",json!({})),live("msg_2",text.clone())],
            vec![opened("msg_1",json!({})),with(live("msg_1",text.clone()),json!({"ttft_ms":1}))],
            vec![opened("msg_1",json!({})),with(live("msg_1",text.clone()),json!({"thinking_display":"fixture"}))],
            vec![opened("msg_1",json!({})),with(live("msg_1",text.clone()),json!({"private":"private"}))],
            vec![opened("msg_1",json!({})),live("msg_1",text.clone()),
                with(delta(json!({"type":"text_delta","text":"private"})),json!({"thinking_display":"fixture"}))],
            vec![opened("msg_1",json!({})),live("msg_1",text.clone()),delta(json!({"type":"text_delta","text":"private","estimated_tokens":1}))],
            vec![opened("msg_1",json!({})),live("msg_1",thought.clone()),delta(json!({"type":"thinking_delta","thinking":"private","estimated_tokens":"private"}))],
            vec![opened("msg_1",json!({})),live("msg_1",thought.clone()),delta(json!({"type":"thinking_delta","thinking":"private","private":1}))],
            vec![opened("msg_1",json!({})),live("msg_1",thought),
                with(delta(json!({"type":"signature_delta","signature":"fixture"})),json!({"thinking_display":"fixture"}))],
            vec![opened("msg_1",json!({})),edited(json!({"applied_edits":[{"type":"clear_tool_uses_20250919"}]}))],
            vec![opened("msg_1",json!({})),edited(json!({"applied_edits":[],"private":1}))],
            vec![opened("msg_1",json!({})),edited(json!({}))],
            vec![opened("msg_1",json!({})),edited(json!([]))]] {
            let mut frames=handshake();frames.extend(tail);frames.push(call("bad",9));
            let (mut c,sent)=session(frames);
            let e=c.read_step(Duration::from_secs(1),&mut |_|panic!()).unwrap_err();
            assert!(!e.msg().contains("private") && !e.msg().starts_with(UNKNOWN),"{}",e.msg());
            assert!(c.pending.is_none());assert_eq!(sent.lock().unwrap().len(),3);
        }
    }

    #[test]
    fn post_tool_desktop_budgets_are_independent_of_guest_limits() {
        let tuning = crate::controls::Settings::new("fixture");
        for (prefs, initial, after) in [
            (json!({}), 300, 600),
            (json!({"claude_timeout":30,"shell_timeout":1}), 30, 600),
            (json!({"claude_timeout":120,"shell_timeout":3600}), 120, 600),
            (json!({"claude_timeout":900}), 900, 900),
            (json!({"claude_timeout":3600}), 3600, 3600),
        ] {
            let cfg = tuning.effective(&json!({"prefs":prefs}));
            let idle = response_idle(&cfg);
            assert_eq!((idle.as_secs(),post_tool_idle(idle).as_secs()), (initial,after));
        }
    }

    // Real waits, synthetic typed frames. Count time only after the successful write.
    struct Delayed {
        frames: VecDeque<V>,
        flushed: bool,
        trace: Arc<Mutex<Vec<String>>>,
    }
    impl Wire for Delayed {
        fn send(&mut self, v: V, _: Instant, _: &Stop) -> Result<()> {
            assert_eq!(v["response"]["response"]["mcp_response"]["result"]["content"][0]["text"], "ok");
            self.trace.lock().unwrap().push("flush".into());
            self.flushed = true;
            Ok(())
        }
        fn recv(&mut self, deadline: Instant, stop: &Stop) -> Result<V> {
            assert!(self.flushed);
            let left = deadline.saturating_duration_since(Instant::now());
            let delay = if self.frames.is_empty() { left } else { Duration::from_millis(50).min(left) };
            if stop.wait(delay) { return Err(Fail::Stopped); }
            if Instant::now() >= deadline { return Err(claude_io(Fail::Timeout(String::new()))); }
            Ok(self.frames.pop_front().unwrap())
        }
    }

    #[test]
    fn post_tool_activity_outlasts_three_idle_periods_then_silence_and_stop_are_bounded() {
        let short = Duration::from_millis(160);
        for outcome in ["reply","silence","stop","no-call"] {
            let (mut c,_) = session(vec![init(),call("u",1)]);
            c.read_step(short,&mut |_|panic!()).unwrap();
            if outcome=="no-call" {c.pending=None}
            let trace = Arc::new(Mutex::new(Vec::<String>::new()));
            let events = trace.clone();
            let status: crate::ledger::Emit = Arc::new(move |e| match e {
                crate::ledger::Ev::Status(t)=>events.lock().unwrap().push(t),
                _=>panic!("unexpected display event"),
            });
            let mut frames = VecDeque::from([requesting(),opened("m",json!({})),
                live("m",json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}))]);
            for _ in 0..8 {
                frames.push_back(live("m",json!({"type":"content_block_delta","index":0,
                    "delta":{"type":"thinking_delta","thinking":"private","estimated_tokens":1}})));
            }
            if outcome=="reply" {
                frames.extend([
                    live("m",json!({"type":"content_block_stop","index":0})),
                    live("m",json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})),
                    live("m",json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"done"}})),
                    live("m",json!({"type":"content_block_stop","index":1})),
                    said("m",crate::text("done"),json!({}),json!({})),
                    closed("m","end_turn",json!({})),
                    live("m",json!({"type":"message_stop"})),
                    json!({"type":"result","session_id":SID,"subtype":"success","is_error":false,"permission_denials":[]}),
                ]);
            }
            if outcome=="stop" {frames.clear()}
            c.io=Box::new(Delayed{frames,flushed:false,trace:trace.clone()});
            let idle=if outcome=="stop" {Duration::from_secs(600)} else {short};
            let start=Instant::now();
            if outcome=="stop" {
                let stop=c.stop.clone();
                std::thread::spawn(move || {std::thread::sleep(Duration::from_millis(80));stop.set()});
            }
            let out=c.after_tool(vec![json!("ok")],false,start+short,idle,&status,&mut |t|trace.lock().unwrap().push(t.into()));
            let elapsed=start.elapsed();
            let trace=trace.lock().unwrap();
            match outcome {
                "reply"=>{
                    assert_eq!(out.unwrap().0,vec![crate::text("done")]);
                    assert!(elapsed>short*3);
                    assert_eq!(*trace,["flush",POST_TOOL_WAIT,"Receiving reply…","done"]);
                }
                "silence"=>{
                    assert!(matches!(out,Err(Fail::Timeout(_))));
                    assert!(elapsed>=Duration::from_millis(550)+short);
                    assert_eq!(*trace,["flush",POST_TOOL_WAIT]);
                }
                "stop"=>{
                    assert_eq!(out.unwrap_err(),Fail::Stopped);
                    assert!(elapsed<Duration::from_secs(2));
                    assert_eq!(*trace,["flush",POST_TOOL_WAIT]);
                }
                _=>{assert!(out.is_err());assert!(trace.is_empty());}
            }
        }
    }

    /// test_claude.py::test_only_effort_is_taken_from_the_users_claude_code_settings, without the client: what is passed on.
    #[test]
    fn only_effort_defaults_are_read_from_the_owners_settings(){
        let kept=|raw:&str|effort_defaults(raw.as_bytes()).map(|s|serde_json::from_str::<V>(&s).unwrap());
        assert_eq!(kept(r#"{"language":"French","outputStyle":"x","effortLevel":"low","maxEffortLevel":"high","env":{"A":"b"},
            "modelSettings":{"claude-opus-5-5":{"effortLevel":"high"}},"permissions":{"additionalDirectories":["D:/x"]}}"#),
            Some(json!({"effortLevel":"low","maxEffortLevel":"high","modelSettings":{"claude-opus-5-5":{"effortLevel":"high"}}})));
        for none in [r#"{"language":"French"}"#,"{}","[]","not json","","\u{feff}{\"effortLevel\":\"low\"}"] {assert_eq!(kept(none),None,"{none}")}
    }

    // ---- native handoffs, the one-question handoff and missing history (test_claude.py) ----
    use crate::provider::{Backend,OPUS56};
    #[derive(Default)]
    struct Script { runs:VecDeque<Vec<V>>, spawned:Vec<V>, sent:Vec<Vec<V>>, asked:Vec<V>, said:VecDeque<String> }
    thread_local!{ static SCRIPT:std::cell::RefCell<Script>=Default::default(); }
    /// One scripted Claude Code process. A frame that names SID is given the session this process was started with. In a
    /// recorded run, {"note":"answered"} stands where the real client sent nothing more until a waiting call had its result.
    struct Played { index:usize, frames:VecDeque<V>, answers:usize }
    impl Wire for Played {
        /// A scripted process lives while it has something left to say, so a second turn's frames reach a held one.
        fn running(&mut self)->bool{!self.frames.is_empty()}
        fn send(&mut self,v:V,_:Instant,_:&Stop)->Result<()>{
            self.answers+=v["response"]["response"]["mcp_response"]["result"]["content"].is_array() as usize;
            SCRIPT.with(|s|s.borrow_mut().sent[self.index].push(v));Ok(())
        }
        fn recv(&mut self,_:Instant,stop:&Stop)->Result<V>{
            if stop.is_set() {return Err(Fail::Stopped)}
            if self.frames.front().is_some_and(|f|f["note"]=="answered") {
                if self.answers==0 {return Err(Fail::Timeout("the client waits for a result".into()))}
                self.answers-=1;self.frames.pop_front();
            }
            self.frames.pop_front().ok_or_else(||Fail::Error("fixture ended".into()))
        }
        fn drain(&mut self)->Vec<V>{
            let arrived=self.frames.iter().position(|f|f["note"]=="answered").unwrap_or(self.frames.len());
            self.frames.drain(..arrived).collect()
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn played(_:&Path,_:&Path,model:&str,system:&str,effort:&str,ttl:&str,cap:u64,sid:&str,resume:bool,fork:bool,_:&Stop)->Result<Box<dyn Wire>>{
        SCRIPT.with(|cell|{
            let mut s=cell.borrow_mut();
            let frames=s.runs.pop_front().ok_or_else(||Fail::Error("no scripted Claude Code run".into()))?;
            let frames=frames.into_iter().map(|mut f|{if f["session_id"]==SID {f["session_id"]=json!(sid)} f}).collect();
            let index=s.sent.len();
            s.sent.push(vec![]);
            s.spawned.push(json!({"model":model,"system":system,"effort":effort,"ttl":ttl,"cap":cap,"sid":sid,"resume":resume,"fork":fork}));
            Ok(Box::new(Played{index,frames,answers:0}) as Box<dyn Wire>)
        })
    }
    /// One scripted `claude -p`: the next scripted answer, as Claude Code prints it.
    #[allow(clippy::too_many_arguments)]
    fn asked(_:&Path,folder:&Path,model:&str,system:&str,ttl:&str,body:&str,helper:bool,limit:Duration,_:&Stop)->Result<(Vec<u8>,i32)>{
        assert!(folder.is_dir());
        SCRIPT.with(|cell|{
            let mut s=cell.borrow_mut();
            s.asked.push(json!({"model":model,"system":system,"ttl":ttl,"body":body,"helper":helper,"limit":limit.as_secs()}));
            let said=s.said.pop_front().expect("a scripted one-question answer");
            let out=[json!({"type":"assistant","message":{"role":"assistant","model":model,"content":[{"type":"text","text":said}]}}),
                json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","usage":{"input_tokens":30,"output_tokens":6}})];
            Ok((out.iter().map(|e|crate::dumps(e)+"\n").collect::<String>().into_bytes(),0))
        })
    }
    pub(super) fn script(runs:Vec<Vec<V>>,said:&[&str]) {
        SCRIPT.with(|s|*s.borrow_mut()=Script{runs:runs.into(),said:said.iter().map(|x|x.to_string()).collect(),..Default::default()})
    }
    pub(super) fn spawned()->Vec<V> { SCRIPT.with(|s|s.borrow().spawned.clone()) }
    fn asked_of()->Vec<V> { SCRIPT.with(|s|s.borrow().asked.clone()) }
    /// The words one process was given, as one string.
    pub(super) fn told(run:usize)->String {
        SCRIPT.with(|s|s.borrow().sent[run].iter().filter(|v|v["type"]=="user")
            .flat_map(|v|crate::arr(&v["message"]["content"]).iter().map(|b|crate::s(&b["text"]).to_string()).collect::<Vec<_>>()).collect())
    }
    /// The texts each waiting call of one process was answered with.
    fn given(run:usize)->Vec<Vec<String>> {
        SCRIPT.with(|s|s.borrow().sent[run].iter().filter_map(|v|v["response"]["response"]["mcp_response"]["result"]["content"].as_array())
            .map(|bs|bs.iter().map(|b|crate::s(&b["text"]).to_string()).collect()).collect())
    }
    pub(super) fn answered(model:&str,said:&str)->Vec<V> {
        vec![with(init(),json!({"model":model})),
            json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"msg_1","model":model,
                "content":[{"type":"text","text":said}],"usage":{"input_tokens":100,"output_tokens":8}}}),
            json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[],
                "usage":{"input_tokens":100,"output_tokens":8}})]
    }
    /// A failed result. With no session given it carries another one, as a run that opened nothing may.
    pub(super) fn failed(session:Option<&str>,how:V)->Vec<V> {
        vec![with(json!({"type":"result","is_error":true,"session_id":session.unwrap_or("00000000-0000-4000-8000-00000000dead")}),how)]
    }
    pub(super) fn claude_at(stop:Stop)->Claude {
        Claude{stop,exe:"fixture.exe".into(),chat:None,system:"system".into(),effort:String::new(),ttl:"1h".into(),cap:0,
            status:crate::ledger::quiet(),timeout:Duration::from_secs(7),partial:None,old:V::Null,next:None,held:None,
            noted:Default::default(),spawn:played,ask:asked,verify:|_,_,_|Ok(VERSION)}
    }
    pub(super) struct Dir(pub(super) PathBuf);
    impl Drop for Dir { fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.0); } }
    pub(super) fn dir(tag:&str)->Dir {
        let d=std::env::temp_dir().join(format!("bf-claude-{tag}-{}",crate::token_hex(9)));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    pub(super) fn heard()->(crate::ledger::Emit,Arc<Mutex<Vec<String>>>) {
        let log=Arc::new(Mutex::new(Vec::new()));
        let seen=log.clone();
        (Arc::new(move|e|match e {
            crate::ledger::Ev::Status(t)=>seen.lock().unwrap().push(format!("status: {t}")),
            crate::ledger::Ev::Notice(t)=>seen.lock().unwrap().push(format!("notice: {t}")),
            _=>{}
        }),log)
    }

    /// claude_cli.Conversation.listen: only a failed result whose words say so is missing history.
    #[test]
    fn only_a_failed_result_that_says_so_is_missing_history(){
        let r=|v:V|missing_session(&with(json!({"type":"result"}),v));
        assert!(r(json!({"is_error":true,"result":"No conversation found with session ID: x"})));
        assert!(r(json!({"subtype":"error_during_execution","errors":["Session not found"]})));
        assert!(r(json!({"subtype":"error_during_execution","is_error":false,"result":"","errors":["no conversation found"]})));
        assert!(!r(json!({"subtype":"success","is_error":false,"result":"No conversation found"})));
        assert!(!r(json!({"is_error":true,"result":"Usage limit reached"})));
        assert!(!r(json!({"is_error":true,"result":format!("{}no conversation found","x".repeat(1000))})));
        assert!(!missing_session(&json!({"type":"assistant","is_error":true,"result":"No conversation found"})));
    }

    /// native.prompt: plain owner text goes as it is. Anything else goes as REBUILD and the messages as compact JSON
    /// (separators ',' and ':'), with @ escaped. The sentence is Python's, word for word, as Codex sends it.
    #[test]
    fn history_that_is_not_plain_text_goes_as_compact_json_after_rebuild(){
        let rows=vec![crate::user("see @notes, then: go"),json!({"role":"assistant","content":[crate::text("ok")]}),crate::user("next")];
        let said=input(&rows).unwrap();
        let t=said["message"]["content"][0]["text"].as_str().unwrap().to_string();
        let body=t.strip_prefix("The conversation so far, as JSON. Continue it as the assistant.\n").unwrap_or_else(||panic!("{t}"));
        assert!(!body.contains('@') && body.contains("see \\u0040notes, then: go"),"{body}");
        let back:V=serde_json::from_str(body).unwrap();
        assert_eq!(back,json!(rows));
        assert!(!body.replace("see \\u0040notes, then: go","").contains(", ") && !body.contains("\": "),"{body}");
        assert_eq!(said["message"]["content"].as_array().unwrap().len(),1);
        assert_eq!(input(&[crate::user("one"),crate::user("two")]).unwrap()["message"]["content"][0]["text"],"one\n\ntwo");
        assert_eq!(input(&[crate::user("/clear")]).unwrap()["message"]["content"],json!([{"type":"text","text":"/"},{"type":"text","text":"clear"}]));
    }

    /// test_claude.py::test_absent_native_history, and native.Signed.turn's other outcomes: a conversation that was not
    /// resumed, a second miss, and a failure that is not about history.
    #[test]
    fn test_absent_native_history(){
        let d=dir("absent");
        let chat=d.0.join("chat.jsonl");
        script(vec![answered(MODEL,"VM_OK")],&[]);
        let mut c=claude_at(Stop::new());c.bind(Some(&chat));
        let first=vec![crate::user("old-history")];
        c.call(MODEL,&first,&mut|_|{},false).unwrap();
        let old=c.checkpoint().unwrap();
        let sid=old["id"].as_str().unwrap().to_string();
        let mut rows=first.clone();
        rows.extend([json!({"role":"assistant","content":[crate::text("VM_OK")]}),crate::user("rebuild")]);
        let gone=||failed(None,json!({"subtype":"error_during_execution","errors":[format!("No conversation found with session ID: {sid}")]}));
        // Claude Code no longer has it: the chat starts again, once, from the whole ledger.
        script(vec![gone(),answered(MODEL,"VM_OK")],&[]);
        let (sink,log)=heard();
        let mut c=claude_at(Stop::new());c.bind(Some(&chat));c.status_sink(sink);c.restore_cursor(old.clone());
        let (parts,_,why)=c.call(MODEL,&rows,&mut|_|{},false).unwrap();
        assert_eq!((parts,why.as_str()),(vec![crate::text("VM_OK")],"end_turn"));
        let runs=spawned();
        assert_eq!((runs[0]["resume"].clone(),runs[0]["sid"].as_str()),(json!(true),Some(sid.as_str())));
        assert_eq!(runs[1]["resume"],false);assert_ne!(runs[1]["sid"],old["id"]);
        assert_eq!(told(0),"rebuild");
        assert!(told(1).contains("old-history") && told(1).contains("rebuild"),"{}",told(1));
        assert_eq!(c.checkpoint().unwrap()["id"],runs[1]["sid"]);
        assert_eq!(*log.lock().unwrap(),["status: Resuming Claude Code",
            "notice: Native Claude Code history expired. Restoring from the FreeHand conversation.","status: Starting Claude Code"]);
        // Not resumed, or missing again on the second try: the conversation could not be opened.
        for (runs,resumed) in [(vec![gone()],false),(vec![gone(),failed(None,json!({"result":"Session not found."}))],true)] {
            script(runs.clone(),&[]);
            let mut c=claude_at(Stop::new());c.bind(Some(&chat));
            if resumed {c.restore_cursor(old.clone())}
            let e=c.call(MODEL,if resumed {&rows} else {&first},&mut|_|{},false).unwrap_err();
            assert_eq!(e.msg(),"Claude Code could not open this conversation.");
            assert_eq!(spawned().len(),runs.len());
            assert!(c.checkpoint().is_none() && c.held.is_none());
        }
        // Any other failure is not retried.
        script(vec![failed(Some(SID),json!({"subtype":"error_during_execution","errors":["Usage limit reached"]}))],&[]);
        let mut c=claude_at(Stop::new());c.bind(Some(&chat));c.restore_cursor(old);
        let e=c.call(MODEL,&rows,&mut|_|{},false).unwrap_err();
        assert_eq!(e.msg(),"Claude Code failed. Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history.");
        assert_eq!(spawned().len(),1);
    }

    /// claude_cli.Conversation.listen (claude_cli.py:463-464, 504-513): a result that ends the turn without an answer is
    /// told in Python's words and order. A failure is named first, whatever session it carries; then a missing answer or
    /// another session ID; then a reply cut by a limit. In the stream, a limit stops the reply as soon as it is announced.
    /// Only this build's stricter checks keep their own words, and a whole answer is still accepted.
    #[test]
    fn a_result_without_an_answer_says_what_python_says(){
        const FAILED:&str="Claude Code failed. Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history.";
        const EMPTY:&str="Claude Code returned no answer or a different session ID. No command ran.";
        const LIMIT:&str="Claude Code reached a limit. Incomplete response discarded. No command ran.";
        const OTHER:&str="00000000-0000-4000-8000-00000000dead";
        let text=json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"msg_1","model":MODEL,
            "content":[{"type":"text","text":"partial"}],"usage":{"input_tokens":1,"output_tokens":1}}});
        let done=|extra:V|with(json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[]}),extra);
        let said=|frames:Vec<V>|{let (mut c,_)=session(frames);c.listen(Instant::now()+Duration::from_secs(1)).unwrap_err().msg().to_string()};
        for how in [json!({"is_error":true}),json!({"subtype":"error_during_execution"}),json!({"subtype":"error_max_turns","is_error":false}),
            json!({"subtype":null}),json!({"is_error":true,"session_id":OTHER}),json!({"is_error":true,"stop_reason":"max_tokens"}),
            json!({"is_error":true,"error":"rate_limit"}),json!({"is_error":true,"errors":["Usage limit reached"]})] {
            assert_eq!(said(vec![init(),text.clone(),done(how.clone())]),FAILED,"{how}");
            assert_eq!(said(vec![init(),done(how.clone())]),FAILED,"{how}");
        }
        assert_eq!(said(vec![init(),done(json!({}))]),EMPTY);
        for other in [json!(OTHER),V::Null] {
            assert_eq!(said(vec![init(),text.clone(),done(json!({"session_id":other}))]),EMPTY);
        }
        assert_eq!(said(vec![init(),done(json!({"stop_reason":"max_tokens"}))]),EMPTY);
        for cut in ["max_tokens","model_context_window_exceeded"] {
            assert_eq!(said(vec![init(),text.clone(),done(json!({"stop_reason":cut}))]),LIMIT);
            assert_eq!(said(vec![init(),start("msg_2"),closed("msg_2",cut,json!({"output_tokens":1}))]),
                "Claude Code reached a limit. Incomplete response discarded.");
        }
        assert_eq!(said(vec![init(),text.clone(),done(json!({"stop_reason":"refusal"}))]),"Claude Code returned an unsafe or incomplete response.");
        let (mut c,_)=session(vec![init(),text.clone(),done(json!({}))]);
        let (parts,_,why)=c.listen(Instant::now()+Duration::from_secs(1)).unwrap();
        assert_eq!((parts,why.as_str()),(vec![json!({"type":"text","text":"partial"})],"end_turn"));
    }

    /// An exhausted stream may deliver its exact cumulative meter with the rejected limit delta.
    /// Record that meter once, as partial, without saving the draft, cursor or issuing a shell call.
    #[test]
    fn terminal_limit_usage_survives_rejection(){
        for cut in ["max_tokens","model_context_window_exceeded"] {
            for duplicate in [false,true] {
                let d=dir("limit-usage");
                let path=d.0.join("chat.jsonl");
                let sess:crate::ledger::Shared=Arc::new(Mutex::new(crate::ledger::Session::open(&path,crate::ledger::quiet()).unwrap()));
                let terminal=stream(json!({"type":"message_delta","delta":{"stop_reason":cut,"stop_sequence":null},
                    "usage":{"input_tokens":100,"output_tokens":16000,"cache_creation_input_tokens":12425,"cache_read_input_tokens":784}}));
                let mut frames=vec![init(),start("limit-meter"),
                    stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
                    stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"uncommitted draft"}})),
                    stream(json!({"type":"content_block_stop","index":0})),terminal.clone()];
                if duplicate {frames.push(terminal);}
                frames.push(stream(json!({"type":"message_stop"})));
                script(vec![frames],&[]);
                let stop=Stop::new();
                let mut client=Backend::around("Claude Code",MODEL,&json!({}),stop.clone(),Box::new(claude_at(stop)));
                let e=crate::turn::run(&sess,&mut client,crate::turn::Run{model:MODEL.into(),prompt:"test limit".into(),
                    steps:3,wait:60,mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
                    execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("no command runs")}),actions:vec![]}).unwrap_err();
                assert_eq!(e.msg(),"Claude Code reached a limit. Incomplete response discarded.");
                let s=sess.lock().unwrap();
                let usage:Vec<_>=s.events.iter().filter(|e|e["kind"]=="usage").collect();
                assert_eq!(usage.len(),1);
                assert_eq!(usage[0]["partial"],true);
                assert_eq!(usage[0]["value"]["input_tokens"],100);
                assert_eq!(usage[0]["value"]["output_tokens"],16000);
                assert_eq!(usage[0]["value"]["cache_creation_input_tokens"],12425);
                assert_eq!(usage[0]["value"]["cache_read_input_tokens"],784);
                assert_eq!(s.output_tokens,16000);
                assert!(s.partial_usage && s.claude_cursor.is_null());
                assert!(crate::turn::Client::checkpoint(&client).is_none());
                assert_eq!(s.messages.len(),1);
                assert_eq!(s.messages[0]["role"],"user");
                assert_eq!(spawned().len(),1);
                let stored=std::fs::read_to_string(&path).unwrap();
                assert!(!stored.contains("uncommitted draft"));
            }
        }
    }

    #[test]
    fn extended_terminal_usage_is_partial_once_and_never_committed(){
        for kind in ["refusal","max_tokens","model_context_window_exceeded"] {
            for duplicate in [false,true] {
                let d=dir("v2-meter");
                let path=d.0.join("chat.jsonl");
                let sess:crate::ledger::Shared=Arc::new(Mutex::new(crate::ledger::Session::open(&path,crate::ledger::quiet()).unwrap()));
                let total=json!({"input_tokens":100,"output_tokens":16000,"cache_creation_input_tokens":12425,"cache_read_input_tokens":784});
                let mut frames=if kind=="refusal" {
                    vec![init(),start("v2"),stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
                        stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"uncommitted draft"}})),
                        stream(json!({"type":"content_block_stop","index":0})),
                        stream(json!({"type":"message_delta","delta":{"stop_reason":kind,"stop_sequence":null},"usage":total}))]
                } else {
                    vec![init(),json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"v2","model":MODEL,
                        "content":[{"type":"text","text":"uncommitted draft"}],"usage":{"input_tokens":100,"output_tokens":1}}}),
                        json!({"type":"result","subtype":"success","is_error":false,"session_id":SID,"permission_denials":[],"stop_reason":kind,"usage":total})]
                };
                if duplicate {frames.push(frames.last().unwrap().clone());}
                script(vec![frames],&[]);
                let stop=Stop::new();
                let mut client=Backend::around("Claude Code",MODEL,&json!({}),stop.clone(),Box::new(claude_at(stop)));
                let e=crate::turn::run(&sess,&mut client,crate::turn::Run{model:MODEL.into(),prompt:"test limit".into(),
                    steps:3,wait:60,mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
                    execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("no command runs")}),actions:vec![]}).unwrap_err();
                let wanted=if kind=="refusal" {"Claude Code returned an incomplete, rewritten or refused response."}
                    else {"Claude Code reached a limit. Incomplete response discarded. No command ran."};
                assert_eq!(e.msg(),wanted);
                let s=sess.lock().unwrap();
                let usage:Vec<_>=s.events.iter().filter(|e|e["kind"]=="usage").collect();
                assert_eq!(usage.len(),1);
                assert_eq!(usage[0]["partial"],true);
                for k in U {assert_eq!(usage[0]["value"][k],total[k]);}
                assert_eq!(s.output_tokens,16000);
                assert!(s.partial_usage && s.claude_cursor.is_null());
                assert!(crate::turn::Client::checkpoint(&client).is_none());
                assert_eq!(s.messages.len(),1);
                assert_eq!(s.messages[0]["role"],"user");
                assert_eq!(spawned().len(),1);
                assert!(!std::fs::read_to_string(&path).unwrap().contains("uncommitted draft"));
            }
        }
    }

    /// test_claude.py::test_native_compaction and the handoff in test_window: a chat whose model writes its own handoff
    /// and has a saved conversation has that conversation write it, given only the instruction. A small model's handoff is
    /// Sonnet's, asked once with the transcript. handoff_writer self keeps it with the small model's own conversation.
    #[test]
    fn test_native_compaction(){
        use crate::provider::{SONNET,NATIVE_HANDOFF};
        let d=dir("compact");
        let sess:crate::ledger::Shared=Arc::new(Mutex::new(crate::ledger::Session::open(&d.0.join("chat.jsonl"),crate::ledger::quiet()).unwrap()));
        let backend=|model:&str,cfg:V|{let stop=Stop::new();Backend::around("Claude Code",model,&cfg,stop.clone(),Box::new(claude_at(stop)))};
        let run=|client:&mut Backend,model:&str,prompt:&str|crate::turn::run(&sess,client,crate::turn::Run{model:model.into(),prompt:prompt.into(),
            steps:3,wait:60,mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
            execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("no command runs")}),actions:vec![]});
        let last=|kind:&str|sess.lock().unwrap().events.iter().rev().find(|e|e["kind"]==kind).cloned().unwrap();
        let haiku=crate::provider::MODELS[1].1;
        script(vec![answered(SONNET,"VM_OK"),answered(SONNET,"short memo"),answered(SONNET,"VM_OK")],&[]);
        let mut client=backend(SONNET,json!({}));
        run(&mut client,SONNET,"context-before-handoff").unwrap();
        let old=sess.lock().unwrap().claude_cursor["id"].clone();
        assert!(old.is_string());
        crate::turn::compact(&sess,&mut client,SONNET,"context limit",false,false).unwrap();
        // Only the instruction went in, to the conversation that already holds the chat: no transcript and no one-shot.
        assert_eq!((spawned()[1]["resume"].clone(),spawned()[1]["sid"].clone()),(json!(true),old.clone()));
        assert_eq!(told(1),format!("{}{NATIVE_HANDOFF}",crate::prompt::HANDOFF));
        assert!(asked_of().is_empty());
        assert_eq!(sess.lock().unwrap().memory,"short memo");
        assert!(sess.lock().unwrap().claude_cursor.is_null() && crate::turn::Client::checkpoint(&client).is_none());
        assert_eq!((last("usage")["model"].as_str(),last("usage").get("helper")),(Some(SONNET),None));
        assert_eq!(last("memory")["source"],SONNET);
        run(&mut client,SONNET,"continue").unwrap();
        assert_eq!(spawned()[2]["resume"],false);assert_ne!(spawned()[2]["sid"],old);
        // The brief keeps the newest two owner messages verbatim; older context is the memo's job.
        assert!(told(2).contains("short memo"));
        assert_eq!(told(2).matches("context-before-handoff").count(),1);
        // A small model on Claude Code: Sonnet writes its handoff from the transcript, in one `claude -p` with no cap.
        script(vec![answered(haiku,"VM_OK")],&["haiku memo"]);
        let mut small=backend(haiku,json!({}));
        run(&mut small,haiku,"haiku-turn").unwrap();
        crate::turn::compact(&sess,&mut small,haiku,"Summarize now",false,false).unwrap();
        assert_eq!(spawned().len(),1);
        let q=&asked_of()[0];
        assert_eq!((q["model"].as_str(),q["helper"].clone(),q["limit"].clone(),q["ttl"].as_str()),(Some(SONNET),json!(false),json!(7),Some("1h")));
        assert_eq!(q["system"],format!("{WORKSPACE}{CLIENT_NOTE} {ONCE}"));
        let body:V=serde_json::from_str(q["body"].as_str().unwrap().trim()).unwrap();
        let asked_text=body["message"]["content"][0]["text"].as_str().unwrap();
        assert!(asked_text.contains("haiku-turn") && asked_text.contains("<transcript>"));
        assert_eq!(sess.lock().unwrap().memory,"haiku memo");
        assert_eq!(last("memory")["source"],SONNET);
        // handoff_writer self: the small model's own conversation writes it.
        script(vec![answered(haiku,"VM_OK"),answered(haiku,"own memo")],&[]);
        let mut own=backend(haiku,json!({"prefs":{"handoff_writer":"self"}}));
        run(&mut own,haiku,"haiku-again").unwrap();
        crate::turn::compact(&sess,&mut own,haiku,"Summarize now",false,false).unwrap();
        assert_eq!((spawned()[1]["resume"].clone(),spawned()[1]["sid"].clone()),(json!(true),spawned()[0]["sid"].clone()));
        assert_eq!(sess.lock().unwrap().memory,"own memo");
        assert!(asked_of().is_empty());
    }

    /// native.Signed.handoff: a conversation that calls the tool instead of writing the handoff has not finished it. No
    /// command runs, the context stays, and nothing is left to resume: the next turn starts again from the ledger.
    #[test]
    fn a_handoff_that_calls_the_tool_is_not_finished(){
        use crate::provider::SONNET;
        let d=dir("unfinished");
        let sess:crate::ledger::Shared=Arc::new(Mutex::new(crate::ledger::Session::open(&d.0.join("chat.jsonl"),crate::ledger::quiet()).unwrap()));
        let stop=Stop::new();
        let mut client=Backend::around("Claude Code",SONNET,&json!({}),stop.clone(),Box::new(claude_at(stop)));
        let run=|client:&mut Backend,prompt:&str|crate::turn::run(&sess,client,crate::turn::Run{model:SONNET.into(),prompt:prompt.into(),
            steps:3,wait:60,mode:"normal".into(),session_compact:true,scheduled:None,mark:V::Null,
            execute:Box::new(|_:&str,_:u64,_:&Stop|->Result<(String,i32)>{panic!("no command runs")}),actions:vec![]});
        script(vec![answered(SONNET,"VM_OK"),vec![with(init(),json!({"model":SONNET})),call("u1",1)]],&[]);
        run(&mut client,"context-before-handoff").unwrap();
        let e=crate::turn::compact(&sess,&mut client,SONNET,"Summarize now",false,false).unwrap_err();
        assert_eq!(e.msg(),"Claude Code did not finish the handoff. Previous context preserved.");
        assert!(SCRIPT.with(|s|s.borrow().sent[1].iter().all(|v|v["type"]=="user")));
        {
            let s=sess.lock().unwrap();
            assert!(s.memory.is_empty() && s.claude_cursor.is_null() && s.messages.len()==2);
        }
        script(vec![answered(SONNET,"VM_OK")],&[]);
        run(&mut client,"next").unwrap();
        assert_eq!(spawned()[0]["resume"],false);
        assert!(told(0).contains("context-before-handoff"));
    }

    /// claude_cli shape(): effort, cache time and reply cap reach a resumed conversation without starting a new one; another
    /// system prompt is another conversation. A one-question handoff does not touch the conversation (native.Signed.call):
    /// if nothing came of it, the waiting process gets its result, and if it replaced the ledger, there is no cursor left.
    #[test]
    fn shape_changes_resume_and_a_one_question_handoff_leaves_a_waiting_call(){
        let d=dir("shape");
        let chat=d.0.join("chat.jsonl");
        script(vec![answered(MODEL,"VM_OK"),answered(MODEL,"again"),answered(MODEL,"other")],&[]);
        let mut c=claude_at(Stop::new());c.bind(Some(&chat));
        let mut rows=vec![crate::user("first")];
        c.call(MODEL,&rows,&mut|_|{},false).unwrap();
        let cur=c.checkpoint().unwrap();
        rows.extend([json!({"role":"assistant","content":[crate::text("VM_OK")]}),crate::user("second")]);
        c.effort("high".into());c.reply_max(4096);c.ttl="5m".into();c.restore_cursor(cur.clone());
        c.call(MODEL,&rows,&mut|_|{},false).unwrap();
        let r=&spawned()[1];
        assert_eq!((r["resume"].clone(),r["sid"].clone(),r["effort"].clone(),r["cap"].clone(),r["ttl"].clone()),
            (json!(true),cur["id"].clone(),json!("high"),json!(4096),json!("5m")));
        assert_eq!(told(1),"second");
        let next=c.checkpoint().unwrap();
        rows.extend([json!({"role":"assistant","content":[crate::text("again")]}),crate::user("third")]);
        c.set_system("changed".into());c.restore_cursor(next);
        c.call(MODEL,&rows,&mut|_|{},false).unwrap();
        assert_eq!(spawned()[2]["resume"],false);
        // A shell call is waiting when the chat is handed off in one question.
        for replaced in [false,true] {
            let mut first=vec![init(),call("u1",1)];first.extend(answered(MODEL,"same").split_off(1));
            script(vec![first,answered(MODEL,"fresh")],&["memo"]);
            let mut c=claude_at(Stop::new());c.bind(Some(&chat));
            let mut rows=vec![crate::user("work")];
            let (parts,_,why)=c.call(MODEL,&rows,&mut|_|{},false).unwrap();
            assert_eq!(why,"tool_use");
            let cur=c.checkpoint().unwrap();
            assert_eq!(cur["pending"],"u1");
            rows.push(json!({"role":"assistant","content":parts}));
            rows.push(committed("u1")[1].clone());
            let memo=c.call(MODEL,&[crate::user("Write it.\n<transcript>\n[]\n</transcript>\nWrite it.")],&mut|_|{},true).unwrap();
            assert_eq!(memo,(vec![crate::text("memo")],json!({"input_tokens":30,"output_tokens":6,"cache_creation_input_tokens":0,
                "cache_read_input_tokens":0}),"end_turn".to_string()));
            let said=if replaced {
                c.restore_cursor(V::Null);
                c.call(MODEL,&[crate::user("brief"),crate::user("go on")],&mut|_|{},false).unwrap().0
            } else {
                c.restore_cursor(cur);
                c.call(MODEL,&rows,&mut|_|{},false).unwrap().0
            };
            assert_eq!((said,spawned().len()),if replaced {(vec![crate::text("fresh")],2)} else {(vec![crate::text("same")],1)});
        }
        // Only Claude models, and the summary is no exception.
        assert!(claude_at(Stop::new()).call("gpt-test",&[crate::user("x")],&mut|_|{},true).is_err());
        assert_eq!(asked_of().len(),1);
    }

    /// One recorded-shape owner turn with a shell call, as a process that already ran a turn sends it: the session is
    /// announced again, but the MCP handshake is not repeated.
    fn later_turn(n:u64)->Vec<V> {
        let (a,b,tool)=(format!("msg_{n}a"),format!("msg_{n}b"),format!("toolu_{n}"));
        let used=json!({"input_tokens":3,"output_tokens":1});
        vec![with(init(),json!({"permissionMode":"dontAsk","apiKeySource":"none","cwd":"fixture","agents":[],"skills":[],"plugins":[],
                "slash_commands":[],"uuid":FRAME,"written_at":STAMP})),
            requesting(),opened(&a,used.clone()),
            live(&a,json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":tool,"name":TOOL,"input":{}}})),
            live(&a,json!({"type":"content_block_stop","index":0})),
            rpc(100+n,json!({"jsonrpc":"2.0","id":100+n,"method":"tools/call","params":{"name":"shell","arguments":{"script":"printf ok"},
                "_meta":{"claudecode/toolUseId":tool}}})),
            closed(&a,"tool_use",json!({"input_tokens":3,"output_tokens":9})),live(&a,json!({"type":"message_stop"})),
            json!({"type":"user","session_id":SID,"parent_tool_use_id":null,"uuid":FRAME,"timestamp":STAMP,
                "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tool,"content":[]}]}}),
            requesting(),opened(&b,used.clone()),
            live(&b,json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
            live(&b,json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}})),
            said(&b,json!({"type":"text","text":"done"}),used,json!({})),
            live(&b,json!({"type":"content_block_stop","index":0})),
            closed(&b,"end_turn",json!({"input_tokens":3,"output_tokens":5})),live(&b,json!({"type":"message_stop"})),
            json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[],"stop_reason":"end_turn",
                "result":"done","uuid":FRAME,"written_at":STAMP,"usage":{"input_tokens":6,"output_tokens":14}})]
    }
    /// The signed-in failure of build 8090dd2a: the second owner turn on a held process, with its own shell call. The
    /// process is the same one, and the checkpoint it leaves resumes the conversation in a new process.
    #[test]
    fn a_held_process_announces_itself_again_and_runs_a_second_shell_turn(){
        let d=dir("second");
        let chat=d.0.join("chat.jsonl");
        let mut frames=later_turn(1);frames.extend(later_turn(2));
        script(vec![frames,later_turn(3)],&[]);
        let mut c=claude_at(Stop::new());c.bind(Some(&chat));
        let mut rows:Vec<V>=vec![];
        let mut ids=vec![];
        for n in 1..=3u64 {
            if n==3 {
                // Cold: Baryframe was closed and opened again, with only the saved cursor.
                let cur=c.checkpoint().unwrap();
                c=claude_at(Stop::new());c.bind(Some(&chat));c.restore_cursor(cur);
            } else if n==2 {
                let cur=c.checkpoint().unwrap();
                let held=c.take_claude().expect("the first turn holds its process");
                c=claude_at(Stop::new());c.bind(Some(&chat));c.restore_cursor(cur);c.accept_claude(held);
            }
            rows.push(crate::user(&format!("owner {n}")));
            let (parts,_,why)=c.call(MODEL,&rows,&mut|_|{},false).unwrap();
            assert_eq!((why.as_str(),parts[0]["id"].as_str()),("tool_use",Some(format!("toolu_{n}").as_str())));
            rows.push(json!({"role":"assistant","content":parts}));
            rows.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":format!("toolu_{n}"),"content":"ok","is_error":false}]}));
            c.restore_cursor(c.checkpoint().unwrap());
            let mut seen=String::new();
            let (parts,_,why)=c.call(MODEL,&rows,&mut|s|seen.push_str(s),false).unwrap();
            assert_eq!((why.as_str(),seen.as_str()),("end_turn","done"));
            rows.push(json!({"role":"assistant","content":parts}));
            ids.push(c.checkpoint().unwrap()["id"].clone());
        }
        let runs=spawned();
        assert_eq!(runs.len(),2,"the second turn must reuse the held process");
        assert!(ids.iter().all(|id|id==&runs[0]["sid"]));
        assert_eq!((runs[0]["resume"].clone(),runs[1]["resume"].clone(),runs[1]["sid"].clone()),(json!(false),json!(true),runs[0]["sid"].clone()));
        assert_eq!(told(0),"owner 1owner 2");assert_eq!(told(1),"owner 3");
    }
    /// test_model_discovery.py::test_subscription_uses_exact_resolved_id_and_effort, and what is refused as a list.
    #[test]
    fn the_subscription_list_uses_exact_resolved_ids_and_is_never_a_conversation(){
        let reply=|id:&str,models:V|json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"models":models}}});
        let menu=json!([{"value":"opus","resolvedModel":"claude-opus-5-6","supportedEffortLevels":["high","xhigh","unknown"]},
            {"value":"unresolved"},{"value":"fake","resolvedModel":"not-a-claude-model"},7]);
        let raw=|vs:&[V]|vs.iter().map(|v|crate::dumps(v)+"\r\n").collect::<String>().into_bytes();
        let good=reply(CATALOG_REQUEST,menu);
        let rows=catalog_reply(&raw(&[json!({"type":"system","subtype":"status"}),good.clone()]),0).unwrap();
        assert_eq!(V::Object(rows.clone()),json!({"claude-opus-5-6":{"efforts":["high","xhigh"]}}));
        let options=crate::provider::options(&json!({"catalog":{"Claude Code":rows}}),false);
        assert_eq!(options.iter().filter(|o|o.1.1=="claude-opus-5-6").map(|o|(o.0.as_str(),o.1.0.as_str())).collect::<Vec<_>>(),
            [("Opus 5.6 (Claude Code)","Claude Code")]);
        assert!(catalog_reply(&raw(&[good.clone()]),1).is_err());
        assert!(catalog_reply(&raw(&[reply("other",json!([]))]),0).is_err());
        assert!(catalog_reply(b"not json\n",0).is_err());
        for kind in ["user","assistant","control_request"] {
            assert!(catalog_reply(&raw(&[good.clone(),json!({"type":kind})]),0).is_err());
        }
    }
    /// Accepting the later announcement must not accept a different one, or one where none is due.
    #[test]
    fn a_later_announcement_passes_the_same_checks_as_the_first(){
        let run=|second:Vec<V>|{
            let mut frames=later_turn(1);frames.extend(second);
            let (mut c,sent)=session(frames);
            c.listen(Instant::now()+Duration::from_secs(1)).unwrap();
            reply(&mut c,"toolu_1").unwrap();
            assert_eq!(c.listen(Instant::now()+Duration::from_secs(1)).unwrap().2,"end_turn");
            // What Claude::step does before it sends the next owner prompt to a held process.
            c.counted.clear();c.spent=[0;4];c.awaiting_init=true;
            let before=sent.lock().unwrap().len();
            let out=c.listen(Instant::now()+Duration::from_secs(1));
            assert_eq!(sent.lock().unwrap().len(),before);
            (out,c.pending.is_some())
        };
        assert_eq!(run(later_turn(2)).0.unwrap().2,"tool_use");
        let changed=|k:&str,x:V|{let mut t=later_turn(2);t[0][k]=x;t};
        let mut twice=later_turn(2);twice.insert(1,twice[0].clone());
        let mut late=later_turn(2);let first=late.remove(0);late.insert(2,first);
        for bad in [changed("tools",json!([TOOL,"Bash"])),changed("tools",json!([])),changed("mcp_servers",json!([])),
            changed("mcp_servers",json!([{"name":SERVER,"status":"connected"},{"name":"other","status":"connected"}])),
            changed("claude_code_version",json!("9.9.9")),changed("model",json!("claude-other")),changed("session_id",json!("foreign")),
            twice,late] {
            let (out,pending)=run(bad);
            assert!(out.is_err() && !pending);
        }
        // Without the prompt that asks for it, an announcement between turns is refused.
        let (mut c,_)=session(vec![init(),init()]);
        assert!(c.listen(Instant::now()+Duration::from_secs(1)).unwrap_err().msg().contains("unexpected session"));
        // An event nobody knows is still refused, and identified by fingerprint only.
        let (mut c,_)=session(vec![init(),json!({"type":"system","subtype":"private","session_id":SID,"note":"private"})]);
        let e=c.listen(Instant::now()+Duration::from_secs(1)).unwrap_err().msg();
        assert!(e.starts_with(UNKNOWN) && !e.contains("private") && e.contains(&crate::guest::sha256_hex(b"private")[..12]),"{e}");
    }

    // ---- one owner turn through turn::run, with scripted Claude Code processes ----
    /// A process that announces itself and calls the shell once, and that has something left to say, so it is still running.
    fn calls(model:&str,id:&str,args:V)->Vec<V> {
        let mut ask=call(id,1);
        ask["request"]["message"]["params"]["arguments"]=args;
        vec![with(init(),json!({"model":model})),ask,json!({"type":"keep_alive"})]
    }
    use crate::codex_native::tests::Desk;
    pub(super) fn client(model:&str,cfg:V)->Backend {
        let stop=Stop::new();
        Backend::around("Claude Code",model,&cfg,stop.clone(),Box::new(claude_at(stop)))
    }
    pub(super) const MEMO:&str="Goal, decisions, verified state, files and the next action are all written down here.";
    /// session.py:458-470: a handoff sent in a shell call replaces the ledger. The conversation that sent it ends, and the
    /// next step opens a new one that is given the handoff, the owner's request and the result of that call.
    #[test]
    fn a_handoff_in_a_shell_call_opens_a_new_conversation(){
        let k=Desk::new("claude-memory");
        script(vec![calls(MODEL,"u1",json!({"script":"printf one","memory":MEMO})),answered(MODEL,"finished")],&[]);
        k.turn(&mut client(MODEL,json!({})),MODEL,"the owner's request",5,&|_|Ok(("one".into(),0))).unwrap();
        assert_eq!(*k.ran.lock().unwrap(),["printf one"]);
        assert_eq!(k.sess.lock().unwrap().memory,MEMO);
        let runs=spawned();
        assert_eq!(runs.len(),2);
        assert_eq!(runs[1]["resume"],false);assert_ne!(runs[1]["sid"],runs[0]["sid"]);
        assert!([MEMO,"the owner's request","Exit 0"].iter().all(|x|told(1).contains(x)),"{}",told(1));
        assert_eq!(k.cursor()["id"],runs[1]["sid"]);
    }

    // ---- the process that waits for a shell result (native.Signed.turn, native.waiting) ----
    const PAUSED:&str="Paused at 1 steps. Send “continue” to resume.";
    /// One process that calls the shell once and, when it has its result, finishes with these words.
    pub(super) fn call_then(model:&str,args:V,words:&str)->Vec<V> {
        let mut run=calls(model,"u1",args);
        run.extend(answered(model,words).split_off(1));
        run
    }
    /// A turn that ends while the result is still owed leaves the process waiting, whatever ended it: the step limit, or a
    /// command the host gave up on. The owner's next words go in with that result, and nothing starts again.
    #[test]
    fn an_owed_result_goes_to_the_same_process_with_the_owners_next_words(){
        for deadline in [false,true] {
            let k=Desk::new("claude-owed");
            script(vec![call_then(MODEL,json!({"script":"printf one"}),"finished")],&[]);
            let mut first=client(MODEL,json!({}));
            let e=k.turn(&mut first,MODEL,"work",if deadline {5} else {1},&|_|
                if deadline {Err(Fail::Timeout("Shell deadline exceeded.".into()))} else {Ok(("one".into(),0))}).unwrap_err();
            assert_eq!(e.msg(),if deadline {"Shell deadline exceeded."} else {PAUSED});
            assert_eq!(k.cursor()["pending"],"u1");
            let mut next=k.next(first,client(MODEL,json!({})));
            k.turn(&mut next,MODEL,"continue",5,&|_|panic!("no command runs twice")).unwrap();
            let owed=if deadline {"[Host deadline exceeded. Action started; side effects unconfirmed. Do not blindly replay; verify state first.]"}
                else {"Exit 0\none\n[Step limit reached.]"};
            assert_eq!(given(0),[[owed,"continue"]]);
            let bad=SCRIPT.with(|s|s.borrow().sent[0].iter().rev().find_map(|v|v["response"]["response"]["mcp_response"]["result"].get("isError").cloned()));
            assert_eq!(bad,Some(json!(deadline)));
            assert_eq!((spawned().len(),told(0).as_str()),(1,"work"));
            assert_eq!((k.cursor().get("pending").cloned(),k.cursor()["id"].clone()),(None,spawned()[0]["sid"].clone()));
        }
    }
    /// Stop ends the process that waits, and other settings make it the wrong one. Either way the chat starts again from the
    /// ledger, where the interruption or the result is written down, and no result is given to a call that was never made.
    #[test]
    fn a_waiting_process_that_is_gone_or_was_started_otherwise_is_not_answered(){
        for stopped in [true,false] {
            let k=Desk::new("claude-gone");
            script(vec![call_then(MODEL,json!({"script":"make all"}),"unused"),answered(MODEL,"finished")],&[]);
            let mut first=client(MODEL,json!({}));
            let stop=crate::turn::Client::stop(&first);
            let e=k.turn(&mut first,MODEL,"run it",1,&|_|if stopped {stop.set();Err(Fail::Stopped)} else {Ok(("built".into(),0))}).unwrap_err();
            assert_eq!(e.msg(),if stopped {Fail::Stopped.msg()} else {PAUSED.into()});
            let mut next=k.next(first,client(MODEL,json!({})));
            if !stopped {Desk::effort(&mut next,"high")}
            k.turn(&mut next,MODEL,"what happened",5,&|_|panic!("no command runs twice")).unwrap();
            assert_eq!((spawned().len(),spawned()[1]["resume"].clone()),(2,json!(false)));
            assert!(given(0).is_empty() && given(1).is_empty());
            let words=if stopped {"Interrupted while running."} else {"Exit 0"};
            assert!([words,"run it","make all","what happened"].iter().all(|x|told(1).contains(x)),"{}",told(1));
            assert_eq!(*k.ran.lock().unwrap(),["make all"]);
        }
    }
    /// test_regressions.py::NativeResume: a chat that was closed while a call waited. Opening it again writes the
    /// interruption down, and the next turn starts from that.
    #[test]
    fn test_interrupted_tool_call_does_not_replay_on_rebuild(){
        let mut k=Desk::new("claude-interrupted");
        {
            let mut s=k.sess.lock().unwrap();
            s.message("user",vec![crate::text("run it")],V::Null).unwrap();
            s.message("assistant",vec![json!({"type":"tool_use","id":"call1","name":"shell","input":{"script":"make all"}})],
                json!({"model":MODEL,"claude":{"kind":"rust-claude-1","id":SID,"binding":"stale","prefix":"stale","count":2,"pending":"call1"}})).unwrap();
        }
        k.reopen();
        assert!(crate::dumps(&json!(k.sess.lock().unwrap().messages)).contains("Interrupted"));
        script(vec![answered(MODEL,"done")],&[]);
        k.turn(&mut client(MODEL,json!({})),MODEL,"what happened",5,&|_|panic!("the command does not run again")).unwrap();
        assert_eq!((spawned().len(),spawned()[0]["resume"].clone(),given(0).len()),(1,json!(false),0));
        assert!(told(0).contains("Interrupted") && told(0).contains("what happened"),"{}",told(0));
    }
    /// A handoff in the middle of a turn is written by the conversation that waits: its call is answered with the result, the
    /// meter and the instruction. Then the chat goes on in a new conversation.
    #[test]
    fn a_handoff_in_mid_turn_is_written_by_the_conversation_that_waits(){
        let k=Desk::new("claude-handoff");
        let mut run=calls(MODEL,"u1",json!({"script":"printf one"}));
        run.insert(1,json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"m0","model":MODEL,
            "content":[{"type":"text","text":"Looking."}],"usage":{"input_tokens":400000,"output_tokens":5}}}));
        run.extend(answered(MODEL,MEMO).split_off(1));
        script(vec![run,answered(MODEL,"finished")],&[]);
        k.turn(&mut client(MODEL,json!({})),MODEL,"the owner's request",5,&|_|Ok(("one".into(),0))).unwrap();
        let said=given(0);
        assert_eq!((said.len(),said[0].len(),said[0][0].as_str()),(1,3,"Exit 0\none"));
        assert!(said[0][1].contains("[Meter]"));
        assert_eq!(said[0][2],format!("{}{}",crate::prompt::HANDOFF,crate::provider::NATIVE_HANDOFF));
        assert_eq!(k.sess.lock().unwrap().memory,MEMO);
        let runs=spawned();
        assert_eq!((runs.len(),runs[1]["resume"].clone()),(2,json!(false)));
        assert!(told(1).contains(MEMO) && told(1).contains("the owner's request"));
        assert_eq!(k.cursor()["id"],runs[1]["sid"]);
    }
    /// native.Signed.call: a handoff asked in one question does not touch the conversation. When nothing comes of it, the
    /// call still waits in the same process.
    #[test]
    fn a_failed_one_question_handoff_leaves_the_process_that_waits(){
        let haiku=crate::provider::MODELS[1].1;
        let k=Desk::new("claude-one-question");
        script(vec![call_then(haiku,json!({"script":"printf one","memory":"too short"}),"finished")],&[" "]);
        let mut first=client(haiku,json!({}));
        let e=k.turn(&mut first,haiku,"work",5,&|_|Ok(("one".into(),0))).unwrap_err();
        assert!(e.msg().starts_with("Claude Code did not return an answer."),"{}",e.msg());
        assert_eq!((asked_of().len(),k.cursor()["pending"].clone()),(1,json!("u1")));
        let mut next=k.next(first,client(haiku,json!({})));
        k.turn(&mut next,haiku,"continue",5,&|_|panic!("no command runs twice")).unwrap();
        assert_eq!((given(0),spawned().len()),(vec![vec!["Exit 0\none".to_string(),"continue".to_string()]],1));
    }

    // ---- what a reply carries besides the model's words (test_regressions.py NativeResume, organic.py) ----
    /// A reply whose text block has one more field.
    fn marked(words:&str,key:&str,value:V)->Vec<V> {
        let mut run=answered(MODEL,words);
        run[1]["message"]["content"][0][key]=value;
        run
    }
    #[test]
    fn test_verified_telemetry_and_cosmetic_timing_keep_the_checkpoint(){
        let d=dir("timing");
        let mut run=marked("one","duration_ms",json!(12));run.extend(marked("two","duration_ms",json!(7)));
        script(vec![run],&[]);
        let (sink,log)=heard();
        let mut c=claude_at(Stop::new());c.bind(Some(&d.0.join("chat.jsonl")));c.status_sink(sink);
        let mut rows=vec![crate::user("first")];
        for next in ["second",""] {
            let (step,stripped)=organic::capture("chat",false,||c.call(MODEL,&rows,&mut|_|{},false));
            assert_eq!(stripped.iter().map(|n|(crate::s(&n["kind"]),n["keep"]==true)).collect::<Vec<_>>(),[("duration_ms",true)]);
            rows.extend([json!({"role":"assistant","content":step.unwrap().0}),crate::user(next)]);
            c.restore_cursor(c.checkpoint().unwrap());
        }
        // The same process took the second message, which was all it was given, and the owner was told once.
        assert_eq!((spawned().len(),told(0).as_str()),(1,"firstsecond"));
        assert_eq!(*log.lock().unwrap(),["status: Starting Claude Code","notice: Claude Code: duration_ms stripped; native resume kept."]);
    }
    /// Anything unknown ends the saved conversation, and its words are never shown. In a reply the step stands. An event of
    /// an unknown type stops the turn, where Python logs it and goes on.
    #[test]
    fn test_unknown_event_without_content_keys_invalidates(){
        let d=dir("unknown");
        let mut event=answered(MODEL,"one");
        event.insert(1,json!({"type":"future_heartbeat","seq":1,"session_id":SID,"payload":"SECRET-PAYLOAD"}));
        for (run,stands) in [(marked("one","future",json!({"payload":"SECRET-PAYLOAD"})),true),(event,false)] {
            script(vec![run,answered(MODEL,"two")],&[]);
            let (sink,log)=heard();
            let mut c=claude_at(Stop::new());c.bind(Some(&d.0.join("chat.jsonl")));c.status_sink(sink);
            let mut rows=vec![crate::user("first")];
            let (step,stripped)=organic::capture("chat",false,||c.call(MODEL,&rows,&mut|_|{},false));
            assert!(c.checkpoint().is_none() && c.held.is_none());
            assert!(!log.lock().unwrap().join(" ").contains("SECRET-PAYLOAD"));
            if !stands {
                let e=step.unwrap_err().msg();
                assert!(e.starts_with(UNKNOWN) && !e.contains("SECRET-PAYLOAD"),"{e}");
                continue
            }
            assert_eq!(stripped.iter().map(|n|n.get("keep").is_some()).collect::<Vec<_>>(),[false]);
            assert_eq!(log.lock().unwrap().last().unwrap(),"notice: Claude Code: future stripped; native resume invalidated.");
            rows.extend([json!({"role":"assistant","content":step.unwrap().0}),crate::user("second")]);
            c.call(MODEL,&rows,&mut|_|{},false).unwrap();
            assert_eq!((spawned().len(),spawned()[1]["resume"].clone()),(2,json!(false)));
            assert!(told(1).contains("first") && told(1).contains("second"));
        }
    }
    #[test]
    fn test_stale_rebuild_is_bounded_by_the_compaction_checkpoint(){
        const BRIEF:&str="Continue this request from the handoff.\nBRIEF-EXACT: fix it, touch nothing else.";
        let k=Desk::new("claude-bounded");
        {
            let mut s=k.sess.lock().unwrap();
            for i in 0..20 {
                s.message("user",vec![crate::text(&format!("old request {i} {}","x".repeat(400)))],V::Null).unwrap();
                s.message("assistant",vec![crate::text(&format!("old answer {i} {}","y".repeat(400)))],V::Null).unwrap();
            }
            s.add("memory",json!(format!("HANDOFF notes {}","m".repeat(300))),json!({"source":"test"})).unwrap();
            s.internal(BRIEF).unwrap();
        }
        script(vec![marked("done","future",json!(1)),answered(MODEL,"done")],&[]);
        let mut c=client(MODEL,json!({}));
        k.turn(&mut c,MODEL,"go",5,&|_|panic!()).unwrap();
        assert!(k.cursor().is_null());
        k.turn(&mut c,MODEL,"carry on",5,&|_|panic!()).unwrap();
        assert_eq!((spawned().len(),spawned()[1]["resume"].clone()),(2,json!(false)));
        // The checkpoint and the clean tail, not the whole transcript.
        let payload=told(1);
        let sent:V=serde_json::from_str(payload.split_once('\n').unwrap().1).unwrap();
        assert!(sent.as_array().unwrap().iter().flat_map(|m|crate::arr(&m["content"])).any(|b|b["text"]==BRIEF));
        assert!(payload.contains("HANDOFF notes") && payload.contains("carry on") && !payload.contains("old request 0 "));
        assert!(payload.len()<4000,"{}",payload.len());
    }
    /// organic.shell and claude_cli.Conversation.control: a call with an argument FreeHand does not read runs without it and
    /// says so. One without a script is answered, and the model sends it again. Neither ends the turn, but the conversation
    /// that holds such a call is not used again.
    #[test]
    fn a_shell_call_with_odd_arguments_does_not_end_the_turn(){
        let k=Desk::new("claude-arguments");
        script(vec![calls(MODEL,"u1",json!({"script":"printf one","description":"Say one"})),answered(MODEL,"finished")],&[]);
        k.turn(&mut client(MODEL,json!({})),MODEL,"work",5,&|_|Ok(("one".into(),0))).unwrap();
        assert_eq!((spawned().len(),spawned()[1]["resume"].clone(),given(0).len()),(2,json!(false),0));
        assert!(told(1).contains("[Unsupported shell arguments ignored.]\\nExit 0") && !told(1).contains("Say one"),"{}",told(1));
        let mut run=calls(MODEL,"u1",json!({"command":"printf one"}));
        let mut again=call("u2",2);again["request"]["message"]["params"]["arguments"]["script"]=json!("printf two");
        run.extend([json!({"type":"user","session_id":SID,"parent_tool_use_id":null,"message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"u1","content":[],"is_error":true}]}}),again]);
        script(vec![run,answered(MODEL,"finished")],&[]);
        k.turn(&mut client(MODEL,json!({})),MODEL,"more",5,&|_|Ok(("two".into(),0))).unwrap();
        assert_eq!(given(0),[["Use shell with a script string."]]);
        assert_eq!((spawned().len(),spawned()[1]["resume"].clone()),(2,json!(false)));
        assert_eq!(*k.ran.lock().unwrap(),["printf one","printf two"]);
    }
    /// claude_cli.Conversation.reconcile: a stopped or failed step still counts what Claude Code had reported, also in frames
    /// that had arrived and were not read yet.
    #[test]
    fn a_stopped_step_counts_the_tokens_that_had_arrived(){
        let d=dir("partial");
        let used=json!({"input_tokens":100,"output_tokens":1});
        let word=|t:&str|live("m",json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":t}}));
        let run=vec![init(),opened("m",used.clone()),live("m",json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
            word("one"),word("two"),said("m",crate::text("onetwo"),used,json!({})),live("m",json!({"type":"content_block_stop","index":0})),
            closed("m","end_turn",json!({"input_tokens":100,"output_tokens":9}))];
        for (run,counted) in [(run,Some(json!({"input_tokens":100,"output_tokens":9,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}))),
            (vec![init()],None)] {
            script(vec![run],&[]);
            let stop=Stop::new();
            let mut c=claude_at(stop.clone());c.bind(Some(&d.0.join("chat.jsonl")));
            let e=c.call(MODEL,&[crate::user("go")],&mut|_|stop.set(),false).unwrap_err();
            assert_eq!(e==Fail::Stopped,counted.is_some());
            assert_eq!(c.take_partial_usage(),counted);
            assert!(c.checkpoint().is_none() && c.held.is_none());
        }
    }
    /// test_regressions.py::test_pause_turn_reaches_session. The API pauses a turn only for tools of its own, which are off here.
    /// Python answers "Continue."; here the turn ends, whichever frame says it.
    #[test]
    fn a_reply_the_api_paused_ends_the_turn(){
        let fails=|frames:Vec<V>|{let (mut c,_)=session(frames);c.read_step(Duration::from_secs(1),&mut |_|{}).unwrap_err().msg()};
        let mut run=handshake();
        run.extend([opened("msg_1",json!({})),closed("msg_1","pause_turn",json!({}))]);
        assert_eq!(fails(run),"Claude Code returned an incomplete, rewritten or refused response.");
        let mut run=answered(MODEL,"so far");
        run[2]["stop_reason"]=json!("pause_turn");
        assert_eq!(fails(run),"Claude Code returned an unsafe or incomplete response.");
    }
    /// test_benchmark.py::test_native_gone_includes_child_exit_code_and_guest_vs_host_labels, and the Codex half in codex_native.rs.
    /// native.gone: a process that ended says with what code, unsigned as Windows has it. A message Claude Code inserted
    /// ends the turn before anything runs. A reply may say the same words twice.
    #[test]
    fn test_native_gone_names_the_exit_code(){
        struct Ended(Option<i32>);
        impl Wire for Ended {
            fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()>{err("Native CLI refused a write.")}
            fn recv(&mut self,_:Instant,_:&Stop)->Result<V>{err("Native CLI closed its pipe.")}
            fn exit_code(&mut self)->Option<i32>{self.0}
        }
        let limit=Duration::from_secs(1);
        for (code,tail) in [(Some(1)," (exit 1)"),(Some(-1073741819)," (exit 3221225477)"),(None,"")] {
            let mut c=Session::new(Box::new(Ended(code)),Stop::new(),SID.into(),MODEL.into());
            assert_eq!(c.read_step(limit,&mut|_|{}).unwrap_err().msg(),format!("{GONE}{tail}"));
            assert_eq!(c.send(json!({}),Instant::now()+limit).unwrap_err().msg(),format!("{GONE}{tail}"));
        }
        assert!(CLIENT_NOTE.contains("client only, not the workspace"));
        let (mut c,sent)=session(vec![init(),json!({"type":"user","session_id":SID,"parent_tool_use_id":null,
            "message":{"role":"user","content":[{"type":"text","text":"Continue."}]}}),call("u1",1)]);
        let (out,notices)=organic::capture("chat",false,||c.listen(Instant::now()+limit));
        assert_eq!((out.unwrap_err().msg().as_str(),crate::s(&notices[0]["kind"])),(INSERTED,"harness message"));
        assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
        let same=||json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":"m","model":MODEL,"content":[crate::text("Same.")]}});
        let (mut c,_)=session(vec![init(),same(),same(),json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[]})]);
        assert_eq!(c.listen(Instant::now()+limit).unwrap().0,vec![crate::text("Same."),crate::text("Same.")]);
    }

    // ---- recorded from the real client ----
    /// What Claude Code 2.1.354 sent when a loopback server stood in for the Anthropic API, with a synthetic key and no
    /// sign-in (harness claude_wire_calls.py). make_claude_fixture.py replaced only ids, times and the folder.
    fn recorded(case:&str)->Vec<V> {
        let lines:Vec<V>=include_str!("claude_offline_354.jsonl").lines().map(|l|serde_json::from_str(l).unwrap()).collect();
        let found=lines[1..].iter().find(|l|l["case"]==case).unwrap_or_else(||panic!("no recorded case {case}"));
        lines[0].as_array().unwrap().iter().chain(crate::arr(&found["frames"])).cloned().collect()
    }
    fn recorded_client(case:&str,stop:Stop,d:&Dir)->Claude {
        script(vec![recorded(case)],&[]);
        let mut c=Claude{verify:|_,_,_|Ok(CURRENT),..claude_at(stop)};
        c.bind(Some(&d.0.join("chat.jsonl")));
        c
    }
    /// A reply can hold several calls. Claude Code asks for the next one only when the one before has its result, and its
    /// request can come while the reply is still being written. Each call is a step of its own, with the words before it.
    #[test]
    fn recorded_replies_with_several_calls_run_each_call_in_order(){
        let d=dir("several");
        let both:&[&[&str]]=&[&["Two checks.","toolu_A"],&["toolu_B"],&["both ran"]];
        for (case,expected,shown,again) in [("together",both,["Two checks.","","both ran"].as_slice(),false),("slow",both,&["Two checks.","","both ran"],true),
            ("joined",both,&["Two checks.","","both ran"],true),("three",&[&["Two checks.","toolu_A"],&["toolu_B"],&["toolu_C"],&["all ran"]],&["Two checks.","","","all ran"],false),
            ("words",&[&["Before.","toolu_A"],&["Between.","toolu_B"],&["After.","both ran"]],&["Before.","Between.","After.both ran"],false)] {
            let mut c=recorded_client(case,Stop::new(),&d);
            let mut rows=vec![];
            for (prompt,expected,shown) in [("first",expected,shown),("second",&[&["again"][..]][..],&["again"])] {
                if prompt=="second" && !again {break}
                rows.push(crate::user(prompt));
                let mut total=[0;4];
                for (step,(parts_expected,seen_expected)) in expected.iter().zip(shown).enumerate() {
                    let mut seen=String::new();
                    let (parts,used,why)=c.call(OPUS56,&rows,&mut|t|seen.push_str(t),false).unwrap_or_else(|e|panic!("{case} {prompt} {step}: {}",e.msg()));
                    let found:Vec<&str>=parts.iter().map(|p|crate::s(if p["type"]=="text" {&p["text"]} else {&p["id"]})).collect();
                    assert_eq!((found.as_slice(),seen.as_str()),(*parts_expected,*seen_expected),"{case} {prompt} {step}");
                    add(&mut total,usage(&used));
                    let last=parts.last().unwrap().clone();
                    assert_eq!(why,if last["type"]=="tool_use" {"tool_use"} else {"end_turn"});
                    rows.push(json!({"role":"assistant","content":parts}));
                    if last["type"]=="tool_use" {
                        rows.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":last["id"],"content":"ok","is_error":false}]}));
                    }
                    c.restore_cursor(c.checkpoint().unwrap());
                }
                // Two requests, or one for the second turn, each counted once.
                let requests=if prompt=="second" {1} else {2};
                assert_eq!(total,[100*requests,8*requests,17*requests,71*requests],"{case} {prompt}");
            }
            assert_eq!((spawned().len(),SCRIPT.with(|s|s.borrow().sent.len())),(1,1));
        }
    }
    /// test_benchmark.py::test_buffered_message_delta_reconciles_on_step_pause_without_double_counting, on what the real client
    /// sent: a turn that pauses between two calls of one reply has counted that reply once, also as the chat file has it. The
    /// owner's next words go on in the same process, and only the next request is added.
    #[test]
    fn a_pause_between_two_calls_of_one_reply_counts_its_tokens_once(){
        for case in ["together","slow","joined"] {
            let mut k=Desk::new("claude-pause");
            script(vec![recorded(case)],&[]);
            let client=||{
                let stop=Stop::new();
                Backend::around("Claude Code",OPUS56,&json!({}),stop.clone(),Box::new(Claude{verify:|_,_,_|Ok(CURRENT),..claude_at(stop)}))
            };
            let counts=|k:&Desk|{let s=k.sess.lock().unwrap();(s.output_tokens,s.tokens,s.used,s.partial_usage)};
            let mut first=client();
            let e=k.turn(&mut first,OPUS56,"do both",1,&|_|Ok(("one".into(),0))).unwrap_err();
            // The window also holds the result the next request will carry.
            let owed=crate::ledger::estimate(k.sess.lock().unwrap().messages.last().unwrap());
            assert_eq!((e.msg().as_str(),counts(&k)),(PAUSED,(8,196,196+owed,false)),"{case}");
            k.reopen();
            assert_eq!(counts(&k),(8,196,196+owed,false),"{case}");
            let mut next=k.next(first,client());
            k.turn(&mut next,OPUS56,"continue",5,&|_|Ok(("two".into(),0))).unwrap();
            assert_eq!(counts(&k),(16,392,196,false),"{case}");
            k.reopen();
            assert_eq!(counts(&k),(16,392,196,false),"{case}");
            assert_eq!((k.ran.lock().unwrap().len(),spawned().len()),(2,1),"{case}");
            assert!(crate::words(&k.sess.lock().unwrap().messages.last().unwrap()["content"]).ends_with("both ran"),"{case}");
        }
    }
    /// A refusal, a sign-in the API refuses and a plan limit: Claude Code puts words of its own in the model's place. They are
    /// shown with the failure and are never an answer, and the call that was waiting behind them does not run.
    #[test]
    fn recorded_refusals_and_errors_are_told_and_run_nothing(){
        let d=dir("refused");
        for (case,words,used) in [("refused","safeguards flagged this message",true),("refused after a call","safeguards flagged this message",true),
            ("sign-in","API Error: 403 FIXTURE-FORBIDDEN. Check /claude",false),("limit","Request rejected (429) · FIXTURE-LIMIT. Check /claude",false)] {
            let mut c=recorded_client(case,Stop::new(),&d);
            let (out,notices)=organic::capture("chat",false,||c.call(OPUS56,&[crate::user("first")],&mut|_|{},false));
            let e=out.unwrap_err().msg();
            assert!(e.starts_with("Claude Code failed. Claude Code said: API Error: ") && e.contains(words),"{case}: {e}");
            assert!(e.ends_with("Check /claude, model access, effort and plan limits. The next turn will rebuild from FreeHand history."),"{case}: {e}");
            assert!(notices.iter().any(|n|n["kind"]=="harness answer"),"{case}");
            assert!(given(0).is_empty() && c.checkpoint().is_none() && c.held.is_none(),"{case}");
            assert_eq!(c.take_partial_usage(),used.then(||meter([100,8,17,71])),"{case}");
        }
    }
}
#[cfg(test)]
#[path = "ported/claude_session.rs"]
pub(crate) mod ported_claude_session;
#[cfg(all(test,windows))]
#[path = "ported/claude_client.rs"]
pub(crate) mod ported_claude_client;
#[cfg(test)]
#[path = "ported/native_steps_claude.rs"]
mod ported_native_steps;
