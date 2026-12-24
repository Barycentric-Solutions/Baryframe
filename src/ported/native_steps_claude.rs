//! Breaks in the held Claude Code process that no other test noticed: the saved cursor, one step of a Session, a process
//! that is held between steps, and what the app does with it. A child of claude_native, for a Claude and a Held made by hand.
use super::*;
use super::tests::{answered, call, call_then, claude_at, client, dir, failed, heard, init, reply, script, session, spawned,
    start, stream, told, MEMO, MODEL, SID};
use crate::codex_native::{ported_native_steps::{app, codex_held}, tests::Desk};
use crate::{app::App, provider::{Active, OPUS56, SONNET}};
use std::sync::{atomic::{AtomicUsize, Ordering::SeqCst}, Arc, Mutex};

fn wait()->Instant { Instant::now()+Duration::from_secs(1) }
/// A client bound to this chat.
fn bound(chat:&Path)->Claude { let mut c=claude_at(Stop::new()); c.bind(Some(chat)); c }
fn step(c:&mut Claude,rows:&[V])->Result<(Vec<V>,V,String)> { c.call(MODEL,rows,&mut |_|{},false) }
/// The ledger after one answered turn, with what the owner says next.
fn after(first:&str,said:&str,next:&str)->Vec<V> {
    vec![crate::user(first),json!({"role":"assistant","content":[crate::text(said)]}),crate::user(next)]
}
/// The result of call u1, as the ledger holds it.
fn result()->V { json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"u1","content":"ok","is_error":false}]}) }
/// One signed message of the model's, with what it cost.
fn wrote(id:&str,text:&str,input:u64,output:u64)->V {
    json!({"type":"assistant","session_id":SID,"message":{"role":"assistant","id":id,"model":MODEL,
        "content":[{"type":"text","text":text}],"usage":{"input_tokens":input,"output_tokens":output}}})
}
fn block()->V { stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})) }
fn word(text:&str)->V { stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})) }
/// A held process that answered once, and is still running or has ended.
fn held(running:bool)->Held {
    let d=dir("held");
    let mut frames=answered(MODEL,"one");
    if running { frames.push(json!({"type":"keep_alive"})) }
    script(vec![frames],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    c.take_claude().unwrap()
}

// ---- the saved cursor ----

/// A saved conversation is opened again only by the chat, program and client that made it, and only when its cursor names
/// a session.
#[test]
fn a_cursor_opens_only_the_conversation_it_came_from() {
    let d=dir("cursor");
    script(vec![answered(MODEL,"one")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    let saved=c.checkpoint().unwrap();
    for other in ["nothing","chat","program","client","session"] {
        let mut run=answered(MODEL,"two");
        let mut c=bound(&d.0.join(if other=="chat" {"other.jsonl"} else {"chat.jsonl"}));
        let mut cursor=saved.clone();
        match other {
            "program"=>c.exe="other.exe".into(),
            "client"=>{c.verify=|_,_,_|Ok(CURRENT); run[0]["claude_code_version"]=json!(CURRENT)}
            "session"=>cursor["id"]=json!("--debug"),
            _=>{}
        }
        script(vec![run],&[]);
        c.restore_cursor(cursor);
        step(&mut c,&after("first","one","next")).unwrap();
        assert_eq!(spawned()[0]["resume"],other=="nothing","{other}");
    }
}

/// The saved conversation belongs to its model. Another model starts its own.
#[test]
fn another_model_does_not_open_the_saved_conversation() {
    let d=dir("model");
    script(vec![answered(MODEL,"one"),answered(SONNET,"two")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    c.restore_cursor(c.checkpoint().unwrap());
    c.call(SONNET,&after("first","one","next"),&mut |_|{},false).unwrap();
    assert_eq!(spawned()[1]["resume"],false);
}

/// A conversation is opened again only when the ledger has nothing but the owner's words after what it was given.
#[test]
fn a_cursor_with_a_later_reply_behind_it_opens_nothing() {
    let mut rows=after("first","one","next");
    let cursor=json!({"kind":"rust-claude-1","id":SID,"binding":"bound","count":2,"prefix":digest(&rows[..2])});
    assert_eq!(resume(&cursor,"bound",&rows),Some((SID,2)));
    rows.extend([json!({"role":"assistant","content":[crate::text("two")]}),crate::user("more")]);
    assert_eq!(resume(&cursor,"bound",&rows),None);
}

// ---- one step ----

#[test]
fn a_shell_call_before_the_announcement_is_refused() {
    let (mut c,sent)=session(vec![call("u1",1)]);
    assert_eq!(c.listen(wait()).unwrap_err().msg(),"Claude Code requested an unsupported tool. No command ran.");
    assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
}

/// A call id that comes back is not a new call: answering it would run the command twice.
#[test]
fn a_call_id_that_comes_back_is_not_run_again() {
    let (mut c,_)=session(vec![init(),call("u1",1),call("u1",2)]);
    assert_eq!(c.listen(wait()).unwrap().0[0]["id"],"u1");
    reply(&mut c,"u1").unwrap();
    assert_eq!(c.listen(wait()).unwrap_err().msg(),"Claude Code repeated a shell call.");
}

/// native.Signed.turn: a stopped step still counts what had arrived, once, and only this conversation's own reply.
#[test]
fn a_stopped_step_counts_only_its_own_tokens_once() {
    let d=dir("arrived");
    let used=json!({"input_tokens":100,"output_tokens":9});
    let big=json!({"input_tokens":9000,"output_tokens":9000});
    let said=|session:&str,parent:V,id:&str,usage:&V|json!({"type":"assistant","session_id":session,"parent_tool_use_id":parent,
        "message":{"role":"assistant","id":id,"model":MODEL,"content":[],"usage":usage}});
    script(vec![vec![init(),start("m"),block(),word("a"),
        // These have arrived and are not read when the owner stops.
        said(SID,V::Null,"m",&used),
        stream(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}})),
        said("00000000-0000-4000-8000-00000000dead",V::Null,"foreign",&big),
        said(SID,json!("toolu_1"),"nested",&big),
        json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[],"usage":used})]],&[]);
    let stop=Stop::new();
    let pressed=stop.clone();
    let mut c=claude_at(stop);
    c.bind(Some(&d.0.join("chat.jsonl")));
    assert_eq!(c.call(MODEL,&[crate::user("go")],&mut |_|pressed.set(),false).unwrap_err(),Fail::Stopped);
    assert_eq!(c.take_partial_usage(),Some(meter([100,9,0,0])));
}

