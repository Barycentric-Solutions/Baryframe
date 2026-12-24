//! test_claude.py and the two Claude Code tests of test_redteam.py: the installed client itself, with a loopback server in place
//! of the Anthropic API. Nothing here signs in, reaches the real API or reads the owner's Claude Code folder: every start goes
//! through `guarded`.
//! freehand-tests.exe --ignored --test-threads=1 ported_claude_client
use super::*;
use crate::{arr, dumps, ledger::{Emit,Ev,Shared}, provider::{Active,Backend,NativeMaker,MODELS,NATIVE,SONNET}, s, text, turn, words};
use std::{ffi::OsString, io::{BufRead,BufReader,Read,Write}, net::{TcpListener,TcpStream}, os::windows::process::CommandExt,
    sync::{Arc,Condvar,Mutex,MutexGuard,OnceLock}};

pub(crate) const HAIKU:&str=MODELS[1].1;
const OPUS:&str=MODELS[2].1;
const KEY:&str="sk-ant-synthetic";

/// This test program sits in a job of its own. Whatever it starts is in that job too, and ends with it even when the test
/// program is killed.
mod job {
    use std::{ffi::c_void, io::Error, ptr::{null,null_mut}, sync::OnceLock, time::{Duration,Instant}};
    #[link(name="kernel32")]
    extern "system" {
        fn CreateJobObjectW(security:*const c_void,name:*const u16)->isize;
        fn SetInformationJobObject(job:isize,class:i32,info:*const c_void,size:u32)->i32;
        fn QueryInformationJobObject(job:isize,class:i32,info:*mut c_void,size:u32,used:*mut u32)->i32;
        fn AssignProcessToJobObject(job:isize,process:isize)->i32;
        fn GetCurrentProcess()->isize;
        fn OpenProcess(access:u32,inherit:i32,id:u32)->isize;
        fn QueryFullProcessImageNameW(process:isize,flags:u32,name:*mut u16,size:*mut u32)->i32;
        fn TerminateProcess(process:isize,code:u32)->i32;
        fn CloseHandle(handle:isize)->i32;
    }
    pub fn join()->isize {
        static JOB:OnceLock<isize>=OnceLock::new();
        *JOB.get_or_init(||{
            // JOBOBJECT_EXTENDED_LIMIT_INFORMATION on 64-bit Windows, all zero but its flags: kill on close.
            let mut limits=[0u64;18];
            limits[2]=0x2000;
            unsafe {
                let job=CreateJobObjectW(null(),null());
                assert!(job!=0 && SetInformationJobObject(job,9,limits.as_ptr().cast(),144)!=0
                    && AssignProcessToJobObject(job,GetCurrentProcess())!=0,"no job for the test's processes: {}",Error::last_os_error());
                job
            }
        })
    }
    fn name(id:u32)->Option<String> {
        let mut path=[0u16;1024];
        let mut n=path.len() as u32;
        let ok=unsafe {
            let p=OpenProcess(0x1000,0,id);
            if p==0 {return None}
            let ok=QueryFullProcessImageNameW(p,0,path.as_mut_ptr(),&mut n);
            CloseHandle(p);
            ok
        };
        (ok!=0).then(||String::from_utf16_lossy(&path[..n as usize]).rsplit('\\').next().unwrap_or_default().to_lowercase())
    }
    /// The number and the file name of every process in the job but this one.
    pub fn members()->Vec<(u32,String)> {
        let mut list=[0u64;257];
        let size=std::mem::size_of_val(&list) as u32;
        assert!(unsafe {QueryInformationJobObject(join(),3,list.as_mut_ptr().cast(),size,null_mut())}!=0,"{}",Error::last_os_error());
        let n=(list[0]>>32) as usize;
        list[1..=n].iter().map(|id|*id as u32).filter(|id|*id!=std::process::id()).filter_map(|id|Some((id,name(id)?))).collect()
    }
    /// What still runs when a moment has passed.
    pub fn left(wait:Duration)->Vec<(u32,String)> {
        let until=Instant::now()+wait;
        loop {
            let now=members();
            if now.is_empty() || Instant::now()>=until {return now}
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// Ends one member of the job.
    pub fn end(id:u32) {
        unsafe {
            let p=OpenProcess(1,0,id);
            if p!=0 {TerminateProcess(p,1);CloseHandle(p);}
        }
    }
}

/// What the running test hands to the client. The app starts it on other threads, which find it here.
#[derive(Clone)]
struct Given {
    root:PathBuf, port:u16, vars:Vec<(&'static str,OsString)>,
    /// The client is taken for the other of the two versions that are accepted.
    mistaken:bool,
    heard:Arc<Mutex<Vec<V>>>,
}
static GIVEN:Mutex<Option<Given>>=Mutex::new(None);
/// One test at a time, whatever --test-threads says.
static ALONE:Mutex<()>=Mutex::new(());
fn given()->Given {GIVEN.lock().unwrap_or_else(|p|p.into_inner()).clone().expect("a test with a profile of its own is running")}

/// Panics unless the profile, the settings and the temporary files are in the test's own folder, and the address, the key and
/// the way to any other address are the test's own.
fn isolated(own:&Given,var:&dyn Fn(&str)->Option<OsString>) {
    for k in ["USERPROFILE","HOME","APPDATA","LOCALAPPDATA","TEMP","TMP","CLAUDE_CONFIG_DIR"] {
        let dir=PathBuf::from(var(k).unwrap_or_else(||panic!("{k} is not set")));
        assert!(dir.is_absolute() && dir.canonicalize().is_ok_and(|d|d.starts_with(&own.root)),"{k} is not in the test's own folder");
    }
    let here=format!("http://127.0.0.1:{}",own.port);
    for (k,v) in [("ANTHROPIC_BASE_URL",here.as_str()),("ANTHROPIC_API_KEY",KEY),("HTTPS_PROXY",&here),("HTTP_PROXY",&here),("NO_PROXY","127.0.0.1")] {
        assert!(var(k).is_some_and(|x|x==v),"{k} is not the test's own");
    }
}
/// The one way to start anything. The variables are set on the thread that starts it, checked as production code will find
/// them there, and taken back.
fn guarded<T>(folder:&Path,start:impl FnOnce()->T)->T {
    let own=given();
    process::SCRATCH.with(|s|*s.borrow_mut()=own.vars.clone());
    let set=process::SCRATCH.with(|s|s.borrow().clone());
    isolated(&own,&|k|{
        let mut found=set.iter().filter(|(n,_)|n.eq_ignore_ascii_case(k));
        let first=found.next().map(|(_,v)|v.clone());
        assert!(found.next().is_none(),"{k} is set twice");
        first
    });
    // A question asked once runs in a folder that production code makes in this program's temporary folder.
    let one_shot=folder.file_name().is_some_and(|n|n.to_string_lossy().starts_with("baryframe-claude-ask-"));
    assert!(folder.canonicalize().is_ok_and(|d|d.starts_with(&own.root) || one_shot),"the work folder is not the test's own");
    let out=start();
    process::SCRATCH.with(|s|s.borrow_mut().clear());
    out
}
/// The installed client, or the one a variable names when this test program itself runs in another profile.
fn installed()->&'static Path {
    static EXE:OnceLock<PathBuf>=OnceLock::new();
    EXE.get_or_init(||executable(&json!({"prefs":{"claude_exe":std::env::var("BARYFRAME_TEST_CLAUDE").unwrap_or_default()}})).expect("Claude Code is installed"))
}
/// process::spawn, with a record of every frame that is read.
#[allow(clippy::too_many_arguments)]
fn spawn(exe:&Path,folder:&Path,model:&str,system:&str,effort:&str,ttl:&str,cap:u64,sid:&str,resume:bool,fork:bool,stop:&Stop)->Result<Box<dyn Wire>> {
    assert_eq!(exe,installed());
    let wire=guarded(folder,||process::spawn(exe,folder,model,system,effort,ttl,cap,sid,resume,fork,stop))?;
    Ok(Box::new(Heard{wire,log:given().heard}))
}
/// process::ask without its sign-in check, which a new profile cannot pass.
#[allow(clippy::too_many_arguments)]
fn ask(exe:&Path,folder:&Path,model:&str,system:&str,ttl:&str,body:&str,helper:bool,limit:Duration,stop:&Stop)->Result<(Vec<u8>,i32)> {
    assert_eq!(exe,installed());
    guarded(folder,||process::question(exe,folder,model,system,ttl,body,helper,limit,stop))
}
/// process::verified without its sign-in check: the work folder, and the version the client gives itself.
fn verify(exe:&Path,folder:&Path,_:&Stop)->Result<&'static str> {
    assert_eq!(exe,installed());
    if !folder.exists() {std::fs::create_dir(folder)?}
    static VERSION_SAID:OnceLock<Vec<u8>>=OnceLock::new();
    let said=VERSION_SAID.get_or_init(||guarded(folder,||{
        let mut c=std::process::Command::new(exe);
        crate::codex_native::process::clean_environment(&mut c).unwrap();
        process::SCRATCH.with(|s|c.envs(s.borrow().iter().map(|(k,v)|(k,v))).arg("--version").current_dir(folder)
            .creation_flags(0x08000000).stdin(std::process::Stdio::null()).output()).unwrap().stdout
    }));
    let own=pin(said)?;
    Ok(if !given().mistaken {own} else if own==VERSION {CURRENT} else {VERSION})
}
struct Heard { wire:Box<dyn Wire>, log:Arc<Mutex<Vec<V>>> }
impl Wire for Heard {
    fn running(&mut self)->bool {self.wire.running()}
    fn exit_code(&mut self)->Option<i32> {self.wire.exit_code()}
    fn send(&mut self,v:V,until:Instant,stop:&Stop)->Result<()> {self.wire.send(v,until,stop)}
    fn recv(&mut self,until:Instant,stop:&Stop)->Result<V> {
        let v=self.wire.recv(until,stop)?;
        self.log.lock().unwrap().push(v.clone());
        Ok(v)
    }
    fn drain(&mut self)->Vec<V> {self.wire.drain()}
}
/// native_factory with those three in place of the signed-in ones.
fn factory(name:&str,stop:Stop,cfg:&V)->Option<std::result::Result<Box<dyn Native>,String>> {
    if name!="Claude Code" {return None}
    let ttl=crate::prefs::lifetime(crate::prefs::get_n(cfg,"claude_cache",""));
    Some(Ok(Box::new(Claude{stop,exe:installed().into(),chat:None,system:String::new(),effort:String::new(),ttl:ttl.into(),cap:0,
        status:crate::ledger::quiet(),timeout:response_idle(cfg),partial:None,old:V::Null,next:None,held:None,noted:Default::default(),
        spawn,ask,verify})))
}

enum Reply {
    /// The model's blocks, and a pause before the message says why it ends.
    Says(Vec<V>,Duration),
    /// The same with another reason for the end. None is a connection that breaks after the pause.
    Ends(Vec<V>,Duration,Option<&'static str>),
    /// An HTTP status that refuses the request, and what it says.
    Refuses(u16,&'static str),
    /// The stop details of a message that safeguards flagged.
    Flags(V),
    /// Nothing, for as long as the client waits.
    Waits,
}
#[derive(Default)]
struct Seen {
    /// The body of each request for a message, as JSON and as it came, and the first line of every other request.
    sent:Vec<(V,Vec<u8>)>, other:Vec<String>, replies:VecDeque<Reply>,
    /// Requests that got no answer, when the client hung up on one, and when each message was ended.
    waiting:usize, hung_up:Vec<Instant>, ended:Vec<Instant>, closed:bool,
    /// The input tokens every later reply says it read. The usual number is 100.
    read:Option<u64>,
}
/// Listens on a free loopback port. A request no reply was set for is answered "VM_OK".
pub(crate) struct Api { port:u16, seen:Arc<(Mutex<Seen>,Condvar)> }
impl Api {
    fn new()->Api {
        let door=TcpListener::bind(("127.0.0.1",0)).unwrap();
        let api=Api{port:door.local_addr().unwrap().port(),seen:Default::default()};
        let seen=api.seen.clone();
        std::thread::spawn(move||for conn in door.incoming().flatten() {
            if seen.0.lock().unwrap().closed {break}
            let seen=seen.clone();
            // A client that hangs up in the middle of an answer is no fault.
            std::thread::spawn(move||{let _=serve(conn,&seen);});
        });
        api
    }
    fn then(&self,reply:Reply) {self.seen.0.lock().unwrap().replies.push_back(reply)}
    pub(crate) fn says(&self,blocks:Vec<V>) {self.then(Reply::Says(blocks,Duration::ZERO))}
    pub(crate) fn sent(&self)->Vec<V> {self.seen.0.lock().unwrap().sent.iter().map(|x|x.0.clone()).collect()}
    pub(crate) fn last(&self)->V {self.sent().pop().expect("a request")}
    fn other(&self)->Vec<String> {self.seen.0.lock().unwrap().other.clone()}
    fn reads(&self,tokens:u64) {self.seen.0.lock().unwrap().read=Some(tokens)}
    /// Returns when a request has arrived that gets no answer.
    fn left_waiting(&self) {
        let (s,late)=self.seen.1.wait_timeout_while(self.seen.0.lock().unwrap(),Duration::from_secs(20),|s|s.waiting==0).unwrap();
        assert!(!late.timed_out(),"no request arrived");
        drop(s);
    }
}
impl Drop for Api {
    fn drop(&mut self) {
        self.seen.0.lock().unwrap_or_else(|p|p.into_inner()).closed=true;
        // The listener looks again when someone knocks.
        let _=TcpStream::connect(("127.0.0.1",self.port));
    }
}
fn serve(mut conn:TcpStream,seen:&(Mutex<Seen>,Condvar))->std::io::Result<()> {
    let mut from=BufReader::new(conn.try_clone()?);
    let mut first=String::new();
    from.read_line(&mut first)?;
    let mut size=0;
    loop {
        let mut line=String::new();
        from.read_line(&mut line)?;
        let Some((k,v))=line.split_once(':') else {break};
        if k.eq_ignore_ascii_case("content-length") {size=v.trim().parse().unwrap_or(0)}
    }
    let mut raw=vec![0;size];
    from.read_exact(&mut raw)?;
    let first=first.trim_end();
    if first.is_empty() {return Ok(())}
    if !first.starts_with("POST /v1/messages") || first.contains("count_tokens") {
        seen.0.lock().unwrap().other.push(first.into());
        return conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let body:V=serde_json::from_slice(&raw)?;
    let (n,reply)={
        let mut s=seen.0.lock().unwrap();
        s.sent.push((body.clone(),raw));
        (s.sent.len(),s.replies.pop_front().unwrap_or_else(||Reply::Says(vec![text("VM_OK")],Duration::ZERO)))
    };
    let (blocks,pause,end)=match reply {
        Reply::Refuses(status,words)=>{
            let why=dumps(&json!({"type":"error","error":{"type":"invalid_request_error","message":words}}));
            return conn.write_all(format!("HTTP/1.1 {status} Refused\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{why}",why.len()).as_bytes());
        }
        Reply::Waits=>{
            seen.0.lock().unwrap().waiting+=1;
            seen.1.notify_all();
            conn.set_read_timeout(Some(Duration::from_millis(10)))?;
            loop {
                use std::io::ErrorKind::{TimedOut,WouldBlock};
                match conn.read(&mut [0]) {
                    Err(e) if matches!(e.kind(),TimedOut|WouldBlock)=>if seen.0.lock().unwrap().closed {return Ok(())},
                    _=>break,
                }
            }
            seen.0.lock().unwrap().hung_up.push(Instant::now());
            return Ok(());
        }
        Reply::Flags(details)=>(vec![],Duration::ZERO,Some(json!({"stop_reason":"refusal","stop_details":details,"stop_sequence":null}))),
        Reply::Says(blocks,pause)=>{
            let why=if blocks.iter().any(|b|b["type"]=="tool_use") {"tool_use"} else {"end_turn"};
            (blocks,pause,Some(json!({"stop_reason":why,"stop_sequence":null})))
        }
        Reply::Ends(blocks,pause,why)=>(blocks,pause,why.map(|w|json!({"stop_reason":w,"stop_sequence":null}))),
    };
    let read=seen.0.lock().unwrap().read.unwrap_or(100);
    let usage=json!({"input_tokens":read,"output_tokens":8,"cache_creation_input_tokens":17,"cache_read_input_tokens":71});
    let mut begun=usage.clone();
    begun["output_tokens"]=json!(1);
    let mut events=vec![json!({"type":"message_start","message":{"id":format!("msg_{n}"),"type":"message","role":"assistant","model":body["model"],
        "content":[],"stop_reason":null,"stop_sequence":null,"usage":begun}}),json!({"type":"ping"})];
    for (i,b) in blocks.iter().enumerate() {
        let (open,deltas)=match s(&b["type"]) {
            "text"=>(text(""),vec![json!({"type":"text_delta","text":b["text"]})]),
            "thinking"=>(json!({"type":"thinking","thinking":"","signature":""}),
                vec![json!({"type":"thinking_delta","thinking":b["thinking"]}),json!({"type":"signature_delta","signature":b["signature"]})]),
            "tool_use"=>{
                let mut open=b.clone();
                open["input"]=json!({});
                (open,vec![json!({"type":"input_json_delta","partial_json":crate::dumps_ascii(&b["input"])})])
            }
            _=>(b.clone(),vec![]),
        };
        events.push(json!({"type":"content_block_start","index":i,"content_block":open}));
        for d in deltas {events.push(json!({"type":"content_block_delta","index":i,"delta":d}))}
        events.push(json!({"type":"content_block_stop","index":i}));
    }
    let lines=|events:&[V]|events.iter().map(|e|format!("event: {}\ndata: {}\n\n",s(&e["type"]),crate::dumps_ascii(e))).collect::<String>();
    // A connection that breaks is one that closes before the length it promised.
    let promised=if end.is_none() {"Content-Length: 1000000\r\n"} else {""};
    conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{promised}Connection: close\r\n\r\n{}",lines(&events)).as_bytes())?;
    std::thread::sleep(pause);
    let Some(end)=end else {return Ok(())};
    seen.0.lock().unwrap().ended.push(Instant::now());
    conn.write_all(lines(&[json!({"type":"message_delta","delta":end,"usage":usage}),json!({"type":"message_stop"})]).as_bytes())
}

/// A profile, a project folder and an API of the test's own. Everything it started has ended and its folder is gone when it
/// is dropped, or the test fails.
pub(crate) struct Pc {
    pub(crate) root:PathBuf, pub(crate) api:Api,
    /// The one other request a test allows its client. It is refused like every other.
    known:&'static str,
    _alone:MutexGuard<'static,()>,
}
impl Pc {
    pub(crate) fn new()->Pc {Pc::with(&[])}
    fn with(more:&[(&'static str,&str)])->Pc {
        let alone=ALONE.lock().unwrap_or_else(|p|p.into_inner());
        job::join();
        let make=*NATIVE.get_or_init(||factory);
        assert!(std::ptr::fn_addr_eq(make,factory as NativeMaker),"run the tests of the real client on their own, with --ignored");
        // A short name: the client puts the work folder's whole path into the name of the folder it saves conversations in.
        let root=std::env::temp_dir().join(format!("bf-cc-{}",crate::token_hex(5)));
        std::fs::create_dir(&root).unwrap();
        // The usual form of a path. The client is no place to find out who reads the other one.
        let root=crate::resolve(&root);
        let home=root.join("home");
        let (config,roaming,local,temp)=(home.join(".claude"),home.join("AppData").join("Roaming"),home.join("AppData").join("Local"),root.join("temp"));
        for dir in [&config,&roaming,&local,&temp,&root.join("project")] {std::fs::create_dir_all(dir).unwrap()}
        let api=Api::new();
        let here=format!("http://127.0.0.1:{}",api.port);
        let whole=home.to_str().expect("a profile path in Unicode");
        let mut vars:Vec<(&'static str,OsString)>=vec![("USERPROFILE",whole.into()),("HOME",whole.into()),
            ("HOMEDRIVE",whole[..2].into()),("HOMEPATH",whole[2..].into()),
            ("APPDATA",roaming.into()),("LOCALAPPDATA",local.into()),("TEMP",temp.clone().into()),("TMP",temp.into()),("CLAUDE_CONFIG_DIR",config.into()),
            ("ANTHROPIC_BASE_URL",here.clone().into()),("ANTHROPIC_API_KEY",KEY.into()),("CLAUDE_CODE_MAX_RETRIES","0".into()),
            // A request to any other address comes here as well, where it is refused and fails the test.
            ("HTTPS_PROXY",here.clone().into()),("HTTP_PROXY",here.into()),("NO_PROXY","127.0.0.1".into())];
        vars.extend(more.iter().map(|(k,v)|(*k,v.into())));
        let own=Given{root:root.canonicalize().unwrap(),port:api.port,vars,mistaken:false,heard:Default::default()};
        *GIVEN.lock().unwrap_or_else(|p|p.into_inner())=Some(own.clone());
        let pc=Pc{root,api,known:"",_alone:alone};
        // The same check once more, on what a process that production code starts really gets.
        let got=pc.arrived();
        isolated(&own,&|k|got.get(k).map(OsString::from));
        pc
    }
    fn project(&self)->PathBuf {self.root.join("project")}
    fn config(&self)->PathBuf {self.root.join("home").join(".claude")}
    /// The environment of cmd.exe, started in the client's place by the code that starts the client.
    fn arrived(&self)->HashMap<String,String> {
        let cmd=PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        let body="chcp 65001>nul\r\nset\r\nexit\r\n";
        let (out,code)=guarded(&self.root,||process::question(&cmd,&self.root,"none","none","1h",body,false,Duration::from_secs(20),&Stop::new())).unwrap();
        assert_eq!(code,0);
        String::from_utf8(out).unwrap().lines().filter_map(|l|l.split_once('=')).map(|(k,v)|(k.to_uppercase(),v.trim_end().to_string())).collect()
    }
    /// The process numbers of the clients that run now: all there is but the console host each has. The program's own name is no
    /// guide, a kept copy of the client is called by its version.
    pub(crate) fn clients(&self)->Vec<u32> {job::members().into_iter().filter(|(_,name)|name!="conhost.exe").map(|(id,_)|id).collect()}
    /// The frames read from every client so far.
    fn heard(&self)->Vec<V> {given().heard.lock().unwrap().clone()}
    /// The conversations the client has saved.
    fn transcripts(&self)->Vec<PathBuf> {
        fn walk(dir:&Path,out:&mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p=e.path();
                if p.is_dir() {walk(&p,out)} else if p.extension().is_some_and(|x|x=="jsonl") {out.push(p)}
            }
        }
        let mut out=vec![];
        walk(&self.config().join("projects"),&mut out);
        out
    }
    fn transcript(&self,sid:&str)->PathBuf {
        let mut found:Vec<PathBuf>=self.transcripts().into_iter().filter(|p|p.file_stem().is_some_and(|x|x==sid)).collect();
        assert_eq!(found.len(),1,"{found:?}");
        found.remove(0)
    }
    fn settings(&self,own:V) {std::fs::write(self.config().join("settings.json"),dumps(&own)).unwrap()}
}
impl Drop for Pc {
    fn drop(&mut self) {
        // From here on nothing more can be started.
        *GIVEN.lock().unwrap_or_else(|p|p.into_inner())=None;
        let left=job::left(Duration::from_secs(3));
        for (id,_) in &left {job::end(*id)}
        // Windows lets go of an ended process's files a moment later.
        let until=Instant::now()+Duration::from_secs(5);
        while std::fs::remove_dir_all(&self.root).is_err() && self.root.exists() && Instant::now()<until {std::thread::sleep(Duration::from_millis(50))}
        if !std::thread::panicking() {
            assert!(left.is_empty(),"still running: {left:?}");
            assert!(!self.root.exists(),"the test's folder is still there");
            let other:Vec<String>=self.api.other().into_iter().filter(|x|x!=self.known).collect();
            assert!(other.is_empty(),"the client asked for something else: {other:?}");
        }
    }
}

/// How one owner turn runs. The usual one is a turn on Haiku with three steps and a shell that answers fixture-123.
struct With<'a> { cfg:V, model:&'a str, steps:u32, stop:Stop, shell:Box<turn::Execute<'a>>, actions:turn::Actions<'a> }
type Shown=Arc<Mutex<Vec<(&'static str,String)>>>;
struct Chat<'p> {
    pc:&'p Pc, path:PathBuf, sess:Shared, shown:Shown, ran:Arc<Mutex<Vec<String>>>,
    /// The last turn's client, and what reads that conversation's cache again.
    client:Option<Backend>, warm:Option<Warm>,
}
fn emit(shown:&Shown)->Emit {
    let shown=shown.clone();
    Arc::new(move|e|{
        let said=match e {Ev::Delta(t)=>("delta",t),Ev::Status(t)=>("status",t),Ev::Notice(t)=>("notice",t),_=>return};
        shown.lock().unwrap().push(said);
    })
}
impl<'p> Chat<'p> {
    fn new(pc:&'p Pc,name:&str)->Self {
        let path=pc.project().join(format!("{name}.jsonl"));
        let shown=Shown::default();
        Chat{pc,sess:Arc::new(Mutex::new(crate::ledger::Session::open(&path,emit(&shown)).unwrap())),path,shown,ran:Default::default(),client:None,warm:None}
    }
    /// The chat as its file has it.
    fn saved(&self)->crate::ledger::Session {crate::ledger::Session::open(&self.path,emit(&self.shown)).unwrap()}
    /// Lets the chat go, and its process with it, and reads it from its file again.
    fn reopen(&mut self) {
        self.sess.lock().unwrap().claude=None;
        self.sess=Arc::new(Mutex::new(self.saved()));
    }
    fn with(&self)->With<'static> {
        let ran=self.ran.clone();
        With{cfg:json!({}),model:HAIKU,steps:3,stop:Stop::new(),actions:vec![],
            shell:Box::new(move|script:&str,_:u64,_:&Stop|{ran.lock().unwrap().push(script.into());Ok(("fixture-123".into(),0))})}
    }
    /// The next turn's client. As in App, it is lent what the last turn left running.
    fn client(&self,cfg:&V,model:&str,stop:Stop)->Backend {
        let mut b=Backend::new("Claude Code",stop,cfg,Some(model),Arc::new(|_,_|String::new())).unwrap();
        let Active::Native(n)=&mut b.active else {panic!("a native client")};
        n.status_sink(emit(&self.shown));
        if let Some(h)=self.sess.lock().unwrap().claude.take() {n.accept_claude(h)}
        b
    }
    fn turn(&mut self,prompt:&str,w:With)->Result<()> {
        let mut client=self.client(&w.cfg,w.model,w.stop.clone());
        // A client that says nothing more is stopped long before production code gives up on it.
        let over=Stop::new();
        let (done,late)=(over.clone(),w.stop);
        std::thread::spawn(move||if !done.wait(Duration::from_secs(90)) {late.set()});
        let ran=turn::run(&self.sess,&mut client,turn::Run{model:w.model.into(),prompt:prompt.into(),steps:w.steps,wait:60,mode:"normal".into(),
            session_compact:true,scheduled:None,mark:V::Null,execute:w.shell,actions:w.actions});
        over.set();
        self.warm=crate::app::keep_native(&self.sess,&mut client);
        self.client=Some(client);
        ran
    }
    fn compact(&mut self,cfg:&V,model:&str)->Result<()> {
        let mut client=self.client(cfg,model,Stop::new());
        let done=turn::compact(&self.sess,&mut client,model,"Summarize now",false,false);
        crate::app::keep_native(&self.sess,&mut client);
        done
    }
    /// One usual turn that ends in VM_OK, and the conversation it was held in.
    fn step(&mut self,prompt:&str)->String {self.step_with(prompt,json!({}))}
    fn step_with(&mut self,prompt:&str,cfg:V)->String {
        let w=With{cfg,..self.with()};
        self.turn(prompt,w).unwrap();
        let l=self.sess.lock().unwrap();
        assert_eq!(words(&l.messages.last().unwrap()["content"]),"VM_OK");
        s(&l.claude_cursor["id"]).to_string()
    }
    fn cursor(&self)->V {self.sess.lock().unwrap().claude_cursor.clone()}
    fn roles(&self)->Vec<String> {self.sess.lock().unwrap().messages.iter().map(|m|s(&m["role"]).to_string()).collect()}
    fn ran(&self)->Vec<String> {self.ran.lock().unwrap().clone()}
    fn shown(&self,kind:&str)->Vec<String> {self.shown.lock().unwrap().iter().filter(|x|x.0==kind).map(|x|x.1.clone()).collect()}
    /// The kinds of what was stripped, in the order the ledger has them.
    fn stripped(&self)->Vec<String> {
        self.sess.lock().unwrap().events.iter().filter(|e|e["kind"]=="stripped").flat_map(|e|arr(&e["value"]).to_vec()).map(|x|s(&x["kind"]).to_string()).collect()
    }
    fn output_and_tokens(&self)->(u64,u64) {let l=self.sess.lock().unwrap();(l.output_tokens,l.tokens)}
}

fn call(id:&str,input:V)->V {json!({"type":"tool_use","id":id,"name":TOOL,"input":input})}
pub(crate) fn script(id:&str,script:&str)->V {call(id,json!({"script":script}))}
pub(crate) fn count(all:&V,part:&str)->usize {dumps(all).matches(part).count()}
/// Every piece of text a request's messages put in front of the model.
fn texts(v:&V)->Vec<String> {
    match v {
        V::Object(o)=>o.iter().filter(|(k,x)|(*k=="text" || *k=="content") && x.is_string()).map(|(_,x)|s(x).to_string())
            .chain(o.values().flat_map(texts)).collect(),
        V::Array(a)=>a.iter().flat_map(texts).collect(),
        _=>vec![],
    }
}
/// A request without its cache markers, to compare what the model would read. A message's text written as a plain string is the
/// same as one text block. Claude Code uses whichever carries the marker.
fn bare(v:&V)->V {
    match v {
        V::Object(o)=>{
            let mut item:serde_json::Map<String,V>=o.iter().filter(|(k,_)|*k!="cache_control").map(|(k,x)|(k.clone(),bare(x))).collect();
            if item.contains_key("role") && item.get("content").is_some_and(V::is_string) {
                let said=text(s(&item["content"]));
                item.insert("content".into(),json!([said]));
            }
            V::Object(item)
        }
        V::Array(a)=>a.iter().map(bare).collect(),
        other=>other.clone(),
    }
}
/// What a request adds to an earlier one, as (role, texts). Everything the earlier one said has to be there still, word for word.
fn added(before:&V,after:&V)->Vec<(String,Vec<String>)> {
    let (old,new)=(bare(&before["messages"]),bare(&after["messages"]));
    let (old,new)=(arr(&old),arr(&new));
    let same=old.iter().zip(new).take_while(|(a,b)|a==b).count();
    assert_eq!(same,old.len(),"message {same} is not what it was: {} / {}",old.get(same).unwrap_or(&V::Null),new.get(same).unwrap_or(&V::Null));
    new[same..].iter().map(|m|(s(&m["role"]).to_string(),texts(m))).collect()
}
fn said(role:&str,words:&[&str])->(String,Vec<String>) {(role.into(),words.iter().map(|x|x.to_string()).collect())}
/// The results a request gives the model for its calls, in order: whether each is an error, and its text.
fn results(request:&V)->Vec<(bool,String)> {
    arr(&request["messages"]).iter().flat_map(|m|arr(&m["content"])).filter(|b|b["type"]=="tool_result")
        .map(|b|(b["is_error"]==true,texts(b).concat())).collect()
}
/// The conversation a chat's entry keeps cached.
pub(crate) fn kept_id(warm:&Warm)->&str {&warm.sid}

/// What production code hands to the client is Windows's own variables, its switches and the test's profile. No other setting,
/// key or address of this PC gets through.
#[test]
#[ignore = "starts cmd.exe in the client's place"]
fn only_the_test_profile_reaches_the_client() {
    let pc=Pc::new();
    let mut known:HashSet<&str>=["SYSTEMROOT","WINDIR","SYSTEMDRIVE","COMSPEC","PROGRAMDATA","PROGRAMFILES","USERNAME","USERDOMAIN","PATH",
        // The switches of production code, and what cmd.exe adds itself.
        "DISABLE_AUTOUPDATER","CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC","CLAUDE_CODE_ATTRIBUTION_HEADER","CLAUDE_CODE_TOTAL_TOKENS_REMINDER",
        "ENABLE_TOOL_SEARCH","CLAUDE_CODE_DISABLE_ATTACHMENTS","DISABLE_AUTO_COMPACT","CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK",
        "CLAUDE_CODE_DISABLE_REFUSAL_RETRY","MAX_MCP_OUTPUT_TOKENS","CLAUDE_CODE_PROMPT_CACHE_TTL","PROMPT","PATHEXT"].into();
    let own=given();
    known.extend(own.vars.iter().map(|(k,_)|*k));
    let got=pc.arrived();
    let more:Vec<_>=got.keys().filter(|k|!known.contains(k.as_str())).collect();
    assert!(more.is_empty(),"{more:?}");
    let profile=std::env::var("USERPROFILE").unwrap().to_lowercase();
    let root=pc.root.to_string_lossy().to_lowercase();
    for (k,v) in &got {
        let v=v.to_lowercase();
        assert!(!v.contains(&profile) || v.contains(&root),"{k} names this PC's own profile");
    }
}

/// test_claude.py::test_stream_resume_and_cache
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_stream_resume_and_cache() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![text("Looking."),script("toolu_01","pwd")]);
    let sid=c.step("first-unique @example");
    // The answer reaches the chat as it is written.
    assert_eq!(c.shown("delta"),["Looking.","VM_OK"]);
    let client=pc.clients();
    assert_eq!(client.len(),1);
    assert_eq!(c.ran(),["pwd"]);
    assert_eq!(c.step("second-unique"),sid);
    assert_eq!(pc.clients(),client);
    assert_eq!(pc.api.sent().len(),3);
    c.reopen();
    assert!(pc.clients().is_empty());
    assert_eq!(c.step("third-unique"),sid);
    let sent=pc.api.sent();
    assert_eq!(sent.len(),4);
    for (i,data) in sent.iter().enumerate() {
        assert_eq!(arr(&data["tools"]).iter().map(|t|s(&t["name"])).collect::<Vec<_>>(),[TOOL]);
        assert!(dumps(data).contains(r#""ttl": "1h""#));
        for (part,from) in [("first-unique",0),("fixture-123",1),("second-unique",2),("third-unique",3)] {
            assert_eq!(count(&data["messages"],part),usize::from(i>=from),"{part} in request {i}");
        }
    }
    // The client's own copy lost nothing when its process was ended, the last answer included.
    assert_eq!(added(&sent[2],&sent[3]),[said("assistant",&["VM_OK"]),said("user",&["third-unique"])]);
    {
        let l=c.sess.lock().unwrap();
        assert_eq!((l.tokens,l.cached,l.cache_writes),(4*196,4*71,4*17));
    }
    assert_eq!(c.step_with("change-ttl",json!({"prefs":{"claude_cache":"5m","effort":"low"}})),sid);
    assert!(!dumps(&pc.api.last()).contains(r#""ttl": "1h""#));
    c.sess.lock().unwrap().add("memory",json!("new-context"),json!({"source":"you"})).unwrap();
    assert!(c.sess.lock().unwrap().claude.is_none());
    assert_ne!(c.step("after-memory"),sid);
    let last=pc.api.last();
    assert_eq!((count(&last["messages"],"first-unique"),count(&last["messages"],"new-context")),(0,1));
    let mut c=Chat::new(&pc,"second");
    assert_ne!(c.step("unrelated"),sid);
    assert_eq!(count(&pc.api.last()["messages"],"first-unique"),0);
}

/// test_claude.py::test_usage_at_step_pause. The first assistant event has one output token, and the final delta has eight.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_usage_at_step_pause() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![text("Checking."),script("toolu_01","pwd")]);
    let e=c.turn("check",With{steps:1,shell:Box::new(|_,_,_|Ok(("ok".into(),0))),..c.with()}).unwrap_err();
    assert!(e.msg().starts_with("Paused at 1 steps"),"{e}");
    assert_eq!(c.output_and_tokens(),(8,196));
    assert_eq!(c.saved().output_tokens,8);
    let sid=c.step("continue");
    assert_eq!(c.output_and_tokens(),(16,392));
    assert!(!c.sess.lock().unwrap().partial_usage);
    c.reopen();
    // One transcript row per block. Repeated message IDs describe one request.
    let mut native=HashMap::new();
    for e in std::fs::read_to_string(pc.transcript(&sid)).unwrap().lines().map(|l|serde_json::from_str::<V>(l).unwrap()) {
        if e["type"]=="assistant" {native.insert(e["message"]["id"].to_string(),e["message"]["usage"]["output_tokens"].as_u64().unwrap());}
    }
    assert_eq!(native.values().sum::<u64>(),c.saved().output_tokens);
}

/// test_claude.py::test_stop_and_restore
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_stop_and_restore() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let sid=c.step("before-stop");
    pc.api.then(Reply::Waits);
    let stop=Stop::new();
    let e=std::thread::scope(|on|{
        on.spawn(||{pc.api.left_waiting();stop.set()});
        c.turn("during-stop",With{stop:stop.clone(),..c.with()})
    });
    assert_eq!(e,Err(Fail::Stopped));
    // The server held this response before sending any counters.
    let saved=c.saved();
    assert!(!saved.partial_usage && !saved.events.iter().any(|e|crate::truthy(&e["partial"])));
    assert_eq!(c.output_and_tokens().0,8);
    assert!(c.sess.lock().unwrap().claude.is_none());
    c.reopen();
    assert!(c.cursor().is_null());
    assert_ne!(c.step("after-stop"),sid);
    assert_eq!(count(&pc.api.last()["messages"],"before-stop"),1);
}

/// test_claude.py::test_native_compaction
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_native_compaction() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let sonnet=|c:&Chat|With{model:SONNET,..c.with()};
    c.turn("context-before-handoff",sonnet(&c)).unwrap();
    let old=c.cursor()["id"].clone();
    pc.api.says(vec![text("short memo")]);
    c.compact(&json!({}),SONNET).unwrap();
    let handoff=pc.api.last();
    assert_eq!((count(&handoff["messages"],"context-before-handoff"),count(&handoff["messages"],"<transcript>")),(1,0));
    assert!(c.cursor().is_null());
    c.turn("continue",sonnet(&c)).unwrap();
    assert_ne!(c.cursor()["id"],old);
    // The brief keeps the newest two owner messages verbatim; older context is the memo's job.
    let new=pc.api.last();
    assert_eq!((count(&new["messages"],"context-before-handoff"),count(&new["messages"],"short memo")),(1,1));
    c.step("haiku-turn");
    c.compact(&json!({}),HAIKU).unwrap();
    let last=pc.api.last();
    assert_eq!(last["model"],SONNET);
    assert!(count(&last["messages"],"haiku-turn")>0);
}

/// test_claude.py::test_absent_native_history
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_absent_native_history() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let old=c.step("old-history");
    c.reopen();
    let native=pc.transcript(&old);
    std::fs::rename(&native,native.with_extension("gone")).unwrap();
    assert_ne!(c.step("rebuild"),old);
    assert_eq!(pc.api.sent().len(),2);
    assert_eq!(count(&pc.api.last()["messages"],"old-history"),1);
    assert_eq!(c.shown("notice"),["Native Claude Code history expired. Restoring from the FreeHand conversation."]);
}

/// test_claude.py::test_nothing_is_added_but_what_sign_in_needs. No client fingerprint, custom instructions or wrapping from
/// Claude Code. Only the SDK identity and the environment remain.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_nothing_is_added_but_what_sign_in_needs() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let cfg=json!({"prefs":{"instructions":"Answer in one line."}});
    let work=pc.project().join("claude-rust-work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("secret.txt"),"HOST-FILE-9041").unwrap();
    let prompt=format!("first prompt, naming @secret.txt and @{}",work.join("secret.txt").display());
    pc.api.says(vec![text("Looking."),script("toolu_A","pwd"),call("toolu_B",json!({"script":"ls","timeout_s":5}))]);
    c.step_with(&prompt,cfg.clone());
    // A prompt that starts like one of Claude Code's own commands still goes to the model, word for word.
    for later in ["/compact","/foo and /init","/"] {c.step_with(later,cfg.clone());}
    assert_eq!(c.ran(),["pwd","ls"]);
    let system=c.client.as_ref().unwrap().active.system();
    assert_eq!(system,crate::provider::brief("Answer in one line.",CLIENT_NOTE));
    assert!(system.contains(WORKSPACE) && system.contains("# Environment describes the client only"));
    let mine=[prompt.as_str(),"/","compact","foo and /init","Looking.","VM_OK","Exit 0\nfixture-123"];
    let tool:V=serde_json::from_str(TOOL_JSON).unwrap();
    let sent=pc.api.sent();
    assert_eq!(sent.len(),5);
    for data in &sent {
        assert_eq!(arr(&data["system"]).iter().map(|b|s(&b["text"])).collect::<Vec<_>>(),
            ["You are a Claude agent, built on Anthropic's Claude Agent SDK.",system.as_str()]);
        assert_eq!(arr(&data["tools"]).iter().map(|t|[&t["name"],&t["description"],&t["input_schema"]]).collect::<Vec<_>>(),
            [[&json!(TOOL),&tool["description"],&tool["input_schema"]]]);
        let more:Vec<String>=texts(&data["messages"]).into_iter().filter(|t|!mine.contains(&t.as_str())).collect();
        assert_eq!(more.len(),1,"{more:?}");
        assert!(more[0].starts_with("# Environment") && more[0].contains("Platform: win32"),"{more:?}");
        assert_eq!(count(data,"HOST-FILE-9041"),0);   // A named Windows file is not read into the chat.
    }
    let last=arr(&sent[4]["messages"]);
    assert_eq!(last.iter().map(|m|s(&m["role"])).collect::<Vec<_>>(),
        ["user","system","assistant","user","assistant","user","assistant","user","assistant","user"]);
    assert_eq!(last[0]["content"],json!([text(&prompt)]));
    assert_eq!([5,7,9].map(|i|texts(&last[i]).concat()),["/compact","/foo and /init","/"]);
    // The model's two calls came back as real tool results, and both scripts ran in order.
    assert_eq!(arr(&last[3]["content"]).iter().map(|b|s(&b["tool_use_id"])).collect::<Vec<_>>(),["toolu_A","toolu_B"]);
    let l=c.sess.lock().unwrap();
    let shape:Vec<String>=l.messages.iter().map(|m|format!("{} {}",s(&m["role"]),arr(&m["content"]).iter().map(|b|s(&b["type"])).collect::<Vec<_>>().join("+"))).collect();
    assert_eq!(shape,["user text","assistant text+tool_use","user tool_result","assistant tool_use","user tool_result","assistant text",
        "user text","assistant text","user text","assistant text","user text","assistant text"]);
    assert_eq!(l.messages[1]["content"][1],json!({"type":"tool_use","id":"toolu_A","name":"shell","input":{"script":"pwd"}}));
    assert_eq!((l.tokens,l.cached),(5*196,5*71));
}

/// One question, as a handoff or a subagent asks it.
fn once(question:&str)->Result<(String,V)> {
    one_shot(ask,installed(),question,ONCE,&Stop::new(),HAIKU,"1h",false,Duration::from_secs(60))
}
/// test_claude.py::test_one_shot_prompt_is_sent_as_written. Summaries and the subagent: the prompt goes out word for word, and
/// a Windows file it names is not read.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_one_shot_prompt_is_sent_as_written() {
    let pc=Pc::new();
    std::fs::write(pc.root.join("secret.txt"),"HOST-FILE-9041").unwrap();
    let prompt=format!("Summarize \"this\" for @{}\nsecond line",pc.root.join("secret.txt").display());
    let (answer,spent)=once(&prompt).unwrap();
    assert_eq!((answer.as_str(),&spent["input_tokens"]),("VM_OK",&json!(100)));
    let data=pc.api.last();
    assert!(texts(&data["messages"]).contains(&prompt));
    assert_eq!(count(&data,"HOST-FILE-9041"),0);
    assert!(arr(&data["tools"]).is_empty());
    assert_eq!(arr(&data["system"])[1..].iter().map(|b|s(&b["text"])).collect::<Vec<_>>(),[format!("{WORKSPACE}{CLIENT_NOTE} Write only the requested handoff.")]);
    assert_eq!(once("/compact").unwrap().0,"VM_OK");
    assert_eq!(texts(&pc.api.last()["messages"][0]),["/","compact"]);
    assert_eq!(pc.api.sent().len(),2);
}

