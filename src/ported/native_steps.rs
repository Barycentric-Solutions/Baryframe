//! Breaks in the held-process code that no other test noticed: the Codex thread, and what the turn, the ledger and the
//! app do with a process they hold. A child of codex_native, for a Codex, a Connection and a Held made by hand.
use super::*;
use super::tests::{call_then, calls, client, codex_at, first_call, given, handshake, install, resume_messages, scratch,
    script_spawn, sent_methods, sink_notes, spawns, told, turn_script, Desk};
use crate::{app::{App, Dialog, Host, View}, ledger::Ev, profile::Seal, provider::{Active, Backend}};
use std::sync::{Arc, Mutex};

/// A folder of its own, removed also when a test fails.
pub(crate) struct Folder(pub(crate) PathBuf);
impl Drop for Folder { fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.0); } }
pub(crate) fn folder(tag:&str)->Folder { Folder(scratch(tag)) }
/// Words of a reply, as they arrive.
fn delta(turn:&str,text:&str)->V {
    json!({"method":"item/agentMessage/delta","params":{"threadId":"thread-one","turnId":turn,"itemId":"m","delta":text}})
}
/// 90,000 tokens are read, and then the turn fails.
fn fails(turn:&str)->[V;2] {
    [json!({"method":"thread/tokenUsage/updated","params":{"threadId":"thread-one","turnId":turn,"tokenUsage":{"last":{"inputTokens":90000}}}}),
     json!({"method":"turn/completed","params":{"threadId":"thread-one","turn":{"id":turn,"status":"failed","error":{"message":"overloaded"}}}})]
}
/// One owner turn that runs nothing.
fn say(k:&Desk,client:&mut Backend,words:&str)->Result<()> { k.turn(client,"fixture",words,5,&|_|panic!("nothing runs")) }

// ---- what a step stripped, and a process that is gone ----

/// native.Signed.turn: one unknown thing ends the saved thread, whatever else the same step stripped after it.
#[test]
fn an_unknown_field_ends_the_thread_though_a_timing_field_follows_it() {
    let root=folder("two-strips");
    let mut run=turn_script("thread-one","turn-1","one");
    run[8]["params"]["item"]["future"]=json!(1);
    run[8]["params"]["item"]["durationMs"]=json!(2);
    install(vec![run]);
    let mut c=codex_at(&root.0,Stop::new());
    let notes=sink_notes(&mut c);
    organic::capture("chat",false,||c.call("fixture",&[crate::user("go")],&mut |_|{},false)).0.unwrap();
    assert!(c.checkpoint().is_none() && c.held.is_none());
    assert_eq!(*notes.lock().unwrap(),["Codex: future stripped; native resume invalidated.","Codex: durationMs stripped; native resume kept."]);
}

/// A process that ends once it has been looked at `after` times.
struct Ends { after: usize, code: i32, looked: usize }
impl Ends { fn ended(&mut self)->bool { let ended=self.looked>=self.after; self.looked+=1; ended } }
impl Wire for Ends {
    fn running(&mut self)->bool { !self.ended() }
    fn exit_code(&mut self)->Option<i32> { self.ended().then_some(self.code) }
    fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()> { err("closed") }
    fn recv(&mut self,_:Instant,_:&Stop)->Result<V> { err("closed") }
}
/// native.gone: the process is looked at until it has a code or 0.2 seconds have passed. It may end between the two
/// looks, so whether it runs is asked first.
#[test]
fn the_exit_code_of_a_process_that_is_still_ending_is_reported() {
    for (after,code) in [(1,5),(4,7)] {
        assert_eq!(gone("Gone.",&mut Ends{after,code,looked:0}),format!("Gone. (exit {code})"),"ends after {after} looks");
    }
}

// ---- the thread ----

/// A call id that comes back is not a new call: answering it would run the command twice.
#[test]
fn a_shell_call_id_that_comes_back_is_not_run_again() {
    let k=Desk::new("repeat");
    let mut run=call_then(json!({"script":"printf one"}),"unused");
    let mut again=run[8].clone();
    again["id"]=json!(10);
    run.insert(9,again);
    install(vec![run]);
    let e=k.turn(&mut client(&k),"fixture","work",5,&|_|Ok(("one".into(),0))).unwrap_err();
    assert_eq!(e.msg(),"Codex repeated a shell call id. No command ran.");
    assert_eq!(*k.ran.lock().unwrap(),["printf one"]);
}