/// After Claude Code says the model refused, nothing of the reply is used and no call runs.
#[test]
fn nothing_runs_after_a_refusal_notice() {
    let (mut c,sent)=session(vec![init(),json!({"type":"system","subtype":"model_refusal_no_fallback","session_id":SID}),call("u1",1)]);
    assert_eq!(c.listen(wait()).unwrap_err().msg(),FLAGGED);
    assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
}

#[test]
fn a_session_whose_shell_server_failed_is_refused() {
    let mut first=init();
    first["mcp_servers"][0]["status"]=json!("failed");
    let (mut c,sent)=session(vec![first,call("u1",1)]);
    let e=c.listen(wait()).unwrap_err().msg();
    assert!(e.starts_with("Claude Code announced an unexpected session"),"{e}");
    assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
}

/// Only a call that is written in full may be asked for while the reply's next block is open.
#[test]
fn a_call_asked_for_inside_another_block_is_refused() {
    let (mut c,sent)=session(vec![init(),start("m"),block(),call("u1",1)]);
    assert_eq!(c.listen(wait()).unwrap_err().msg(),"Unsafe Claude Code control request.");
    assert!(c.pending.is_none() && sent.lock().unwrap().is_empty());
}

/// organic.blocks drops blank text, so claude_cli.py's listen finds no answer in such a reply.
#[test]
fn a_blank_reply_is_no_answer() {
    let (mut c,_)=session(vec![init(),wrote("a"," \n",1,1),
        json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,"permission_denials":[]})]);
    assert_eq!(c.listen(wait()).unwrap_err().msg(),"Claude Code returned no answer or a different session ID. No command ran.");
}