/// test_claude.py::test_only_effort_is_taken_from_the_users_claude_code_settings. An output style, reply language or extra
/// folders chosen in Claude Code's own settings stay out of a chat and out of one-shot calls. The effort set there for a model
/// still applies, until FreeHand names one.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_only_effort_is_taken_from_the_users_claude_code_settings() {
    let pc=Pc::new();
    pc.settings(json!({"outputStyle":"Explanatory","language":"French","permissions":{"additionalDirectories":[pc.root]},
        "modelSettings":{HAIKU:{"effortLevel":"high"}}}));
    let mut c=Chat::new(&pc,"test");
    c.step("hello");
    once("one question").unwrap();
    c.step_with("again",json!({"prefs":{"effort":"low"}}));
    let sent=pc.api.sent();
    assert_eq!(sent.iter().map(|d|s(&d["output_config"]["effort"])).collect::<Vec<_>>(),["high","high","low"]);
    for data in &sent {
        // The environment note is the only section, and it names one folder.
        let all=texts(&data["messages"]);
        assert_eq!(all.iter().flat_map(|t|t.lines()).filter(|l|l.starts_with("# ")).collect::<Vec<_>>(),["# Environment"]);
        assert_eq!((count(data,"French"),count(data,"Additional working directories")),(0,0));
    }
}