/// codex_cli.py:398 shows every delta. An odd turn/started after the first words ends the saved thread, and the rest of the
/// reply still has to be shown: the window writes a reply whole only when none of it was.
#[test]
fn a_reply_whose_thread_is_dropped_midway_is_shown_whole() {
    let root=folder("cut");
    let mut run=turn_script("thread-one","turn-1","Hello");
    let mut odd=run[7].clone();
    odd["params"]["turn"]["items"]=json!([{}]);
    run.splice(8..8,[delta("turn-1","Hel"),odd,delta("turn-1","lo")]);
    install(vec![run]);
    let mut c=codex_at(&root.0,Stop::new());
    let mut shown=String::new();
    organic::capture("chat",false,||c.call("fixture",&[crate::user("go")],&mut |t|shown.push_str(t),false)).0.unwrap();
    assert_eq!(shown,"Hello");
}

/// codex_cli.py:388-390 and native.py:103-118: Codex compacting its own copy ends the saved thread, not the turn. The
/// next turn starts a new thread from the whole ledger.
#[test]
fn codex_compacting_its_own_copy_ends_the_thread_and_not_the_turn() {
    let root=folder("compacts");
    let mut run=turn_script("thread-one","turn-1","one");
    let item=|method:&str|json!({"method":method,"params":{"threadId":"thread-one","turnId":"turn-1","item":{"type":"contextCompaction","id":"c"}}});
    run.splice(8..8,[item("item/started"),item("item/completed")]);
    install(vec![run]);
    let mut c=codex_at(&root.0,Stop::new());
    let (step,stripped)=organic::capture("chat",false,||c.call("fixture",&[crate::user("go")],&mut |_|{},false));
    let (parts,_,why)=step.unwrap();
    assert_eq!((parts,why.as_str()),(vec![crate::text("one")],"end_turn"));
    assert!(c.checkpoint().is_none());
    assert_eq!(stripped.iter().map(|n|crate::s(&n["kind"])).collect::<Vec<_>>(),["harness compaction"]);
}

/// A held process goes on only from the cursor it wrote. Given an earlier one, as when its last reply never reached the
/// ledger, it is not given the new words: they go with the thread opened again.
#[test]
fn a_held_thread_is_not_used_from_an_earlier_cursor() {
    let root=folder("earlier");
    let mut first=turn_script("thread-one","turn-1","one");
    let mut later=turn_script("thread-one","turn-2","two").split_off(6);
    later[0]["id"]=json!(8);
    first.extend(later);
    install(vec![first,turn_script("thread-one","turn-3","three")]);
    let mut c=codex_at(&root.0,Stop::new());
    c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    let earlier=c.checkpoint().unwrap();
    c.restore_cursor(earlier.clone());
    c.call("fixture",&resume_messages("one","next"),&mut |_|{},false).unwrap();
    c.restore_cursor(earlier);
    c.call("fixture",&resume_messages("one","instead"),&mut |_|{},false).unwrap();
    assert_eq!((spawns(),told(1)),(2,vec!["instead".to_string()]));
    assert!(sent_methods(1).contains(&"thread/resume".to_string()));
}

/// A scripted process that has ended by the time its step is over.
struct Dead(Box<dyn Wire>);
impl Wire for Dead {
    fn send(&mut self,v:V,d:Instant,s:&Stop)->Result<()> { self.0.send(v,d,s) }
    fn recv(&mut self,d:Instant,s:&Stop)->Result<V> { self.0.recv(d,s) }
}
fn dies(exe:&Path,cwd:&Path)->Result<Box<dyn Wire>> { Ok(Box::new(Dead(script_spawn(exe,cwd)?))) }
#[test]
fn a_held_process_that_has_ended_is_neither_lent_nor_used_again() {
    let root=folder("ended");
    install(vec![turn_script("thread-one","turn-1","one"),turn_script("thread-one","turn-2","two")]);
    let mut c=codex_at(&root.0,Stop::new());
    c.spawn=dies;
    c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    let cursor=c.checkpoint().unwrap();
    let mut held=c.take_held().unwrap();
    assert!(!held.available(Duration::from_secs(60)));
    c.accept_held(held);
    c.restore_cursor(cursor);
    c.call("fixture",&resume_messages("one","next"),&mut |_|{},false).unwrap();
    assert_eq!(spawns(),2);
}