/// Claude Code repeats the result it was given once. A second copy, or the result of another call, is a message it made
/// itself.
#[test]
fn only_one_copy_of_the_calls_own_result_is_taken() {
    let echo=|id:&str|json!({"type":"user","session_id":SID,"parent_tool_use_id":null,
        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":[]}]}});
    for echoes in [vec![echo("u1"),echo("u1")],vec![echo("u2")]] {
        let mut frames=vec![init(),call("u1",1)];
        frames.extend(echoes.clone());
        let (mut c,_)=session(frames);
        c.listen(wait()).unwrap();
        reply(&mut c,"u1").unwrap();
        assert_eq!(c.listen(wait()).unwrap_err().msg(),INSERTED,"{echoes:?}");
    }
}

// ---- the held process ----

/// SignedClaude.warm: the cache is not read again while a shell call waits, since that turn is still open.
#[test]
fn a_waiting_call_is_not_refreshed() {
    let d=dir("warm");
    script(vec![call_then(MODEL,json!({"script":"printf one"}),"done")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    let mut rows=vec![crate::user("work")];
    let parts=step(&mut c,&rows).unwrap().0;
    let cursor=c.checkpoint().unwrap();
    let waiting=c.take_claude().unwrap();
    assert!(waiting.warm().is_none());
    c.accept_claude(waiting);
    c.restore_cursor(cursor);
    rows.extend([json!({"role":"assistant","content":parts}),result()]);
    step(&mut c,&rows).unwrap();
    assert!(c.take_claude().unwrap().warm().is_some());
}

/// A held process goes on only from the cursor it left. Given an earlier one, as when its last reply never reached the
/// ledger, it is not given the new words: they go to the conversation opened again.
#[test]
fn a_held_process_is_not_used_from_an_earlier_cursor() {
    let d=dir("earlier");
    let mut frames=answered(MODEL,"one");
    frames.extend(answered(MODEL,"two"));
    frames.extend(answered(MODEL,"unused"));
    script(vec![frames,answered(MODEL,"three")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    let earlier=c.checkpoint().unwrap();
    c.restore_cursor(earlier.clone());
    step(&mut c,&after("first","one","next")).unwrap();
    c.restore_cursor(earlier);
    step(&mut c,&after("first","one","instead")).unwrap();
    assert_eq!(spawned().len(),2);
    assert_eq!((spawned()[1]["resume"].clone(),told(1)),(json!(true),"instead".to_string()));
}

/// claude_cli.py shape(): a running process cannot take another effort, cache time or reply cap.
#[test]
fn a_changed_setting_starts_another_process() {
    let changes:[(&str,fn(&mut Claude));4]=[("nothing",|_|{}),("cache time",|c|c.ttl="5m".into()),
        ("reply cap",|c|c.reply_max(32_000)),("effort",|c|c.effort("high".into()))];
    for (what,change) in changes {
        let d=dir("setting");
        let mut frames=answered(MODEL,"one");
        frames.extend(answered(MODEL,"two"));
        script(vec![frames,answered(MODEL,"two")],&[]);
        let mut c=bound(&d.0.join("chat.jsonl"));
        step(&mut c,&[crate::user("first")]).unwrap();
        change(&mut c);
        c.restore_cursor(c.checkpoint().unwrap());
        step(&mut c,&after("first","one","next")).unwrap();
        assert_eq!(spawned().len(),if what=="nothing" {1} else {2},"{what}");
    }
}

#[test]
fn a_held_process_is_not_used_after_the_client_was_updated() {
    let d=dir("updated");
    let mut frames=answered(MODEL,"one");
    frames.extend(answered(MODEL,"unused"));
    let mut newer=answered(MODEL,"two");
    newer[0]["claude_code_version"]=json!(CURRENT);
    script(vec![frames,newer],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    c.verify=|_,_,_|Ok(CURRENT);
    c.restore_cursor(c.checkpoint().unwrap());
    step(&mut c,&after("first","one","next")).unwrap();
    assert_eq!(spawned().len(),2);
    assert_eq!(spawned()[1]["resume"],false);
}

#[test]
fn opus_56_is_not_sent_through_the_older_client() {
    let d=dir("opus");
    // A step that went ahead would accept this answer.
    script(vec![answered(OPUS56,"one")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    let e=c.call(OPUS56,&[crate::user("first")],&mut |_|{},false).unwrap_err();
    assert_eq!(e.msg(),"Opus 5.6 requires the verified Claude Code 2.1.354 client.");
    assert!(spawned().is_empty());
}

/// A held process goes on only from the ledger it has: with an earlier message edited, the chat is sent again.
#[test]
fn a_held_process_is_not_used_for_an_edited_ledger() {
    let d=dir("edited");
    let mut frames=answered(MODEL,"one");
    frames.extend(answered(MODEL,"unused"));
    script(vec![frames,answered(MODEL,"two")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    c.restore_cursor(c.checkpoint().unwrap());
    step(&mut c,&after("edited","one","next")).unwrap();
    assert_eq!(spawned().len(),2);
    assert_eq!(spawned()[1]["resume"],false);
    assert!(told(1).contains("edited"),"{}",told(1));
}

/// A held process is given the Stop of the turn that uses it: words that come after it was pressed are not shown.
#[test]
fn a_held_process_hears_the_stop_of_the_turn_that_uses_it() {
    let d=dir("held-stop");
    let chat=d.0.join("chat.jsonl");
    let mut frames=answered(MODEL,"one");
    frames.extend([init(),start("n"),block(),word("a"),word("b")]);
    script(vec![frames],&[]);
    let mut c=bound(&chat);
    step(&mut c,&[crate::user("first")]).unwrap();
    let (cursor,process)=(c.checkpoint().unwrap(),c.take_claude().unwrap());
    // The next turn has its own client and its own Stop.
    let stop=Stop::new();
    let mut c=claude_at(stop.clone());
    c.bind(Some(&chat));
    c.accept_claude(process);
    c.restore_cursor(cursor);
    let mut shown=String::new();
    let e=c.call(MODEL,&after("first","one","next"),&mut |t|{shown.push_str(t);stop.set()},false).unwrap_err();
    assert_eq!((e,shown.as_str(),spawned().len()),(Fail::Stopped,"a",1));
}

/// A process whose pipe takes nothing more.
struct Shut;
impl Wire for Shut {
    fn running(&mut self)->bool { true }
    fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()> { err("closed") }
    fn recv(&mut self,_:Instant,_:&Stop)->Result<V> { err("closed") }
}
/// A result that cannot be sent used nothing, whatever the step before it used.
#[test]
fn a_failed_result_send_counts_no_tokens_again() {
    let d=dir("shut");
    script(vec![vec![init(),wrote("a","Checking.",100,8),call("u1",1),json!({"type":"keep_alive"})]],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    let mut rows=vec![crate::user("work")];
    let (parts,used,_)=step(&mut c,&rows).unwrap();
    assert_eq!(used["output_tokens"],8);
    let cursor=c.checkpoint().unwrap();
    let mut process=c.take_claude().unwrap();
    process.session.io=Box::new(Shut);
    c.accept_claude(process);
    c.restore_cursor(cursor);
    rows.extend([json!({"role":"assistant","content":parts}),result()]);
    assert!(step(&mut c,&rows).is_err());
    assert_eq!(c.take_partial_usage(),None);
}

/// A result counts the whole turn. Each step reports only what the steps before it had not, and a new owner turn in a
/// held process counts from nothing again.
#[test]
fn each_step_reports_its_own_tokens() {
    let d=dir("totals");
    let done=|input:u64,output:u64|json!({"type":"result","subtype":"success","session_id":SID,"is_error":false,
        "permission_denials":[],"usage":{"input_tokens":input,"output_tokens":output}});
    script(vec![vec![init(),wrote("a","Checking.",100,8),call("u1",1),wrote("b","Done.",100,8),done(200,16),
        init(),wrote("c","Again.",100,1),done(100,8)]],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    let mut rows=vec![crate::user("work")];
    let mut counts=vec![];
    for row in [None,Some(result()),Some(crate::user("next"))] {
        if let Some(row)=row { rows.push(row); c.restore_cursor(c.checkpoint().unwrap()) }
        let (parts,used,_)=step(&mut c,&rows).unwrap();
        rows.push(json!({"role":"assistant","content":parts}));
        counts.push((used["input_tokens"].clone(),used["output_tokens"].clone()));
    }
    assert_eq!(spawned().len(),1);
    assert_eq!(counts,vec![(json!(100),json!(8));3]);
}

/// The wait for the model is named only when the result is all that is new: with the owner's next words behind it, the
/// status the turn has set stays.
#[test]
fn the_wait_is_named_only_when_the_result_is_all_that_is_new() {
    for more in [false,true] {
        let d=dir("wait");
        script(vec![call_then(MODEL,json!({"script":"printf one"}),"done")],&[]);
        let (sink,log)=heard();
        let mut c=bound(&d.0.join("chat.jsonl"));
        c.status_sink(sink);
        let mut rows=vec![crate::user("work")];
        let parts=step(&mut c,&rows).unwrap().0;
        rows.extend([json!({"role":"assistant","content":parts}),result()]);
        if more { rows.push(crate::user("and then this")) }
        c.restore_cursor(c.checkpoint().unwrap());
        step(&mut c,&rows).unwrap();
        assert_eq!(log.lock().unwrap().contains(&format!("status: {POST_TOOL_WAIT}")),!more,"more: {more}");
    }
}

#[test]
fn stop_on_expired_history_starts_no_other_process() {
    let d=dir("expired-stop");
    let chat=d.0.join("chat.jsonl");
    script(vec![answered(MODEL,"one")],&[]);
    let mut c=bound(&chat);
    step(&mut c,&[crate::user("first")]).unwrap();
    let cursor=c.checkpoint().unwrap();
    let gone=failed(None,json!({"subtype":"error_during_execution","errors":["No conversation found"]}));
    script(vec![gone,answered(MODEL,"two")],&[]);
    let stop=Stop::new();
    let pressed=stop.clone();
    let mut c=claude_at(stop);
    c.bind(Some(&chat));
    c.status_sink(Arc::new(move|e|if matches!(e,crate::ledger::Ev::Notice(_)) { pressed.set() }));
    c.restore_cursor(cursor);
    let e=step(&mut c,&after("first","one","next")).unwrap_err();
    assert_eq!((e,spawned().len()),(Fail::Stopped,1));
}

/// A process is used while it runs and has not been idle past claude_idle.
#[test]
fn an_idle_or_ended_process_is_not_available() {
    let mut running=held(true);
    assert!(running.available(Duration::from_secs(60)));
    assert!(!running.available(Duration::ZERO));
    assert!(!held(false).available(Duration::from_secs(60)));
}

/// Native.close: the process ends with the conversation.
#[test]
fn close_lets_the_held_process_go() {
    let d=dir("closed");
    script(vec![answered(MODEL,"one")],&[]);
    let mut c=bound(&d.0.join("chat.jsonl"));
    step(&mut c,&[crate::user("first")]).unwrap();
    assert!(c.held.is_some() && c.checkpoint().is_some());
    c.close();
    assert!(c.take_claude().is_none() && c.checkpoint().is_none());
}

// ---- the app ----

/// app.py project_action: session.close(force=True). The open chat lets go of its processes before its project is
/// touched, also when the action is then refused.
#[test]
fn a_project_action_ends_the_open_chats_processes() {
    let d=dir("project");
    let (mut a,_)=app(&d.0);
    let sess=a.session.clone().unwrap();
    sess.lock().unwrap().codex=Some(codex_held(true));
    sess.lock().unwrap().claude=Some(held(true));
    let folder=a.folder.clone().unwrap();
    a.project_action("trash",folder,Some("wrong".into()));
    settle(&mut a);
    let s=sess.lock().unwrap();
    assert!(s.codex.is_none() && s.claude.is_none(),"codex {}, claude {}",s.codex.is_some(),s.claude.is_some());
}

/// app.keep_native: a chat holds a process only while its ledger ends where that conversation does.
#[test]
fn a_chat_whose_ledger_moved_on_holds_no_claude_process() {
    for moved in [false,true] {
        let k=Desk::new("claude-moved");
        script(vec![answered(MODEL,"one")],&[]);
        let mut c=client(MODEL,json!({}));
        k.turn(&mut c,MODEL,"work",5,&|_|panic!("nothing runs")).unwrap();
        if moved { k.sess.lock().unwrap().add("claude_pending",V::Null,V::Null).unwrap() }
        crate::app::keep_native(&k.sess,&mut c);
        assert_eq!(k.sess.lock().unwrap().claude.is_some(),!moved,"moved: {moved}");
    }
}

/// app.lend_native and App.poll: a chat's Claude Code process is used while it runs and has not been idle past
/// claude_idle, and is let go once it has. One that has ended by itself is not lent; poll looks only at the idle time.
#[test]
fn an_idle_claude_process_is_let_go_and_an_ended_one_is_not_lent() {
    let d=dir("app");
    let (mut a,_)=app(&d.0);
    a.config["prefs"]["claude_idle"]=json!(30);
    let sess=a.session.clone().unwrap();
    // (running, seconds idle, lent, kept)
    for (running,idle,usable,kept) in [(true,0,true,true),(true,31,false,false),(false,0,false,true),(false,31,false,false)] {
        let aged=||{
            let mut h=held(running);
            h.since=h.since.checked_sub(Duration::from_secs(idle)).unwrap();
            h
        };
        sess.lock().unwrap().claude=Some(aged());
        let mut c=client(MODEL,json!({}));
        a.lend_native(&mut c);
        let Active::Native(n)=&mut c.active else { panic!("a native client") };
        assert_eq!((n.take_claude().is_some(),sess.lock().unwrap().claude.is_some()),(usable,false),"lent: {running}, {idle}");
        sess.lock().unwrap().claude=Some(aged());
        a.poll();
        assert_eq!(sess.lock().unwrap().claude.is_some(),kept,"polled: {running}, {idle}");
    }
}

// Summarize now goes through Backend::new, which takes its client from provider::NATIVE. That is set once per process
// and another app test sets it, so this one runs in a process of its own.
static RUNS:Mutex<VecDeque<Vec<V>>>=Mutex::new(VecDeque::new());
static SPAWNS:AtomicUsize=AtomicUsize::new(0);
/// Like the scripted processes above, for a turn on the app's own thread.
struct Later(VecDeque<V>);
impl Wire for Later {
    fn running(&mut self)->bool { !self.0.is_empty() }
    fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()> { Ok(()) }
    fn recv(&mut self,_:Instant,_:&Stop)->Result<V> { self.0.pop_front().ok_or_else(||Fail::Error("fixture ended".into())) }
}
#[allow(clippy::too_many_arguments)]
fn later(_:&Path,_:&Path,_:&str,_:&str,_:&str,_:&str,_:u64,sid:&str,_:bool,_:bool,_:&Stop)->Result<Box<dyn Wire>> {
    SPAWNS.fetch_add(1,SeqCst);
    let run=RUNS.lock().unwrap().pop_front().ok_or_else(||Fail::Error("no scripted Claude Code run".into()))?;
    Ok(Box::new(Later(run.into_iter().map(|mut f|{if f["session_id"]==SID {f["session_id"]=json!(sid)} f}).collect())))
}
/// A one-question handoff that comes back blank.
#[allow(clippy::too_many_arguments)]
fn blank(_:&Path,_:&Path,model:&str,_:&str,_:&str,_:&str,_:bool,_:Duration,_:&Stop)->Result<(Vec<u8>,i32)> {
    let out=[json!({"type":"assistant","message":{"role":"assistant","model":model,"content":[{"type":"text","text":" "}]}}),
        json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","usage":{"input_tokens":30,"output_tokens":6}})];
    Ok((out.iter().map(|e|crate::dumps(e)+"\n").collect::<String>().into_bytes(),0))
}
fn factory(name:&str,stop:Stop,_:&V)->Option<std::result::Result<Box<dyn Native>,String>> {
    (name==ROUTE).then(||Ok(Box::new(Claude{spawn:later,ask:blank,..claude_at(stop)}) as Box<dyn Native>))
}
/// Runs the body in this test's own process, and passes if it passed there.
fn alone(name:&str,body:fn()) {
    if std::env::var("FH_STEPS_ALONE").as_deref()==Ok(name) { return body() }
    let path=format!("{}::{name}",module_path!().split_once("::").unwrap().1);
    let out=std::process::Command::new(std::env::current_exe().unwrap()).args([path.as_str(),"--exact","--nocapture","--test-threads=1"])
        .env("FH_STEPS_ALONE",name).output().unwrap();
    let said=format!("{}{}",String::from_utf8_lossy(&out.stdout),String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("1 passed"),"{said}");
}
fn settle(a:&mut App) {
    let till=Instant::now()+Duration::from_secs(5);
    while a.busy && Instant::now()<till { std::thread::sleep(Duration::from_millis(10)); a.poll() }
    assert!(!a.busy);
}
/// app.summarize: the chat's own process writes the handoff, and goes back to its chat when nothing came of one.
#[test]
fn summarize_now_borrows_the_held_process_and_gives_it_back() {
    alone("summarize_now_borrows_the_held_process_and_gives_it_back",||{
        assert!(crate::provider::NATIVE.set(factory).is_ok());
        // Opus writes its own handoff. Haiku's is one question to Sonnet, which leaves the chat's process alone.
        for (model,own) in [(MODEL,true),(crate::provider::MODELS[1].1,false)] {
            *RUNS.lock().unwrap()=VecDeque::from([call_then(model,json!({"script":"fh status"}),MEMO),answered(model,MEMO)]);
            SPAWNS.store(0,SeqCst);
            let d=dir("summarize");
            let (mut a,errors)=app(&d.0);
            a.config["catalog"]=json!({"Claude Code":{model:{}}});
            a.config["prefs"]["max_steps"]=json!(1);
            a.choose(&crate::provider::label_for(ROUTE,model));
            assert!(a.launch("work",true));
            settle(&mut a);
            let sess=a.session.clone().unwrap();
            assert_eq!(sess.lock().unwrap().claude_cursor["pending"],"u1","{model}");
            // The turn paused at its step limit and said so.
            errors.lock().unwrap().clear();
            a.summarize();
            settle(&mut a);
            let s=sess.lock().unwrap();
            let errors=errors.lock().unwrap();
            if own {
                assert!(errors.is_empty(),"{errors:?}");
                assert_eq!((s.memory.as_str(),SPAWNS.load(SeqCst)),(MEMO,1));
            } else {
                assert!(errors.iter().any(|e|e.contains("did not return an answer")),"{errors:?}");
                assert!(s.claude.is_some() && s.memory.is_empty());
            }
        }
    });
}