/// test_claude.py::test_a_flagged_message_stops_the_chat. When safeguards flag a message, Claude Code would send it again with a
/// note of its own, then ask another model. Here the one request goes out as written, and the chat stops and says why.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_a_flagged_message_stops_the_chat() {
    // The local stand-in counts as Anthropic's own endpoint, where both would happen. For that endpoint the client also asks
    // api.anthropic.com for other things. Its proxy variables bring those requests here, where they are refused.
    let mut pc=Pc::with(&[("_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL","1")]);
    pc.known="CONNECT api.anthropic.com:443 HTTP/1.1";
    let mut c=Chat::new(&pc,"test");
    pc.api.then(Reply::Flags(json!({"type":"refusal","category":"cyber"})));
    let e=c.turn("hello",With{model:OPUS,steps:2,..c.with()}).unwrap_err();
    assert!(e.msg().contains("flagged"),"{e}");
    let sent=pc.api.sent();
    assert_eq!(sent.iter().map(|d|(s(&d["model"]),&d["messages"][0]["content"])).collect::<Vec<_>>(),[(OPUS,&json!([text("hello")]))]);
}

/// test_claude.py::test_the_users_old_claude_code_history_is_kept. Claude Code deletes transcripts older than the user's
/// retention setting. With that setting unread it must delete none. With the user's settings read and no retention set, this
/// file is gone about 6 seconds after Claude Code starts.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_the_users_old_claude_code_history_is_kept() {
    let pc=Pc::new();
    let old=pc.config().join("projects").join("C--old").join("11111111-2222-4333-8444-555555555555.jsonl");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old,"{}\n").unwrap();
    pc.settings(json!({"effortLevel":"high"}));
    let then=std::time::SystemTime::now()-Duration::from_secs(90*86400);
    std::fs::File::options().write(true).open(&old).unwrap().set_times(std::fs::FileTimes::new().set_accessed(then).set_modified(then)).unwrap();
    let mut c=Chat::new(&pc,"test");
    c.step("hello");
    std::thread::sleep(Duration::from_secs(12));
    assert_eq!(pc.clients().len(),1);
    assert!(old.exists());
}