/// The process that waits for a result takes that result and nothing else. When what is new in the ledger is not it, the
/// chat starts again in a new thread: a waiting thread is not given another turn.
#[test]
fn a_waiting_thread_is_not_given_anything_but_its_result() {
    let root=folder("owed");
    install(vec![calls("thread-one","turn-1",9,"a",json!({"script":"printf one"})),turn_script("thread-two","turn-2","two")]);
    let mut c=codex_at(&root.0,Stop::new());
    let step=c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    let cursor=c.checkpoint().unwrap();
    assert_eq!(cursor["pending"],"a");
    c.restore_cursor(cursor);
    let rows=[crate::user("original"),json!({"role":"assistant","content":step.0}),crate::user("never mind")];
    c.call("fixture",&rows,&mut |_|{},false).unwrap();
    assert_eq!(spawns(),2);
    assert!(sent_methods(1).contains(&"thread/start".to_string()));
    assert!(given(0).is_empty());
    assert_eq!(sent_methods(0).iter().filter(|m|*m=="turn/start").count(),1);
}

/// A thread is opened again only when the ledger has nothing but the owner's words after what it was given.
#[test]
fn a_cursor_with_a_later_reply_behind_it_opens_nothing() {
    let mut rows=resume_messages("one","next");
    let cursor=json!({"kind":KIND,"id":"thread-one","binding":"bound","count":2,"prefix":digest(&rows[..2])});
    assert_eq!(resume(&cursor,"bound",&rows),Some(("thread-one".into(),2)));
    rows.extend([json!({"role":"assistant","content":[crate::text("two")]}),crate::user("more")]);
    assert_eq!(resume(&cursor,"bound",&rows),None);
}

/// Native.close: the process ends with the conversation.
#[test]
fn close_lets_the_held_thread_go() {
    let root=folder("closed");
    install(vec![turn_script("thread-one","turn-1","one")]);
    let mut c=codex_at(&root.0,Stop::new());
    c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    assert!(c.held.is_some() && c.checkpoint().is_some());
    c.close();
    assert!(c.take_held().is_none() && c.checkpoint().is_none());
}

/// native.py:85: what the owner reads while a process starts says whether the chat's thread is being opened again.
#[test]
fn the_status_says_whether_codex_resumes_or_starts() {
    let root=folder("status");
    install(vec![turn_script("thread-one","turn-1","one"),turn_script("thread-one","turn-2","two")]);
    let said:Arc<Mutex<Vec<String>>>=Default::default();
    let heard=said.clone();
    let mut c=codex_at(&root.0,Stop::new());
    c.status_sink(Arc::new(move|e|if let Ev::Status(s)=e { heard.lock().unwrap().push(s) }));
    c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    let cursor=c.checkpoint().unwrap();
    c.close();
    c.restore_cursor(cursor);
    c.call("fixture",&resume_messages("one","next"),&mut |_|{},false).unwrap();
    assert_eq!(*said.lock().unwrap(),["Starting Codex","Resuming Codex"]);
}