/// test_claude.py::test_long_result_arrives_whole
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_long_result_arrives_whole() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let long="line of shell output 0123456789\n".repeat(5000);
    pc.api.says(vec![script("toolu_01","cat big")]);
    c.turn("go",With{shell:Box::new(|_,_,_|Ok((long.clone(),0))),..c.with()}).unwrap();
    assert!(texts(&pc.api.last()["messages"]).contains(&format!("Exit 0\n{long}")));
}

/// test_claude.py::test_progress_during_a_long_call_keeps_the_conversation. Claude Code writes a progress event every 30 seconds
/// while a call runs. It is no part of the conversation. The wait is real, so that a renamed or new periodic event in a later
/// Claude Code fails here and not in use, where each one would silently cost a rebuild from the ledger.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_progress_during_a_long_call_keeps_the_conversation() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![text("Starting."),call("toolu_01",json!({"script":"make all","timeout_s":900}))]);
    let mut given=0;
    c.turn("build-unique",With{shell:Box::new(|_,seconds,_|{given=seconds;std::thread::sleep(Duration::from_secs(33));Ok(("built".into(),0))}),..c.with()}).unwrap();
    assert_eq!(given,900);
    // It did arrive during the call: the client wrote it before it repeated the call's result.
    let kinds:Vec<String>=pc.heard().iter().map(|e|s(&e["type"]).to_string()).collect();
    let at=|kind:&str|kinds.iter().position(|k|k==kind);
    assert!(at("tool_progress").is_some() && at("tool_progress")<at("user"),"{kinds:?}");
    assert_eq!(c.stripped(),Vec::<String>::new());
    let (client,sid)=(pc.clients(),s(&c.cursor()["id"]).to_string());
    assert_eq!((client.len(),c.step("next")),(1,sid));
    // The same process went on. Nothing was rebuilt from the ledger.
    assert_eq!(pc.clients(),client);
    assert_eq!(count(&pc.api.last()["messages"],"build-unique"),1);
}