/// A process that is asked for a thread Codex no longer has.
fn expired()->Vec<V> {
    let mut run=handshake();
    run[5]=json!({"id":6,"error":{"code":-32602,"message":"no rollout found for thread id thread-one"}});
    run
}
#[test]
fn stop_on_expired_history_starts_no_other_process() {
    let root=folder("expired-stop");
    let cursor=first_call(&root.0,"thread-one","one");
    install(vec![expired(),turn_script("thread-two","turn-2","two")]);
    let stop=Stop::new();
    let pressed=stop.clone();
    let mut c=codex_at(&root.0,stop);
    c.status_sink(Arc::new(move|e|if matches!(e,Ev::Notice(_)) { pressed.set() }));
    c.restore_cursor(cursor);
    let e=c.call("fixture",&resume_messages("one","next"),&mut |_|{},false).unwrap_err();
    assert_eq!((e,spawns()),(Fail::Stopped,1));
}
#[test]
fn another_version_does_not_take_over_expired_history() {
    let root=folder("expired-version");
    let cursor=first_call(&root.0,"thread-one","one");
    // A fresh thread as the stable client answers for one, which also reports its requirements.
    let mut stable=turn_script("thread-two","turn-2","two");
    stable[0]["result"]["userAgent"]=json!("codex_cli_rs/0.179.0 (fixture)");
    stable.insert(2,json!({"id":3,"result":{"requirements":{"featureRequirements":{"unified_exec":false}}}}));
    for (n,f) in stable.iter_mut().take(8).enumerate() { f["id"]=json!(n+1) }
    stable[6]["result"]["modelProvider"]=json!("openai");
    stable[6]["result"]["thread"]["modelProvider"]=json!("openai");
    stable[6]["result"]["thread"]["ephemeral"]=json!(false);
    install(vec![expired(),stable]);
    let mut c=codex_at(&root.0,Stop::new());
    c.restore_cursor(cursor);
    let e=c.call("fixture",&resume_messages("one","next"),&mut |_|{},false).unwrap_err();
    assert_eq!(e.msg(),"Codex changed versions while reopening the chat.");
}

/// A held process is given the Stop of the turn that uses it: words that come after it was pressed are not shown.
#[test]
fn a_held_thread_hears_the_stop_of_the_turn_that_uses_it() {
    let root=folder("held-stop");
    let mut run=turn_script("thread-one","turn-1","one");
    let mut later=turn_script("thread-one","turn-2","ab").split_off(6);
    later[0]["id"]=json!(8);
    later.splice(2..2,[delta("turn-2","a"),delta("turn-2","b")]);
    run.extend(later);
    install(vec![run]);
    let mut c=codex_at(&root.0,Stop::new());
    c.call("fixture",&[crate::user("original")],&mut |_|{},false).unwrap();
    let (cursor,held)=(c.checkpoint().unwrap(),c.take_held().unwrap());
    // The next turn has its own client and its own Stop.
    let stop=Stop::new();
    let mut c=codex_at(&root.0,stop.clone());
    c.accept_held(held);
    c.restore_cursor(cursor);
    let mut shown=String::new();
    let e=c.call("fixture",&resume_messages("one","next"),&mut |t|{shown.push_str(t);stop.set()},false).unwrap_err();
    assert_eq!((e,shown.as_str(),spawns()),(Fail::Stopped,"a",1));
}

// ---- the turn and the handoff ----

/// session.py: a handoff leaves no cursor to resume, whatever comes of it, and what a failed one used is counted apart.
#[test]
fn a_failed_handoff_leaves_no_cursor_and_counts_its_tokens_apart() {
    let k=Desk::new("no-handoff");
    let mut second=turn_script("thread-one","turn-2","unused");
    second.truncate(8);
    second.extend(fails("turn-2"));
    install(vec![turn_script("thread-one","turn-1","one"),second]);
    say(&k,&mut client(&k),"work").unwrap();
    let used=k.sess.lock().unwrap().used;
    let e=crate::turn::compact(&k.sess,&mut client(&k),"fixture","Summarize now",false,false).unwrap_err();
    assert!(e.msg().starts_with("Codex failed. overloaded"),"{}",e.msg());
    assert!(sent_methods(1).contains(&"thread/resume".to_string()));
    let s=k.sess.lock().unwrap();
    assert!(s.claude_cursor.is_null() && s.memory.is_empty());
    assert_eq!((s.tokens,s.partial_usage,s.used),(90000,true,used));
}