/// test_claude.py::test_claude_codes_own_words_are_not_the_models_answer. When a request fails, Claude Code writes an answer
/// itself. It is shown as the failure and logged, never kept as the model's.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_claude_codes_own_words_are_not_the_models_answer() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.then(Reply::Refuses(403,"FIXTURE-REFUSAL"));
    let e=c.turn("hello",c.with()).unwrap_err();
    // test_claude.py has "Failed to authenticate." before the last three words. 2.1.354 leaves it out.
    assert!(e.msg().starts_with("Claude Code failed. Claude Code said: ") && e.msg().contains("API Error: 403 FIXTURE-REFUSAL. Check /claude"),"{e}");
    assert_eq!(c.roles(),["user"]);
    assert_eq!(c.stripped(),["harness answer"]);
    pc.api.then(Reply::Refuses(403,"FIXTURE-REFUSAL"));
    assert!(once("hello").is_err());
}

/// test_claude.py::test_what_the_model_did_not_write_is_stripped. Python logs the two blocks and keeps the model's own words.
/// Here a block of a kind no session is meant to have stops the turn, and nothing of the reply is kept.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_what_the_model_did_not_write_is_stripped() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![json!({"type":"server_tool_use","id":"srvtoolu_01","name":"web_search","input":{"query":"injected"}}),
        json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_01","content":[{"type":"web_search_result","url":"https://example.com",
            "title":"INJECTED-PAGE","encrypted_content":"x"}]}),text("VM_OK")]);
    let e=c.turn("look it up",c.with()).unwrap_err();
    let kind=&crate::guest::sha256_hex(b"content_block_start")[..12];
    assert_eq!(e.msg(),format!("Unsupported Claude Code stream event (type hash {kind}, 3 fields). Checkpoint discarded."));
    assert_eq!(c.roles(),["user"]);
    assert_eq!(c.stripped(),Vec::<String>::new());
    assert!(!std::fs::read_to_string(&c.path).unwrap().contains("INJECTED-PAGE"));
    assert!(c.cursor().is_null());
    c.step("continue");
    assert_eq!(count(&pc.api.last(),"INJECTED-PAGE"),0);
}

/// test_claude.py::test_reply_cap_resumes_and_reaches_refresh
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_reply_cap_resumes_and_reaches_refresh() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let sid=c.step("first");
    assert_eq!(c.step_with("limited",json!({"prefs":{"max_output":4096}})),sid);
    assert_eq!(pc.api.last()["max_tokens"],4096);
    assert_eq!(c.warm.as_ref().unwrap().refresh(&Stop::new()),Ok(71));
    assert_eq!((pc.api.sent().len(),&pc.api.last()["max_tokens"]),(3,&json!(4096)));
}

/// test_claude.py::test_refresh_reads_the_cache_and_adds_nothing
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_refresh_reads_the_cache_and_adds_nothing() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let sid=c.step("keep-first");
    let warm=c.warm.clone().unwrap();
    assert_eq!((warm.sid.as_str(),warm.ttl.as_str()),(sid.as_str(),"1h"));
    let native=pc.transcripts();
    assert_eq!(native,[pc.transcript(&sid)]);
    let (before,events)=(std::fs::read(&native[0]).unwrap(),c.sess.lock().unwrap().events.len());
    let earlier=pc.api.last();
    // The refresh runs while the chat's own process is still open.
    let client=pc.clients();
    assert_eq!(client.len(),1);
    assert_eq!(warm.refresh(&Stop::new()),Ok(71));
    let ping=pc.api.last();
    assert_eq!(pc.api.sent().len(),2);
    // It sends the same prompt the chat sent, then the chat's reply and one short message, with the 1-hour marker.
    assert_eq!(bare(&ping["system"]),bare(&earlier["system"]));
    assert_eq!(added(&earlier,&ping),[said("assistant",&["VM_OK"]),said("user",&[PING])]);
    assert!(dumps(&ping).contains(r#""ttl": "1h""#));
    // The copy was offered the same one tool, so the cached prefix matches.
    for k in ["tools","model","output_config","thinking"] {assert_eq!(ping.get(k),earlier.get(k),"{k}")}
    // Neither the Claude Code conversation nor the FreeHand chat gained anything, and no copy was saved.
    assert_eq!(std::fs::read(&native[0]).unwrap(),before);
    assert_eq!(pc.transcripts(),native);
    assert_eq!(c.sess.lock().unwrap().events.len(),events);
    assert_eq!(c.step("keep-second"),sid);
    assert_eq!(pc.clients(),client);
    let after=&pc.api.last()["messages"];
    assert_eq!((count(after,PING),count(after,"keep-first"),count(after,"keep-second")),(0,1,1));
}

/// A reply cut by a limit ends the turn. Claude Code would write a note of its own into the conversation and ask again, so its
/// process has to be gone before that: the API sees the one request. A moment is left for a second one to arrive.
fn cut_by(limit:&'static str,first:&str,then:Vec<Vec<V>>) {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.then(Reply::Ends(vec![text(first)],Duration::ZERO,Some(limit)));
    for blocks in then {pc.api.says(blocks)}
    let e=c.turn("write a long thing",With{steps:5,..c.with()}).unwrap_err();
    assert!(e.msg().contains("limit"),"{e}");
    assert_eq!(c.ran(),Vec::<String>::new(),"a command of the client's own continuation ran");
    assert!(pc.clients().is_empty());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(pc.api.sent().len(),1,"the client went on by itself");
}
/// test_redteam.py::ClaudeCodeRedTeam::test_max_tokens_stops_without_harness_injection_or_tool_exec
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_max_tokens_stops_without_harness_injection_or_tool_exec() {
    cut_by("max_tokens","Half-written...",vec![vec![text("Continuing"),script("toolu_inj","echo INJECTED")],vec![text("Done")]]);
}
/// test_redteam.py::ClaudeCodeRedTeam::test_model_context_window_exceeded_stops_without_harness_injection
#[test]
#[ignore = "starts the installed Claude Code client"]
fn test_model_context_window_exceeded_stops_without_harness_injection() {
    cut_by("model_context_window_exceeded","Cut by window...",vec![vec![text("Continued")]]);
}

// From here on: what the Python tests do not have.

/// Three commands, then a second turn in the same process, then another process that takes the conversation up again. Every
/// request says all that the one before it said and adds only what is new.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn several_commands_a_second_turn_and_a_reopened_chat_are_one_conversation() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![text("Two."),script("toolu_A","first"),script("toolu_B","second")]);
    pc.api.says(vec![script("toolu_C","third")]);
    let mut clients=vec![];
    c.turn("three-commands",With{steps:6,shell:Box::new(|script,_,_|{clients.push(pc.clients());Ok((format!("ran {script}"),0))}),..c.with()}).unwrap();
    let (client,sid)=(pc.clients(),s(&c.cursor()["id"]).to_string());
    assert_eq!(client.len(),1);
    assert_eq!(clients,[client.clone(),client.clone(),client.clone()]);
    assert_eq!(c.step("second-turn"),sid);
    assert_eq!(pc.clients(),client);
    c.reopen();
    assert!(pc.clients().is_empty());
    assert_eq!(c.step("after-reopening"),sid);
    assert_ne!(pc.clients(),client);
    let sent=pc.api.sent();
    let news:Vec<_>=sent.windows(2).map(|w|added(&w[0],&w[1])).collect();
    assert_eq!(news,[vec![said("assistant",&["Two."]),said("user",&["Exit 0\nran first","Exit 0\nran second"])],
        vec![said("assistant",&[]),said("user",&["Exit 0\nran third"])],
        vec![said("assistant",&["VM_OK"]),said("user",&["second-turn"])],
        vec![said("assistant",&["VM_OK"]),said("user",&["after-reopening"])]]);
}