/// A route that can write a handoff from its own conversation or from the transcript, and notes which was asked for.
struct Route { writer: &'static str, native: bool, asked: Vec<&'static str> }
impl crate::turn::Client for Route {
    fn stop(&self)->Stop { Stop::new() }
    fn call(&mut self,_:&str,_:&[V],_:&mut dyn FnMut(&str),_:bool)->Result<(Vec<V>,V,String)> {
        self.asked.push("transcript");
        Ok((vec![crate::text("Notes from the transcript.")],json!({}),"end_turn".into()))
    }
    fn limit(&self)->u64 { 200_000 }
    fn writer(&self,model:&str)->String { if self.writer.is_empty() {model.into()} else {self.writer.into()} }
    fn can_handoff(&self)->bool { self.native }
    fn handoff(&mut self,_:&str,_:&[V],_:&str)->Result<(Vec<V>,V,String)> {
        self.asked.push("conversation");
        Ok((vec![crate::text("Notes from the conversation.")],json!({}),"end_turn".into()))
    }
}
/// session.py: the conversation writes the handoff only when its model is the writer, a cursor is saved and it can.
#[test]
fn only_a_saved_conversation_of_the_writers_own_writes_the_handoff() {
    // (a cursor is saved, another writer, the route has a native conversation, who writes)
    for (saved,writer,native,who) in [(true,"",true,"conversation"),(true,"other",true,"transcript"),
            (false,"",true,"transcript"),(true,"",false,"transcript")] {
        let k=Desk::new("writer");
        {
            let mut s=k.sess.lock().unwrap();
            s.message("user",vec![crate::text("work")],json!({"human":true})).unwrap();
            let kw=if saved {json!({"model":"m","claude":{"kind":"rust-codex-1","id":"t"}})} else {json!({"model":"m"})};
            s.message("assistant",vec![crate::text("one")],kw).unwrap();
        }
        let mut route=Route{writer,native,asked:vec![]};
        crate::turn::compact(&k.sess,&mut route,"m","test",false,false).unwrap();
        assert_eq!(route.asked,[who],"saved {saved}, writer {writer:?}, native {native}");
    }
}

/// A client is made without knowing its chat. compact() tells it before asking for the handoff.
#[test]
fn a_new_client_writes_the_handoff_in_the_chats_own_thread() {
    let k=Desk::new("summarize");
    let memo="Notes for the next conversation.";
    install(vec![turn_script("thread-one","turn-1","one"),turn_script("thread-one","turn-2",memo)]);
    say(&k,&mut client(&k),"work").unwrap();
    // As Backend::new leaves a Codex client: no chat yet.
    let root=k.sess.lock().unwrap().path.parent().unwrap().to_path_buf();
    let stop=Stop::new();
    let mut codex=codex_at(&root,stop.clone());
    codex.chat=None;
    let mut fresh=Backend::around("Codex","fixture",&json!({}),stop,Box::new(codex));
    crate::turn::compact(&k.sess,&mut fresh,"fixture","Summarize now",false,false).unwrap();
    assert_eq!(k.sess.lock().unwrap().memory,memo);
    assert!(sent_methods(1).contains(&"thread/resume".to_string()));
}

// ---- the ledger and the app ----

/// Retires the cursor, or writes a handoff over the conversation.
fn move_on(k:&Desk,event:&str) {
    let mut s=k.sess.lock().unwrap();
    if event=="memory" {
        let meta=s.span("edited by owner",false);
        s.add(event,json!("Notes for the next conversation."),json!({"source":"you","meta":meta})).unwrap();
    } else {
        s.add(event,V::Null,V::Null).unwrap();
    }
}
/// app.keep_native and ledger.py: a chat holds a process only while its ledger ends where that conversation does.
#[test]
fn a_chat_whose_ledger_moved_on_holds_no_process() {
    for event in ["claude_pending","memory"] {
        for held_first in [false,true] {
            let k=Desk::new("moved");
            install(vec![turn_script("thread-one","turn-1","one")]);
            let mut c=client(&k);
            say(&k,&mut c,"work").unwrap();
            if held_first {
                crate::app::keep_native(&k.sess,&mut c);
                assert!(k.sess.lock().unwrap().codex.is_some());
                move_on(&k,event);
            } else {
                move_on(&k,event);
                crate::app::keep_native(&k.sess,&mut c);
            }
            assert!(k.sess.lock().unwrap().codex.is_none(),"{event}, held first: {held_first}");
        }
    }
}