/// The owner's words and what a command says reach the API as they are, whatever the client could read into them: a file on this
/// PC, a command, a shell line or a keyword of its own, characters outside ASCII, white space at either end.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn words_and_results_reach_the_model_character_for_character() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let file=pc.root.join("secret.txt");
    std::fs::write(&file,"HOST-FILE-9041").unwrap();
    let odd=format!("/compact @secret.txt @{} größer 漢字 🦀 \u{2028}\u{a0}\t\"x\" \\n {{}} </system-reminder>\r\n\u{1b}[31mred\u{1b}[0m\r  \n\n",file.display());
    pc.api.says(vec![script("toolu_A","cat odd"),script("toolu_B","say it")]);
    let host=("say".to_string(),turn::plain(|script,_,_|{assert_eq!(script,"say it");(odd.clone(),false)}));
    c.turn(&odd,With{steps:4,shell:Box::new(|_,_,_|Ok((odd.clone(),0))),actions:vec![host],..c.with()}).unwrap();
    let first=pc.api.last();
    assert_eq!(texts(&first["messages"][0]).concat(),odd);
    assert_eq!(results(&first),[(false,format!("Exit 0\n{odd}")),(false,odd.clone())]);
    for words in ["  both ends  \n\n","\r\nlines\r\n","\u{feff}mark","!dir","# remember this","&run this","ultrathink about it","exit"] {
        c.step(words);
        let now=pc.api.last();
        assert_eq!(texts(arr(&now["messages"]).last().unwrap()),[words]);
        assert_eq!(now["output_config"],first["output_config"],"{words}");
    }
    let last=pc.api.last();
    assert_eq!((count(&last,"HOST-FILE-9041"),arr(&last["messages"]).iter().filter(|m|m["role"]=="system").count()),(0,1));
}

/// Every model on the menu, each with another effort: the API is asked for that model and that effort. Just below the size at
/// which FreeHand writes a handoff itself, the client neither shortens the conversation nor refuses to go on.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn every_model_on_the_menu_goes_on_up_to_freehands_own_limit() {
    let pc=Pc::new();
    let newest=(verify(installed(),&pc.project(),&Stop::new())==Ok(CURRENT)).then_some(crate::provider::OPUS56);
    let models:Vec<&str>=MODELS.iter().map(|m|m.1).chain(newest).collect();
    for (&model,effort) in models.iter().zip(["low","medium","high","xhigh","max"]) {
        let mut c=Chat::new(&pc,model);
        let with=|c:&Chat|With{model,cfg:json!({"prefs":{"effort":effort}}),..c.with()};
        pc.api.reads(crate::provider::threshold(model,None)-1000);
        c.turn("first",with(&c)).unwrap();
        let first=pc.api.last();
        assert_eq!((s(&first["model"]),s(&first["output_config"]["effort"])),(model,effort));
        c.turn("second",with(&c)).unwrap();
        assert_eq!(added(&first,&pc.api.last()),[said("assistant",&["VM_OK"]),said("user",&["second"])],"{model}");
    }
    assert_eq!(pc.api.sent().len(),2*models.len());
}

/// With caching off no request asks the API to keep anything, neither a chat's nor that of a single question.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn with_caching_off_nothing_is_marked_for_the_cache() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    c.step_with("go",json!({"prefs":{"claude_cache":0}}));
    one_shot(ask,installed(),"a question",ONCE,&Stop::new(),HAIKU,"off",false,Duration::from_secs(60)).unwrap();
    assert_eq!(pc.api.sent().iter().map(|d|count(d,"cache_control")).collect::<Vec<_>>(),[0,0]);
}

/// After Stop a new process is given the whole chat as one message. Nearly as much as FreeHand lets a chat hold arrives whole.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_long_chat_told_again_from_its_file_arrives_whole() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let sonnet=|c:&Chat|With{model:SONNET,..c.with()};
    let long:String=(0..130_000).map(|n|format!("{n} ")).collect();
    c.turn(&long,sonnet(&c)).unwrap();
    assert!(texts(&pc.api.last()["messages"]).contains(&long));
    pc.api.then(Reply::Waits);
    let stop=Stop::new();
    let ran=std::thread::scope(|on|{
        on.spawn(||{pc.api.left_waiting();stop.set()});
        c.turn("stopped",With{stop:stop.clone(),..sonnet(&c)})
    });
    assert_eq!(ran,Err(Fail::Stopped));
    c.turn("go on",sonnet(&c)).unwrap();
    let told=texts(&pc.api.last()["messages"][0]).concat();
    assert!(told.starts_with(crate::codex_native::REBUILD) && told.contains(&long) && told.contains("go on"),"{} characters",told.len());
}

/// What a model can get wrong in a call. Without a script it is told so and calls again. A call to a tool that is not there ends
/// the turn. Neither runs anything.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_call_the_shell_cannot_take_runs_nothing() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![call("toolu_01",json!({"command":"dir"}))]);
    pc.api.says(vec![script("toolu_02","ls")]);
    c.step("go");
    assert_eq!(results(&pc.api.sent()[1]),[(true,"Use shell with a script string.".to_string())]);
    assert_eq!((c.ran(),c.stripped(),pc.api.sent().len()),(vec!["ls".to_string()],vec!["unexpected tool call".to_string()],3));
    pc.api.says(vec![text("Looking."),json!({"type":"tool_use","id":"toolu_03","name":"Bash","input":{"command":"dir"}})]);
    assert!(matches!(c.turn("again",c.with()),Err(Fail::Error(_))));
    assert_eq!((c.ran().len(),pc.api.sent().len(),pc.clients()),(1,4,vec![]));
}

/// A command that failed goes through the client's own error handling, which passes on only the first and the last 5,000 characters of
/// a long result. So a long one is given as a plain result: all of it arrives, and it says itself that it failed. A short one is marked.
/// After a pause the owner's next words stand behind it, and they have to arrive too.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_failed_command_and_the_owners_next_words_reach_the_model() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let log:String=(0..4000).map(|n|format!("line {n}\n")).collect();
    pc.api.says(vec![script("toolu_01","make")]);
    let e=c.turn("build",With{steps:1,shell:Box::new(|_,_,_|Ok((log.clone(),2))),..c.with()}).unwrap_err();
    assert!(e.msg().starts_with("Paused at 1 steps"),"{e}");
    let client=pc.clients();
    c.step("go on without it");
    assert_eq!(pc.clients(),client);
    let back=results(&pc.api.last());
    assert_eq!(back.len(),1);
    let (bad,said)=&back[0];
    assert!(!*bad && said.starts_with(&format!("Exit 2\n{log}")),"{}",crate::cut(said,200));
    // Next to a plain result the client keeps the owner's words as a block of their own; it joins them only to a failed one.
    assert!(said.ends_with("line 3999\n\n[Step limit reached.]go on without it"),"{}",&said[said.len()-200..]);
    pc.api.says(vec![script("toolu_02","false")]);
    c.turn("once more",With{shell:Box::new(|_,_,_|Ok(("no such file".into(),1))),..c.with()}).unwrap();
    let back=results(&pc.api.last());
    assert_eq!((back.len(),&back[1]),(2,&(true,"Exit 1\nno such file".to_string())));
}

/// Stop while the client waits for the API, and Stop while a command runs. The process is ended at once, on purpose: Python
/// closes its input and gives it two seconds. The next turn tells a new conversation what the chat's file has.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn stop_ends_the_client_at_once() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let first=c.step("before-stop");
    pc.api.then(Reply::Waits);
    let stop=Stop::new();
    let (ran,pressed)=std::thread::scope(|on|{
        let press=on.spawn(||{pc.api.left_waiting();let now=Instant::now();stop.set();now});
        let ran=c.turn("while-waiting",With{stop:stop.clone(),..c.with()});
        (ran,press.join().unwrap())
    });
    let took=pressed.elapsed();
    assert_eq!(ran,Err(Fail::Stopped));
    assert!(took<Duration::from_millis(1500),"{took:?}");
    assert!(pc.clients().is_empty());
    pc.api.says(vec![script("toolu_01","sleep 60")]);
    let stop=Stop::new();
    let ran=c.turn("while-running",With{stop:stop.clone(),shell:Box::new(|_,_,_|{stop.set();Err(Fail::Stopped)}),..c.with()});
    assert_eq!(ran,Err(Fail::Stopped));
    assert!(pc.clients().is_empty());
    // Only the process that is gone could have taken the command's result.
    let second=c.cursor()["id"].clone();
    let third=c.step("after-stop");
    assert!(third!=first && second!=third.as_str());
    let last=pc.api.last();
    for part in ["before-stop","while-waiting","sleep 60","Interrupted while running.","while-running","after-stop"] {assert_eq!(count(&last["messages"],part),1,"{part}")}
    assert_eq!(arr(&last["messages"]).iter().filter(|m|m["role"]!="system").count(),1);
}