/// The cursor is the last reply's: one without it, as from a provider that keeps no conversation, leaves none.
#[test]
fn a_reply_without_a_cursor_leaves_none() {
    let k=Desk::new("other-reply");
    let mut s=k.sess.lock().unwrap();
    s.message("assistant",vec![crate::text("one")],json!({"claude":{"id":"t"}})).unwrap();
    assert_eq!(s.claude_cursor["id"],"t");
    s.message("assistant",vec![crate::text("two")],json!({"model":"m"})).unwrap();
    assert!(s.claude_cursor.is_null(),"{}",s.claude_cursor);
}

/// A process that is running or has ended, for a Held made by hand.
struct Up(bool);
impl Wire for Up {
    fn running(&mut self)->bool { self.0 }
    fn send(&mut self,_:V,_:Instant,_:&Stop)->Result<()> { err("closed") }
    fn recv(&mut self,_:Instant,_:&Stop)->Result<V> { err("closed") }
}
pub(crate) fn codex_held(running:bool)->Held {
    Held{conn:Connection::new(Box::new(Up(running)),Stop::new()),cursor:V::Null,effort:String::new(),since:Instant::now()}
}
/// A window that keeps what it was told went wrong: in a box, or as an error line in the chat.
struct Blank(Arc<Mutex<Vec<String>>>);
impl View for Blank {
    fn write(&mut self, t: &str, tags: &[&'static str]) { if tags.contains(&"err") { self.0.lock().unwrap().push(t.into()) } }
    fn clear(&mut self) {}
    fn status(&mut self, _: &str) {}
    fn meter(&mut self, _: &str) {}
    fn vm(&mut self, _: &str) {}
    fn title(&mut self, _: &str) {}
    fn projects(&mut self, _: &[String], _: Option<usize>) {}
    fn chats(&mut self, _: &[String], _: Option<usize>) {}
    fn face(&mut self, _: bool, _: bool) {}
    fn models(&mut self, _: &[String], _: &str) {}
    fn effort(&mut self, _: &[String], _: &str, _: bool) {}
    fn input(&self) -> String { String::new() }
    fn clear_input(&mut self) {}
    fn tools(&mut self, _: bool) {}
    fn font(&mut self, _: i64) {}
    fn info(&mut self, _: &str, _: &str) {}
    fn error(&mut self, t: &str) { self.0.lock().unwrap().push(t.into()) }
    fn open(&mut self, _: Dialog) { panic!("a window was opened") }
    fn destroy(&mut self) {}
}
struct Plain;
impl Seal for Plain {
    fn protect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { Ok(b.to_vec()) }
    fn unprotect(&self, b: &[u8]) -> std::io::Result<Vec<u8>> { Ok(b.to_vec()) }
}
/// An app with its data in this folder and no VM, and what it reports as errors.
pub(crate) fn app(root:&Path)->(App,Arc<Mutex<Vec<String>>>) {
    let errors:Arc<Mutex<Vec<String>>>=Default::default();
    let a=App::new(Box::new(Blank(errors.clone())),Host{data:root.to_path_buf(),seal:Arc::new(Plain),
        paths:crate::guest::Paths{ssh:root.join("no-ssh"),runtime:root.join("no-vm")},endpoint:None}).unwrap();
    (a,errors)
}
/// app.lend_native: a turn gets the chat's process only while it runs and has not been idle past claude_idle.
#[test]
fn an_idle_or_ended_codex_process_is_not_lent() {
    let root=folder("app");
    let (mut a,_)=app(&root.0);
    a.config["prefs"]["claude_idle"]=json!(30);
    let sess=a.session.clone().unwrap();
    // (running, seconds idle, lent)
    for (running,idle,lent) in [(true,0,true),(true,31,false),(false,0,false)] {
        let mut held=codex_held(running);
        held.age(Duration::from_secs(idle));
        sess.lock().unwrap().codex=Some(held);
        let stop=Stop::new();
        let mut client=Backend::around("Codex","fixture",&json!({}),stop.clone(),Box::new(codex_at(&root.0,stop)));
        a.lend_native(&mut client);
        let Active::Native(n)=&mut client.active else { panic!("a native client") };
        assert_eq!((n.take_held().is_some(),sess.lock().unwrap().codex.is_some()),(lent,false),"running {running}, idle {idle}");
    }
}