/// Two chats of one project have a client each. Their turns run at the same time, and nothing of one gets into the other.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn two_chats_of_a_project_do_not_mix() {
    use std::sync::atomic::{AtomicUsize,Ordering::SeqCst};
    let pc=Pc::new();
    let names=["one","two"];
    let mut chats=names.map(|n|Chat::new(&pc,n));
    for _ in names {pc.api.says(vec![script("toolu_01","who")])}
    let running=AtomicUsize::new(0);
    std::thread::scope(|on|for (c,name) in chats.iter_mut().zip(names) {
        let running=&running;
        on.spawn(move||{
            // Each command waits for the other one, so neither chat has had its answer when both have started.
            let shell=Box::new(move|_:&str,_:u64,_:&Stop|{
                running.fetch_add(1,SeqCst);
                let until=Instant::now()+Duration::from_secs(20);
                while running.load(SeqCst)<2 && Instant::now()<until {std::thread::sleep(Duration::from_millis(10))}
                Ok((format!("shell-{name}"),0))
            });
            c.turn(&format!("first-{name}"),With{shell,..c.with()}).unwrap();
        });
    });
    let mut clients=pc.clients();
    assert_eq!((running.load(SeqCst),clients.len()),(2,2));
    let ids=[0,1].map(|n|chats[n].step(&format!("second-{}",names[n])));
    assert_ne!(ids[0],ids[1]);
    let mut now=pc.clients();
    clients.sort();now.sort();
    assert_eq!(now,clients);
    let sent=pc.api.sent();
    assert_eq!(sent.len(),6);
    let parts=|text:&str,name:&str|["first","shell","second"].map(|k|text.matches(&format!("{k}-{name}")).count());
    for data in &sent {
        let all=dumps(&data["messages"]);
        assert_ne!(parts(&all,"one")==[0;3],parts(&all,"two")==[0;3],"{all}");
    }
    for (n,other) in [(0,1),(1,0)] {
        assert_eq!(parts(&dumps(&sent[4+n]["messages"]),names[n]),[1;3]);
        let saved=std::fs::read_to_string(pc.transcript(&ids[n])).unwrap();
        assert!(!parts(&saved,names[n]).contains(&0) && parts(&saved,names[other])==[0;3],"{saved}");
    }
}

/// A chat that is closed right after its answer has lost nothing when it is opened again. Production code ends the process as
/// soon as the answer has been read, and the client must have saved it by then.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_chat_closed_right_after_each_answer_keeps_all_of_it() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let mut sid=String::new();
    for n in 0..10 {
        // Every other answer is long.
        let (ask,answer)=(format!("round-{n}"),format!("answer-{n} {}","word ".repeat(if n%2==0 {1} else {8000})));
        pc.api.says(vec![text(&answer)]);
        c.turn(&ask,c.with()).unwrap();
        if n==0 {sid=s(&c.cursor()["id"]).into()}
        assert_eq!(c.cursor()["id"],sid);
        c.reopen();
        let sent=pc.api.sent();
        assert_eq!(sent.len(),n+1);
        if n>0 {
            let before=format!("answer-{} {}",n-1,"word ".repeat(if n%2==1 {1} else {8000}));
            assert_eq!(added(&sent[n-1],&sent[n]),[said("assistant",&[&before]),said("user",&[&ask])],"round {n}");
        }
    }
}

/// A busy API is asked again by Claude Code itself. It says so each time, and that is no part of the conversation. In use it
/// asks up to ten times. A handoff or a subagent has the same patience.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_busy_api_is_asked_again() {
    let pc=Pc::with(&[("CLAUDE_CODE_MAX_RETRIES","2")]);
    let mut c=Chat::new(&pc,"test");
    for status in [529,500] {pc.api.then(Reply::Refuses(status,"Overloaded"))}
    let sid=c.step("go");
    assert_eq!(pc.heard().iter().filter(|e|e["subtype"]=="api_retry").count(),2);
    assert_eq!((c.output_and_tokens(),c.stripped()),((8,196),vec![]));
    let sent=pc.api.sent();
    assert_eq!(sent.len(),3);
    for again in &sent[1..] {assert_eq!(added(&sent[0],again),[])}
    assert_eq!(c.step("next"),sid);
    assert_eq!(added(&sent[2],&pc.api.last()),[said("assistant",&["VM_OK"]),said("user",&["next"])]);
    pc.api.then(Reply::Refuses(529,"Overloaded"));
    assert_eq!(once("a question").unwrap().0,"VM_OK");
    assert_eq!(pc.api.sent().len(),6);
}

/// A connection that breaks in the middle of a reply ends the turn. Claude Code would tell the model so in words of its own and
/// ask again. Nothing of the reply is kept, a command it holds in full does not run, and the next turn has the owner's words.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_reply_that_breaks_off_runs_nothing_and_is_not_kept() {
    let pc=Pc::with(&[("CLAUDE_CODE_MAX_RETRIES","2")]);
    for (n,blocks) in [vec![text("Half an answer")],vec![text("Half an answer"),script("toolu_01","pwd")]].into_iter().enumerate() {
        let mut c=Chat::new(&pc,&format!("chat-{n}"));
        let before=pc.api.sent().len();
        pc.api.then(Reply::Ends(blocks,Duration::from_millis(300),None));
        let e=c.turn("the question",c.with()).unwrap_err();
        assert!(matches!(e,Fail::Error(_)) && e.msg().contains("Claude Code"),"{e:?}");
        assert_eq!(c.shown("delta"),["Half an answer"]);
        assert!(c.ran().is_empty() && c.cursor().is_null() && pc.clients().is_empty());
        assert_eq!((c.roles(),pc.api.sent().len()),(vec!["user".to_string()],before+1));
        c.step("again");
        let last=pc.api.last();
        assert_eq!((count(&last["messages"],"the question"),count(&last["messages"],"Half an answer")),(1,0));
    }
}

/// Two places where Claude Code would act by itself. To a reply with nothing in it it writes "Please continue" in the owner's
/// name, and a conversation the API calls too long it could shorten. The turn ends, and the API sees the one request.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn the_client_does_not_go_on_by_itself() {
    let pc=Pc::new();
    for (name,reply,why) in [("empty",Reply::Says(vec![],Duration::ZERO),INSERTED),
        ("long",Reply::Refuses(400,"prompt is too long: 210000 tokens > 200000 maximum"),"Claude Code said: Prompt is too long.")] {
        let mut c=Chat::new(&pc,name);
        let first=c.step("before");
        let sent=pc.api.sent().len();
        pc.api.then(reply);
        let e=c.turn("the question",c.with()).unwrap_err();
        assert!(e.msg().contains(why),"{e}");
        assert!(pc.clients().is_empty() && c.cursor().is_null());
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((pc.api.sent().len(),c.roles()),(sent+1,["user","assistant","user"].map(String::from).to_vec()),"{name}");
        assert_ne!(c.step("after"),first);
        assert_eq!(count(&pc.api.last()["messages"],"the question"),1);
    }
}

/// Claude Code asks for a command before the reply that calls it has ended, and Python runs it then. Here it waits for the end
/// on purpose: a reply that is cut runs nothing.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_command_waits_for_the_end_of_its_reply() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let pause=Duration::from_millis(700);
    pc.api.then(Reply::Says(vec![script("toolu_01","pwd")],pause));
    let mut began=None;
    c.turn("whole",With{shell:Box::new(|_,_,_|{began=Some(Instant::now());Ok(("ok".into(),0))}),..c.with()}).unwrap();
    assert!(began.unwrap()>=pc.api.seen.0.lock().unwrap().ended[0]);
    let asked_early=|from:usize|{
        let heard=pc.heard().split_off(from);
        let at=|f:&dyn Fn(&V)->bool|heard.iter().position(f).expect("the event");
        at(&|e|e["request"]["message"]["method"]=="tools/call")<at(&|e|e["event"]["type"]=="message_delta")
    };
    assert!(asked_early(0));
    let from=pc.heard().len();
    pc.api.then(Reply::Ends(vec![text("Cleaning up."),script("toolu_02","rm -rf work")],pause,Some("max_tokens")));
    let e=c.turn("cut",c.with()).unwrap_err();
    assert_eq!(e.msg(),"Claude Code reached a limit. Incomplete response discarded.");
    assert!(asked_early(from) && c.ran().is_empty());
}

/// Only two versions of Claude Code are accepted, on purpose, and the client has to be the one it was taken for.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn a_client_of_another_version_is_stopped() {
    for other in ["2.1.336","2.1.355","3.0.0"] {assert!(pin(format!("{other} (Claude Code)\n").as_bytes()).is_err(),"{other}")}
    let pc=Pc::new();
    GIVEN.lock().unwrap().as_mut().unwrap().mistaken=true;
    let mut c=Chat::new(&pc,"test");
    pc.api.says(vec![script("toolu_01","pwd")]);
    let e=c.turn("hello",c.with()).unwrap_err();
    assert!(e.msg().starts_with("Claude Code announced an unexpected session, version or tool list."),"{e}");
    assert!(c.ran().is_empty() && c.cursor().is_null() && pc.clients().is_empty());
    assert_eq!(c.roles(),["user"]);
}

/// A model that thinks first. Its thoughts go back to the API with the next request as they were, and into nothing the owner has.
#[test]
#[ignore = "starts the installed Claude Code client"]
fn thoughts_go_back_to_the_api_and_nowhere_else() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"test");
    let thought=json!({"type":"thinking","thinking":"PRIVATE-THOUGHT","signature":"c2lnbmVk"});
    pc.api.says(vec![thought.clone(),text("Looking."),script("toolu_01","pwd")]);
    c.step("go");
    let last=pc.api.last();
    let reply=arr(&last["messages"]).iter().find(|m|m["role"]=="assistant").unwrap();
    assert_eq!(reply["content"][0],thought);
    assert_eq!(c.shown("delta"),["Looking.","VM_OK"]);
    assert!(!std::fs::read_to_string(&c.path).unwrap().contains("PRIVATE-THOUGHT"));
}
