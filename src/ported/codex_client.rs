//! test_codex.py: the installed Codex app server itself, with a loopback server in place of OpenAI's API.
//! Nothing here signs in, reaches OpenAI or reads the owner's Codex folder, but for the list of models Codex has saved there.
//! Every start goes through `guarded`. freehand-tests.exe --ignored --test-threads=1 ported_codex_client
use super::*;
use crate::{arr, dumps, ledger::{Emit,Ev,Shared}, prompt::TOOL_JSON, provider::Backend, s, text, turn};
use std::{collections::{HashMap,VecDeque}, ffi::OsString, io::{BufRead,BufReader,Read,Write}, net::{TcpListener,TcpStream}, process::Command,
    sync::{Arc,Condvar,Mutex,MutexGuard,OnceLock}};

const KEY:&str="sk-fixture";
/// The time between two calls in one reply of the stand-in model.
const APART:Duration=Duration::from_millis(400);

// ---- the processes a test starts ----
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
        fn IsProcessInJob(process:isize,job:isize,yes:*mut i32)->i32;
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
    /// Ends one member of the job, and nothing else whatever has that number by now.
    pub fn end(id:u32) {
        unsafe {
            let p=OpenProcess(0x1001,0,id);
            if p==0 {return}
            let mut ours=0;
            if IsProcessInJob(p,join(),&mut ours)!=0 && ours!=0 {TerminateProcess(p,1);}
            CloseHandle(p);
        }
    }
}

// ---- the guard ----
/// Every frame as it was on the wire, and whether the app sent it.
type Frames=Arc<Mutex<Vec<(bool,V)>>>;
/// What the running test hands to the client.
#[derive(Clone)]
struct Given {
    root:PathBuf, port:u16, vars:Vec<(&'static str,OsString)>, heard:Frames,
    /// One of the features production code switches off, which this test leaves on.
    left_on:Option<&'static str>,
    /// Whether the app is told of a ChatGPT sign-in, and that the provider is OpenAI. The client in a test can say neither.
    signed_in:bool, named:bool,
}
static GIVEN:Mutex<Option<Given>>=Mutex::new(None);
/// One test at a time, whatever --test-threads says.
static ALONE:Mutex<()>=Mutex::new(());
fn given()->Given {GIVEN.lock().unwrap_or_else(|p|p.into_inner()).clone().expect("a test with a profile of its own is running")}

/// Windows's own variables, which production code passes on.
const WINDOWS:[&str;9]=["SYSTEMROOT","WINDIR","SYSTEMDRIVE","COMSPEC","PROGRAMDATA","PROGRAMFILES","USERNAME","USERDOMAIN","PATH"];
impl Given {
    /// The last word on a command that is about to start the client: the test's profile and the test's provider. Panics unless every
    /// folder the client could find an account in is the test's own, none of them holds a sign-in, and no other setting is there.
    fn dress(&self,c:&mut Command) {
        if let Some(feature)=self.left_on {
            // Nothing can be taken out of a Command, so this is another one without that switch.
            let all:Vec<OsString>=c.get_args().map(Into::into).collect();
            let at=all.windows(2).position(|x|x[0]=="--disable" && x[1]==feature).expect("production code switches it off");
            let mut other=Command::new(c.get_program());
            other.env_clear().envs(c.get_envs().filter_map(|(k,v)|Some((k,v?)))).args(&all[..at]).args(&all[at+2..]);
            *c=other;
        }
        c.envs(self.vars.iter().map(|(k,v)|(k,v)));
        let here=format!("http://127.0.0.1:{}",self.port);
        for setting in ["model_provider=\"fixture\"","model_providers.fixture.name=\"fixture\"","model_providers.fixture.wire_api=\"responses\"",
            "model_providers.fixture.env_key=\"FIXTURE_KEY\"",&format!("model_providers.fixture.base_url=\"{here}/v1\"")] {c.arg("-c").arg(setting);}
        let var=|k:&str|{
            let mut found=c.get_envs().filter(|(n,_)|n.eq_ignore_ascii_case(k));
            let first=found.next().and_then(|x|x.1).map(OsString::from);
            assert!(found.next().is_none(),"{k} is set twice");
            first.unwrap_or_else(||panic!("{k} is not set"))
        };
        for k in ["CODEX_HOME","USERPROFILE","HOME","APPDATA","LOCALAPPDATA","TEMP","TMP"] {
            let dir=PathBuf::from(var(k));
            assert!(dir.is_absolute() && dir.canonicalize().is_ok_and(|d|d.starts_with(&self.root)),"{k} is not in the test's own folder");
        }
        let mut split=var("HOMEDRIVE");
        split.push(var("HOMEPATH"));
        assert_eq!(split,var("USERPROFILE"));
        assert!(!PathBuf::from(var("CODEX_HOME")).join("auth.json").exists(),"a sign-in is in the test's Codex folder");
        for (k,v) in [("FIXTURE_KEY",KEY),("HTTPS_PROXY",&here),("HTTP_PROXY",&here),("NO_PROXY","127.0.0.1")] {assert!(var(k)==v,"{k} is not the test's own")}
        for (k,_) in c.get_envs() {
            assert!(WINDOWS.iter().chain(self.vars.iter().map(|(k,_)|k)).any(|n|k.eq_ignore_ascii_case(n)),"{k:?} would reach the client");
        }
        let provider=c.get_args().filter_map(|a|a.to_str()).filter(|a|a.starts_with("model_provider=")).last();
        assert_eq!(provider,Some("model_provider=\"fixture\""));
    }
}
/// The one way to start anything.
fn guarded<T>(folder:&Path,start:impl FnOnce()->T)->T {
    struct Bare;
    impl Drop for Bare {fn drop(&mut self) {process::SCRATCH.with(|s|*s.borrow_mut()=None)}}
    let own=given();
    // A question asked once runs in a folder that production code makes in this program's temporary folder.
    let once=folder.parent().and_then(Path::file_name).is_some_and(|n|n.to_string_lossy().starts_with("baryframe-codex-once-"));
    assert!(folder.canonicalize().is_ok_and(|d|d.starts_with(&own.root) || once),"the work folder is not the test's own");
    process::SCRATCH.with(|s|*s.borrow_mut()=Some(Box::new(move|c|own.dress(c))));
    let _bare=Bare;
    start()
}
fn client_exe()->&'static Path {
    static EXE:OnceLock<PathBuf>=OnceLock::new();
    EXE.get_or_init(||executable(&json!({})).expect("Codex is installed"))
}
/// The models Codex lists for this Windows account, from the list it has saved.
fn listed()->&'static [String] {
    static LIST:OnceLock<Vec<String>>=OnceLock::new();
    LIST.get_or_init(||{
        let file=PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(".codex").join("models_cache.json");
        let saved:V=serde_json::from_slice(&std::fs::read(file).expect("Codex has saved a list of models")).unwrap();
        arr(&saved["models"]).iter().filter(|m|m["visibility"]=="list").map(|m|s(&m["slug"]).to_string()).collect()
    })
}
/// process::spawn, with a record of every frame. Two things the client says are put in the words of a client that is signed in: the
/// account, and the provider's name where it is the test's. All else passes as it is, the report on its features too.
fn spawn(exe:&Path,folder:&Path)->Result<Box<dyn Wire>> {
    assert_eq!(exe,client_exe());
    guarded(folder,||process::spawn(exe,folder)).map(|wire|recorded(wire,folder))
}
fn recorded(wire:Box<dyn Wire>,folder:&Path)->Box<dyn Wire> {Box::new(Heard{wire,folder:folder.into(),asked:HashMap::new(),own:given()})}
struct Heard { wire:Box<dyn Wire>, folder:PathBuf, asked:HashMap<u64,String>, own:Given }
impl Heard {
    fn pass(&self,mut v:V)->V {
        self.own.heard.lock().unwrap().push((false,v.clone()));
        let answered=if v.get("method").is_none() {v["id"].as_u64().and_then(|id|self.asked.get(&id))} else {None};
        let named:&[&str]=match v["method"].as_str().or(answered.map(String::as_str)).unwrap_or_default() {
            "account/read"=>{
                if let Some(at)=v.pointer_mut("/result/account").filter(|_|self.own.signed_in) {*at=json!({"type":"chatgpt","email":null,"planType":"plus"})}
                &[]
            }
            "config/read"=>&["/result/config/model_provider"],
            "thread/start"|"thread/resume"=>&["/result/modelProvider","/result/thread/modelProvider"],
            "thread/started"=>&["/params/thread/modelProvider"],
            "thread/settings/updated"=>&["/params/threadSettings/modelProvider"],
            _=>&[],
        };
        for place in named {if let Some(at)=v.pointer_mut(place).filter(|at|self.own.named && **at=="fixture") {*at=json!("openai")}}
        v
    }
}
impl Wire for Heard {
    fn running(&mut self)->bool {self.wire.running()}
    fn exit_code(&mut self)->Option<i32> {self.wire.exit_code()}
    fn restrict(&mut self,switches:&[String])->Result<()> {
        // The next process is asked from 1 again.
        self.asked.clear();
        let wire=&mut self.wire;
        guarded(&self.folder,||wire.restrict(switches))
    }
    fn send(&mut self,v:V,until:Instant,stop:&Stop)->Result<()> {
        if let (Some(id),Some(m))=(v["id"].as_u64(),v["method"].as_str()) {self.asked.insert(id,m.into());}
        self.own.heard.lock().unwrap().push((true,v.clone()));
        self.wire.send(v,until,stop)
    }
    fn recv(&mut self,until:Instant,stop:&Stop)->Result<V> {let v=self.wire.recv(until,stop)?;Ok(self.pass(v))}
    fn drain(&mut self)->Vec<V> {let all=self.wire.drain();all.into_iter().map(|v|self.pass(v)).collect()}
}

// ---- the stand-in for OpenAI's API ----
enum Reply {
    /// The model's items, and what the request used.
    Says(Vec<V>,V),
    /// The first words of an answer, and then nothing for as long as the client waits.
    Hangs(&'static str),
    /// The first words of an answer, and a connection that closes.
    Breaks(&'static str),
    /// An HTTP status that refuses the request, and its body.
    Refuses(u16,V),
}
#[derive(Default)]
struct Seen {
    /// The body of each request for an answer, the first line of every other request, and the keys that came with them.
    sent:Vec<V>, other:Vec<String>, keys:Vec<String>, replies:VecDeque<Reply>,
    /// Answers left hanging, and those the client hung up on.
    waiting:usize, hung_up:usize, closed:bool,
}
/// Listens on a free loopback port. A request no reply was set for is answered "VM_OK".
struct Api { port:u16, seen:Arc<(Mutex<Seen>,Condvar)> }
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
    fn says(&self,items:Vec<V>) {self.then(Reply::Says(items,used(100,0,0,8)))}
    fn sent(&self)->Vec<V> {self.seen.0.lock().unwrap().sent.clone()}
    fn last(&self)->V {self.sent().pop().expect("a request")}
}
impl Drop for Api {
    fn drop(&mut self) {
        self.seen.0.lock().unwrap_or_else(|p|p.into_inner()).closed=true;
        // The listener looks again when someone knocks.
        let _=TcpStream::connect(("127.0.0.1",self.port));
    }
}
fn used(input:u64,cached:u64,written:u64,output:u64)->V {
    json!({"input_tokens":input,"input_tokens_details":{"cached_tokens":cached,"cache_write_tokens":written},"output_tokens":output,
        "output_tokens_details":{"reasoning_tokens":0},"total_tokens":input+output})
}
fn says(words:&str)->V {json!({"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":words,"annotations":[]}]})}
fn function(name:&str,id:&str,arguments:V)->V {
    json!({"type":"function_call","id":format!("fc_{id}"),"call_id":id,"name":name,"arguments":crate::dumps_ascii(&arguments),"status":"completed"})
}
fn wants(id:&str,script:&str)->V {function("shell",id,json!({"script":script}))}
/// The events of one answer. A message and a thought come in pieces, everything else whole.
fn events(model:&V,items:&[V],usage:Option<&V>,n:usize)->Vec<V> {
    let mut whole=json!({"id":format!("resp_{n}"),"object":"response","model":model,"created_at":crate::unix() as u64,"status":"in_progress","output":[]});
    let mut all=vec![json!({"type":"response.created","response":whole})];
    let mut done=vec![];
    for (i,item) in items.iter().enumerate() {
        let mut item=item.clone();
        if item.get("id").is_none() {item["id"]=json!(format!("msg_{n}_{i}"))}
        let (mut open,mut pieces)=(item.clone(),vec![]);
        if item["type"]=="message" {
            open["content"]=json!([]);
            let words=s(&item["content"][0]["text"]);
            let half=words.char_indices().nth(words.chars().count()/2).map_or(0,|x|x.0);
            for part in [&words[..half],&words[half..]] {
                pieces.push(json!({"type":"response.output_text.delta","item_id":item["id"],"output_index":i,"content_index":0,"delta":part}));
            }
        }
        if item["type"]=="reasoning" {
            open["summary"]=json!([]);
            pieces.push(json!({"type":"response.reasoning_summary_part.added","item_id":item["id"],"output_index":i,"summary_index":0,"part":{"type":"summary_text","text":""}}));
            pieces.push(json!({"type":"response.reasoning_summary_text.delta","item_id":item["id"],"output_index":i,"summary_index":0,"delta":item["summary"][0]["text"]}));
        }
        all.push(json!({"type":"response.output_item.added","output_index":i,"item":open}));
        all.extend(pieces);
        if usage.is_some() {all.push(json!({"type":"response.output_item.done","output_index":i,"item":item}))}
        done.push(item);
    }
    if let Some(usage)=usage {
        whole["status"]=json!("completed");
        whole["output"]=json!(done);
        whole["usage"]=usage.clone();
        all.push(json!({"type":"response.completed","response":whole}));
    }
    all
}
fn serve(mut conn:TcpStream,seen:&(Mutex<Seen>,Condvar))->std::io::Result<()> {
    let mut from=BufReader::new(conn.try_clone()?);
    let mut first=String::new();
    from.read_line(&mut first)?;
    let (mut size,mut key)=(0,None);
    loop {
        let mut line=String::new();
        from.read_line(&mut line)?;
        let Some((k,v))=line.split_once(':') else {break};
        if k.eq_ignore_ascii_case("content-length") {size=v.trim().parse().unwrap_or(0)}
        if k.eq_ignore_ascii_case("authorization") {key=Some(v.trim().to_string())}
    }
    let mut raw=vec![0;size];
    from.read_exact(&mut raw)?;
    let first=first.trim_end();
    if first.is_empty() {return Ok(())}
    seen.0.lock().unwrap().keys.extend(key);
    if !first.starts_with("POST /v1/responses ") {
        seen.0.lock().unwrap().other.push(first.into());
        return conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let body:V=serde_json::from_slice(&raw)?;
    let (n,reply)={
        let mut s=seen.0.lock().unwrap();
        s.sent.push(body.clone());
        (s.sent.len(),s.replies.pop_front().unwrap_or_else(||Reply::Says(vec![says("VM_OK")],used(100,0,0,8))))
    };
    let lines=|events:Vec<V>|events.iter().map(|e|format!("event: {}\ndata: {}\n\n",s(&e["type"]),crate::dumps_ascii(e))).collect::<String>();
    // A connection that breaks is one that closes before the length it promised.
    let head=|more:&str|format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{more}Connection: close\r\n\r\n");
    match reply {
        Reply::Says(items,usage)=>{
            conn.write_all(head("").as_bytes())?;
            let mut called=false;
            for e in events(&body["model"],&items,Some(&usage),n) {
                // A model writes its second call after the first. In the first turn of a client, Codex may ask for the second of two that come within moments first.
                if e["type"]=="response.output_item.added" && e["item"]["type"]=="function_call" {
                    if called {std::thread::sleep(APART)}
                    called=true;
                }
                conn.write_all(lines(vec![e]).as_bytes())?;
            }
            Ok(())
        }
        Reply::Breaks(words)=>conn.write_all((head("Content-Length: 1000000\r\n")+&lines(events(&body["model"],&[says(words)],None,n))).as_bytes()),
        Reply::Refuses(status,why)=>{
            let why=dumps(&why);
            conn.write_all(format!("HTTP/1.1 {status} Refused\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{why}",why.len()).as_bytes())
        }
        Reply::Hangs(words)=>{
            conn.write_all((head("")+&lines(events(&body["model"],&[says(words)],None,n))).as_bytes())?;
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
            seen.0.lock().unwrap().hung_up+=1;
            seen.1.notify_all();
            Ok(())
        }
    }
}

// ---- one test's own PC, and a chat on it ----
// Names as people have them, with a space and more than ASCII.
const HOME:&str="Zo\u{eb} H";
const PROJECT:&str="Projekt \u{6f22}\u{5b57}";
/// A profile, a project folder and an API of the test's own. Everything it started has ended and its folder is gone when it
/// is dropped, or the test fails.
struct Pc { root:PathBuf, api:Api, heard:Frames, _alone:MutexGuard<'static,()> }
impl Pc {
    fn new()->Pc {
        let alone=ALONE.lock().unwrap_or_else(|p|p.into_inner());
        job::join();
        let root=std::env::temp_dir().join(format!("bf-cx-{}",crate::token_hex(5)));
        std::fs::create_dir(&root).unwrap();
        let root=crate::resolve(&root);
        let home=root.join(HOME);
        let (codex,roaming,local,temp)=(home.join(".codex"),home.join("AppData").join("Roaming"),home.join("AppData").join("Local"),root.join("temp"));
        for dir in [&codex,&roaming,&local,&temp,&root.join(PROJECT)] {std::fs::create_dir_all(dir).unwrap()}
        let api=Api::new();
        let here=format!("http://127.0.0.1:{}",api.port);
        let whole=home.to_str().expect("a profile path in Unicode");
        let vars:Vec<(&'static str,OsString)>=vec![("CODEX_HOME",codex.into()),("USERPROFILE",whole.into()),("HOME",whole.into()),
            ("HOMEDRIVE",whole[..2].into()),("HOMEPATH",whole[2..].into()),("APPDATA",roaming.into()),("LOCALAPPDATA",local.into()),
            ("TEMP",temp.clone().into()),("TMP",temp.into()),("FIXTURE_KEY",KEY.into()),
            // A request to any other address comes here as well, where it is refused.
            ("HTTPS_PROXY",here.clone().into()),("HTTP_PROXY",here.into()),("NO_PROXY","127.0.0.1".into())];
        let heard=Frames::default();
        let own=Given{root:root.canonicalize().unwrap(),port:api.port,vars,heard:heard.clone(),left_on:None,signed_in:true,named:true};
        *GIVEN.lock().unwrap_or_else(|p|p.into_inner())=Some(own);
        Pc{root,api,heard,_alone:alone}
    }
    fn project(&self)->PathBuf {self.root.join(PROJECT)}
    fn codex_home(&self)->PathBuf {self.root.join(HOME).join(".codex")}
    /// The process numbers of the clients that run now.
    fn clients(&self)->Vec<u32> {job::members().into_iter().filter(|(_,name)|name=="codex.exe").map(|(id,_)|id).collect()}
    /// The frames of every client so far.
    fn heard(&self)->Vec<(bool,V)> {self.heard.lock().unwrap().clone()}
    fn frames(&self,ours:bool,method:&str)->Vec<V> {
        self.heard().iter().filter(|(out,f)|*out==ours && f["method"]==method).map(|(_,f)|f["params"].clone()).collect()
    }
    /// What the app's requests of one kind held, over every client so far, and what the clients' notices of one kind held.
    fn asked(&self,method:&str)->Vec<V> {self.frames(true,method)}
    fn told(&self,method:&str)->Vec<V> {self.frames(false,method)}
    /// What each client process said of its own features, and whether they are on.
    fn reports(&self)->Vec<HashMap<String,bool>> {
        self.heard().iter().filter(|(out,f)|!*out && arr(&f["result"]["data"]).iter().any(|x|x["name"]=="shell_tool"))
            .map(|(_,f)|arr(&f["result"]["data"]).iter().map(|x|(s(&x["name"]).into(),x["enabled"]==true)).collect()).collect()
    }
    /// Changes what the next client is given.
    fn change(&self,f:impl FnOnce(&mut Given)) {f(GIVEN.lock().unwrap().as_mut().expect("a test with a profile of its own is running"))}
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
        if std::thread::panicking() {
            for (ours,f) in self.heard.lock().unwrap_or_else(|p|p.into_inner()).iter().rev().take(12).rev() {
                eprintln!("{} {}",if *ours {"app  "} else {"Codex"},crate::cut(&dumps(f),300));
            }
        } else {
            assert!(left.is_empty(),"still running: {left:?}");
            assert!(!self.root.exists(),"the test's folder is still there");
            // The proxy settings bring a request to any other host here as well.
            let seen=self.api.seen.0.lock().unwrap();
            assert!(seen.other.is_empty(),"the client asked for something else: {:?}",seen.other);
            assert!(seen.keys.iter().all(|k|k.strip_prefix("Bearer ")==Some(KEY)),"another key was sent");
            for d in &seen.sent {assert!(offered(d).iter().all(|t|*t==shell_tool()),"another tool was offered: {:?}",offered(d))}
        }
    }
}

/// How one owner turn runs. The usual one has five steps and a shell that answers fixture-123.
struct With<'a> { cfg:V, model:&'a str, steps:u32, stop:Stop, shell:Box<turn::Execute<'a>> }
type Shown=Arc<Mutex<Vec<(&'static str,String)>>>;
/// A chat ends before the PC it is on.
struct Chat<'p> { _pc:&'p Pc, path:PathBuf, sess:Shared, shown:Shown, ran:Arc<Mutex<Vec<String>>> }
fn emit(shown:&Shown)->Emit {
    let shown=shown.clone();
    Arc::new(move|e|{
        let said=match e {Ev::Delta(t)=>("delta",t),Ev::Status(t)=>("status",t),Ev::Notice(t)=>("notice",t),Ev::Seen(m,n)=>("seen",format!("{m} {n}")),_=>return};
        shown.lock().unwrap().push(said);
    })
}
impl<'p> Chat<'p> {
    fn new(pc:&'p Pc,name:&str)->Self {
        let path=pc.project().join(format!("{name}.jsonl"));
        let shown=Shown::default();
        Chat{_pc:pc,sess:Arc::new(Mutex::new(crate::ledger::Session::open(&path,emit(&shown)).unwrap())),path,shown,ran:Default::default()}
    }
    /// Lets the chat go, and its process with it, and reads it from its file again.
    fn reopen(&mut self) {
        self.sess.lock().unwrap().codex=None;
        self.sess=Arc::new(Mutex::new(crate::ledger::Session::open(&self.path,emit(&self.shown)).unwrap()));
    }
    fn with(&self)->With<'static> {
        let ran=self.ran.clone();
        With{cfg:json!({}),model:&listed()[0],steps:5,stop:Stop::new(),
            shell:Box::new(move|script:&str,_:u64,_:&Stop|{ran.lock().unwrap().push(script.into());Ok(("fixture-123".into(),0))})}
    }
    /// A turn whose shell gives each script the output and the exit code f has for it.
    fn with_shell(&self,mut f:impl FnMut(&str)->(String,i32)+'static)->With<'static> {
        let ran=self.ran.clone();
        With{shell:Box::new(move|script:&str,_:u64,_:&Stop|{ran.lock().unwrap().push(script.into());Ok(f(script))}),..self.with()}
    }
    /// The next turn's client, as codex_native::make and Backend::new give it. As in App, it is lent what the last turn left running.
    fn client(&self,cfg:&V,model:&str,stop:Stop)->Backend {
        let level=crate::provider::effective_effort(cfg,"Codex",&json!({"efforts":["low","medium","high"]}));
        let mut codex=Codex{partial:None,held:None,stop:stop.clone(),exe:client_exe().into(),chat:None,system:crate::provider::instructions(cfg,"Codex"),
            effort:if level=="default" {String::new()} else {level},timeout:Duration::from_secs(60),old:V::Null,next:None,seen:None,
            noted:Default::default(),sink:Some(emit(&self.shown)),spawn};
        if let Some(h)=self.sess.lock().unwrap().codex.take() {codex.accept_held(h)}
        Backend::around("Codex",model,cfg,stop,Box::new(codex))
    }
    fn turn(&mut self,prompt:&str,w:With)->Result<()> {
        let mut client=self.client(&w.cfg,w.model,w.stop.clone());
        // A client that says nothing more is stopped long before production code gives up on it.
        let over=Stop::new();
        let (done,late)=(over.clone(),w.stop);
        std::thread::spawn(move||if !done.wait(Duration::from_secs(90)) {late.set()});
        let ran=turn::run(&self.sess,&mut client,turn::Run{model:w.model.into(),prompt:prompt.into(),steps:w.steps,wait:60,mode:"normal".into(),
            session_compact:true,scheduled:None,mark:V::Null,execute:w.shell,actions:vec![]});
        over.set();
        crate::app::keep_native(&self.sess,&mut client);
        ran
    }
    /// "Summarize now", as the app asks for it.
    fn compact(&mut self)->Result<()> {
        let w=self.with();
        let mut client=self.client(&w.cfg,w.model,w.stop.clone());
        let done=turn::compact(&self.sess,&mut client,w.model,"Summarize now",false,false);
        crate::app::keep_native(&self.sess,&mut client);
        done
    }
    fn memory(&self)->String {self.sess.lock().unwrap().memory.clone()}
    fn cursor(&self)->V {self.sess.lock().unwrap().claude_cursor.clone()}
    fn thread(&self)->String {s(&self.cursor()["id"]).into()}
    /// The last words in the chat.
    fn answer(&self)->String {self.sess.lock().unwrap().messages.last().map(|m|crate::words(&m["content"])).unwrap_or_default()}
    /// Why the last turn that did not finish ended.
    fn ended(&self)->String {self.sess.lock().unwrap().events.iter().rev().find(|e|e["kind"]=="ended").map(|e|s(&e["value"]).to_string()).unwrap_or_default()}
    fn ran(&self)->Vec<String> {self.ran.lock().unwrap().clone()}
    fn shown(&self,kind:&str)->Vec<String> {self.shown.lock().unwrap().iter().filter(|x|x.0==kind).map(|x|x.1.clone()).collect()}
}

// ---- what a request held ----
/// Each message in a request, with who said it.
fn said(request:&V)->Vec<(String,String)> {
    arr(&request["input"]).iter().filter(|i|i["type"]=="message")
        .map(|i|(s(&i["role"]).into(),arr(&i["content"]).iter().map(|c|s(&c["text"])).collect())).collect()
}
fn by(who:&str,words:&str)->(String,String) {(who.into(),words.into())}
/// Each shell result in a request, with its call.
fn results(request:&V)->Vec<(String,V)> {
    arr(&request["input"]).iter().filter(|i|i["type"]=="function_call_output").map(|i|(s(&i["call_id"]).into(),i["output"].clone())).collect()
}
fn result(id:&str,output:&str)->(String,V) {(id.into(),json!(output))}
/// What a new thread was told of the chat so far: the one message behind the system prompt.
fn retold(request:&V)->String {
    let mut all=said(request);
    assert_eq!(all.len(),2,"{all:?}");
    let (who,words)=all.pop().unwrap();
    assert!(who=="user" && words.starts_with(REBUILD),"{who}: {words}");
    words
}
/// Every tool a request offers the model, however Codex packs them for that model. Codex's wrapper must say nothing itself.
fn offered(request:&V)->Vec<V> {
    let mut tools=arr(&request["tools"]).to_vec();
    for mut item in arr(&request["input"]).iter().filter(|i|i["type"]=="additional_tools").cloned() {
        let groups=item["tools"].take();
        item.as_object_mut().unwrap().retain(|k,_|k!="tools" && k!="id");
        assert_eq!(item,json!({"type":"additional_tools","role":"developer"}));
        for mut group in arr(&groups).iter().cloned() {
            tools.extend_from_slice(arr(&group["tools"].take()));
            group.as_object_mut().unwrap().remove("tools");
            assert_eq!(group,json!({"type":"namespace","name":"functions","description":""}));
        }
    }
    tools.iter().map(|t|json!([t["type"],t["name"],t["description"],t["parameters"]])).collect()
}
/// FreeHand's shell as Codex offers it. Codex takes away the range of timeout_s and adds nothing. FreeHand checks the range itself when
/// a call arrives.
fn shell_tool()->V {
    let tool:V=serde_json::from_str(TOOL_JSON).unwrap();
    let mut schema=tool["input_schema"].clone();
    let timeout=schema["properties"]["timeout_s"].as_object_mut().unwrap();
    for limit in ["minimum","maximum"] {assert!(timeout.remove(limit).is_some())}
    json!(["function","shell",tool["description"],schema])
}

// ---- test_codex.py, class Real ----
/// test_codex.py::test_nothing_is_added: everything in a request is FreeHand's own: its prompt, its one tool, the user's words and the
/// VM's output. The two calls of the first reply run in order.
#[test]
#[ignore = "starts the installed Codex client"]
fn test_nothing_is_added() {
    let pc=Pc::new();
    // What Codex would read from Windows into a chat: a file the prompt names, a skill that comes with Codex, one of the
    // user's own skills, and an AGENTS.md beside the working folder.
    let secret=pc.root.join("secret.txt");
    for (path,words) in [(secret.clone(),"HOST-FILE-9041"),(pc.codex_home().join("config.toml"),"developer_instructions=\"HOST-INSTRUCTIONS-009\""),
        (pc.codex_home().join("skills").join("mine").join("SKILL.md"),"---\nname: mine\ndescription: A skill of the user.\n---\nHOST-SKILL-7731\n"),
        (pc.project().join("codex-work").join("AGENTS.md"),"HOST-AGENTS-5514")] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path,words).unwrap();
    }
    let prompt=format!("first prompt, naming @secret.txt and @{} and $imagegen and $mine",secret.display());
    pc.api.says(vec![says("Looking."),wants("call_A","pwd"),function("shell","call_B",json!({"script":"ls","timeout_s":5}))]);
    let mut c=Chat::new(&pc,"test");
    let step=|c:&mut Chat,words:&str|{
        // A command takes longer than the model needs for its second call.
        let slow=c.with_shell(|_|{std::thread::sleep(APART*2);("fixture-123".into(),0)});
        c.turn(words,With{cfg:json!({"prefs":{"instructions":"Answer in one line."}}),steps:4,..slow}).unwrap();
        c.thread()
    };
    let sid=step(&mut c,&prompt);
    assert_eq!(c.ran(),["pwd","ls"]);
    // The second call was waiting while the first one ran.
    let when=|what:&str,id:&str,at:&str|pc.told(what).iter().find(|p|p["item"]["id"]==id).unwrap()["item"][at].as_u64().unwrap();
    assert!(when("item/started","call_B","startedAtMs")<when("item/completed","call_A","completedAtMs"));
    let worker=pc.clients();
    assert_eq!((worker.len(),step(&mut c,"second live turn")),(1,sid.clone()));
    assert_eq!(pc.clients(),worker);
    assert_eq!(c.ran(),["pwd","ls"]); // Neither call ran again.
    // A new process resumes the saved thread, and the thread still has the tool.
    c.reopen();
    assert_eq!(step(&mut c,"/compact"),sid); // Codex has commands of its own. To the app server this is only text.
    let threads=[pc.asked("thread/start"),pc.asked("thread/resume")];
    assert_eq!([threads[0].len(),threads[1].len()],[1,1]);
    let work=pc.project().join("codex-work").canonicalize().unwrap();
    assert!(threads.iter().flatten().all(|p|Path::new(s(&p["cwd"])).canonicalize().is_ok_and(|d|d==work)));
    let agents:Vec<String>=pc.heard().iter().filter_map(|(_,f)|f["result"]["userAgent"].as_str().map(String::from)).collect();
    assert!(!agents.is_empty() && agents.iter().all(|a|verified_version(a)==Some(STABLE_VERSION)),"{agents:?}");
    let requests=pc.api.sent();
    assert_eq!(requests.len(),4);
    for d in &requests {
        assert_eq!(s(&d["instructions"]),"");
        for mark in ["HOST-FILE-9041","HOST-INSTRUCTIONS-009","HOST-SKILL-7731","HOST-AGENTS-5514","<skill>"] {assert!(!dumps(d).contains(mark),"{mark}")}
        assert_eq!(offered(d),[shell_tool()]);
        assert!(d["text"].get("format").is_none());
        assert!(arr(&d["input"]).iter().all(|i|["message","function_call","function_call_output","reasoning","additional_tools"].contains(&s(&i["type"]))));
    }
    let last=&requests[3];
    assert_eq!(said(last),[by("developer",&crate::provider::brief("Answer in one line.","")),by("user",&prompt),by("assistant","Looking."),
        by("assistant","VM_OK"),by("user","second live turn"),by("assistant","VM_OK"),by("user","/compact")]);
    assert_eq!(results(last),[result("call_A","Exit 0\nfixture-123"),result("call_B","Exit 0\nfixture-123")]);
    assert_eq!(c.sess.lock().unwrap().messages[1]["content"],
        json!([text("Looking."),{"type":"tool_use","id":"call_A","name":"shell","input":{"script":"pwd"}}]));
}
/// test_codex.py::test_every_listed_model_gets_one_tool_and_no_added_words
#[test]
#[ignore = "starts the installed Codex client"]
fn test_every_listed_model_gets_one_tool_and_no_added_words() {
    let pc=Pc::new();
    assert!(!listed().is_empty());
    for model in listed() {
        let mut c=Chat::new(&pc,&format!("with-{model}"));
        c.turn("hello",With{model,steps:4,..c.with()}).unwrap();
        let d=pc.api.last();
        assert_eq!((s(&d["model"]),s(&d["instructions"])),(model.as_str(),""));
        assert_eq!(offered(&d),[shell_tool()],"{model}");
        assert_eq!(said(&d),[by("developer",&crate::provider::brief("","")),by("user","hello")],"{model}");
        assert!(arr(&d["input"]).iter().all(|i|i["type"]=="message" || i["type"]=="additional_tools"),"{model}");
        // One call in each reply is asked for, as codex_cli.DIRECT wants it.
        assert_eq!(d["parallel_tool_calls"],false,"{model}");
    }
}
/// test_codex.py::test_no_thread_when_codex_adds_the_users_own_instructions: Codex has no setting to leave out an AGENTS.md in its own
/// folder, so FreeHand says which file and stops.
#[test]
#[ignore = "starts the installed Codex client"]
fn test_no_thread_when_codex_adds_the_users_own_instructions() {
    let pc=Pc::new();
    let file=pc.codex_home().join("AGENTS.md");
    std::fs::write(&file,"HOST-AGENTS-5512").unwrap();
    let mut c=Chat::new(&pc,"own");
    let e=c.turn("never sent",c.with()).unwrap_err().msg();
    assert!(e.contains(&format!("{} to every chat",file.display())),"{e}");
    assert!(pc.api.sent().is_empty() && pc.clients().is_empty());
}
/// test_codex.py::test_long_result_arrives_whole
#[test]
#[ignore = "starts the installed Codex client"]
fn test_long_result_arrives_whole() {
    let pc=Pc::new();
    let output="line of shell output 0123456789\n".repeat(5000);
    pc.api.says(vec![wants("call_1","cat big")]);
    let mut c=Chat::new(&pc,"long");
    let whole=output.clone();
    c.turn("go",c.with_shell(move|_|(whole.clone(),0))).unwrap();
    let got=results(&pc.api.last());
    assert!(got==[result("call_1",&format!("Exit 0\n{output}"))],"{:?} characters arrived",got.iter().map(|r|crate::clen(s(&r.1))).collect::<Vec<_>>());
}

// ---- the gate ----
/// The installed client's own report passes it: shell_tool is off, and unified_exec alone stays on whatever Codex is told. The thread is
/// read-only and without network, the model is offered no command tool of Codex's, and the managed requirement is not read.
#[test]
#[ignore = "starts the installed Codex client"]
fn the_installed_client_passes_the_gate_and_offers_no_command_tool() {
    let pc=Pc::new();
    pc.api.says(vec![wants("c1","pwd")]);
    let mut c=Chat::new(&pc,"gate");
    c.turn("hello",c.with()).unwrap();
    let reports=pc.reports();
    assert!(!reports.is_empty());
    for on in &reports {
        assert_eq!((on.get("unified_exec"),on.get("shell_tool")),(Some(&true),Some(&false)));
        let left:Vec<&&str>=OFF.iter().filter(|n|on.get(**n)==Some(&true)).collect();
        assert_eq!(left,[&"unified_exec"]);
    }
    assert!(pc.asked("configRequirements/read").is_empty());
    // Read-only and without network: asked for by the app, and confirmed by the client.
    let asked:Vec<V>=pc.asked("thread/start").iter().map(|p|json!([p["sandbox"],p["approvalPolicy"]])).collect();
    let confirmed:Vec<V>=pc.heard().iter().filter(|(ours,f)|!*ours && f["result"]["thread"].is_object())
        .map(|(_,f)|json!([f["result"]["sandbox"]["type"],f["result"]["sandbox"]["networkAccess"],f["result"]["approvalPolicy"]])).collect();
    println!("asked for {asked:?}, confirmed {confirmed:?}");
    assert_eq!((asked,confirmed),(vec![json!(["read-only","never"])],vec![json!(["readOnly",false,"never"])]));
    let requests=pc.api.sent();
    assert_eq!(requests.len(),2);
    for d in &requests {assert_eq!(offered(d),[shell_tool()])}
}
/// The report is not the same whatever happens: a client that is left its own shell says so, and is given no prompt.
#[test]
#[ignore = "starts the installed Codex client"]
fn with_shell_tool_on_nothing_is_sent() {
    let pc=Pc::new();
    pc.change(|g|g.left_on=Some("shell_tool"));
    let mut c=Chat::new(&pc,"on");
    let ended=c.turn("never sent",c.with());
    assert_eq!(pc.reports()[0]["shell_tool"],true);
    let names:Vec<String>=pc.api.sent().iter().flat_map(offered).map(|t|s(&t[1]).into()).collect();
    assert!(names.is_empty(),"the model was offered {names:?}");
    assert_eq!(ended.unwrap_err().msg(),"Codex retained a restricted feature.");
    assert!(pc.api.sent().is_empty() && pc.asked("thread/start").is_empty() && pc.clients().is_empty());
}
/// The model menu's list, as codex_native::models asks for it: each model with its efforts. No thread is started for it.
#[test]
#[ignore = "starts the installed Codex client"]
fn the_client_lists_its_models() {
    let pc=Pc::new();
    let folder=pc.root.join("temp");
    let wire=guarded(&folder,||process::discovery(client_exe(),&folder)).unwrap();
    let found=Connection::new(recorded(wire,&folder),Stop::new()).models().unwrap();
    println!("{} models",found.len());
    assert!(!found.is_empty() && found.values().all(|m|!arr(&m["efforts"]).is_empty() && m["reasoning"]==true));
    assert!(pc.clients().is_empty() && pc.asked("thread/start").is_empty() && pc.api.sent().is_empty());
}
/// The two things these tests put in the client's mouth are checked: with its own words in their place nothing is sent.
#[test]
#[ignore = "starts the installed Codex client"]
fn without_a_sign_in_or_openai_as_the_provider_nothing_is_sent() {
    for (signed_in,named,why) in [(false,true,"Sign in to Codex with ChatGPT first."),
        (true,false,"Codex provider, search or notification isolation could not be verified.")] {
        let pc=Pc::new();
        pc.change(|g|(g.signed_in,g.named)=(signed_in,named));
        let mut c=Chat::new(&pc,"refused");
        assert_eq!(c.turn("never sent",c.with()).unwrap_err().msg(),why);
        assert!(pc.api.sent().is_empty() && pc.asked("thread/start").is_empty() && pc.clients().is_empty());
    }
}

/// The owner's config.toml has settings this Codex does not know. Codex says so when it starts and again for every thread, and on a thread
/// it opens again it does before it answers. The owner reads nothing of it, and the chat keeps its thread.
#[test]
#[ignore = "starts the installed Codex client"]
fn settings_that_codex_does_not_know_disturb_nothing() {
    for (n,config) in [(1,"[computer_use.windows]\nalways_allowed_app_ids = []\n"),
        (5,"alpha = 1\nbeta = 2\ngamma = 3\n[computer_use.windows]\nalways_allowed_app_ids = []\n[windows]\nsandbox_private_desktop = false\n")] {
        let pc=Pc::new();
        std::fs::write(pc.codex_home().join("config.toml"),config).unwrap();
        let mut c=Chat::new(&pc,"settings");
        pc.api.says(vec![wants("c1","pwd")]);
        c.turn("one",c.with()).unwrap();
        let sid=c.thread();
        c.turn("two",c.with()).unwrap();
        c.reopen();
        c.turn("three",c.with()).unwrap();
        assert_eq!((c.thread(),pc.asked("thread/start").len(),pc.asked("thread/resume").len()),(sid,1,1));
        assert_eq!((c.ran().len(),c.shown("notice")),(1,vec![]));
        let start=format!("Codex is ignoring {n} unrecognized configuration setting");
        let notices=[("configWarning","summary"),("warning","message")].map(|(kind,at)|pc.told(kind).iter().map(|p|s(&p[at]).to_string()).collect::<Vec<_>>());
        println!("{} at a start, {} with a thread: {:?}",notices[0].len(),notices[1].len(),notices[1].first());
        assert!(notices.iter().all(|all|all.len()>1 && all.iter().all(|x|x.starts_with(&start))),"{notices:?}");
        assert_eq!(said(&pc.api.last())[1..],[by("user","one"),by("assistant","VM_OK"),by("user","two"),by("assistant","VM_OK"),by("user","three")]);
    }
}

// ---- owner turns ----
/// Two owner turns in one process and one thread. A result reaches the model as the VM wrote it, under its own call, and Codex is told
/// which command failed.
#[test]
#[ignore = "starts the installed Codex client"]
fn results_reach_the_model_byte_for_byte() {
    const ODD:&str="Zo\u{eb} said \"no\", 'maybe' and `yes`: 100 % of C:\\tmp\\new $HOME\r\n\t\u{6f22}\u{5b57} \u{1f642}\u{2028}\u{1b}[31mred\u{1b}[0m\u{0}\n\n";
    const SCRIPT:&str="printf '%s\\n' \"Zo\u{eb}\" | grep -c \"o\" &&\r\n\techo '\u{6f22}\u{5b57} \\\\'";
    let vm=|script:&str|match script {SCRIPT=>(ODD.to_string(),0),"true"=>(String::new(),0),_=>("cat: x: No such file or directory\n".to_string(),1)};
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"bytes");
    pc.api.says(vec![wants("c1",SCRIPT)]);
    pc.api.says(vec![says("One.")]);
    c.turn("first prompt",c.with_shell(vm)).unwrap();
    let (sid,worker)=(c.thread(),pc.clients());
    for items in [vec![wants("c2","true")],vec![wants("c3","cat x")],vec![says("Two, Zo\u{eb} \u{1f642}.")]] {pc.api.says(items)}
    c.turn("second prompt",c.with_shell(vm)).unwrap();
    assert_eq!((worker.len(),pc.clients(),c.thread()),(1,worker,sid));
    assert_eq!(c.ran(),[SCRIPT,"true","cat x"]);
    let last=pc.api.last();
    assert_eq!(results(&last),[result("c1",&format!("Exit 0\n{ODD}")),result("c2","Exit 0\n"),result("c3","Exit 1\ncat: x: No such file or directory\n")]);
    assert_eq!(said(&last)[1..],[by("user","first prompt"),by("assistant","One."),by("user","second prompt")]);
    let good:Vec<bool>=pc.heard().iter().filter(|(out,f)|*out && f["result"]["contentItems"].is_array()).map(|(_,f)|f["result"]["success"]==true).collect();
    assert_eq!(good,[true,true,false]);
    assert_eq!((c.answer().as_str(),c.shown("delta").concat().as_str()),("Two, Zo\u{eb} \u{1f642}.","One.Two, Zo\u{eb} \u{1f642}."));
}
/// Stop while the model is still answering: the process is gone at once, what was done and what it cost stay in the chat, and the half
/// answer does not. The next turn goes on from there, and the old command does not run again.
#[test]
#[ignore = "starts the installed Codex client"]
fn stop_ends_the_client_and_the_next_turn_goes_on() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"stopped");
    pc.api.says(vec![wants("c1","make all")]);
    pc.api.then(Reply::Hangs("Half an answer"));
    let w=c.with();
    let (shown,stop)=(c.shown.clone(),w.stop.clone());
    let owner=std::thread::spawn(move||{
        let until=Instant::now()+Duration::from_secs(30);
        while Instant::now()<until && !shown.lock().unwrap().iter().any(|x|x.0=="delta") {std::thread::sleep(Duration::from_millis(5))}
        stop.set();
        Instant::now()
    });
    assert_eq!(c.turn("first prompt",w).unwrap_err(),Fail::Stopped);
    assert!(pc.clients().is_empty());
    let took=owner.join().unwrap().elapsed();
    println!("the client was gone {} ms after Stop",took.as_millis());
    assert!(took<Duration::from_secs(2));
    {
        let (lock,bell)=&*pc.api.seen;
        let (seen,_)=bell.wait_timeout_while(lock.lock().unwrap(),Duration::from_secs(5),|s|s.hung_up==0).unwrap();
        assert_eq!((seen.waiting,seen.hung_up),(1,1));
    }
    assert_eq!((c.ended().as_str(),c.cursor()),("Stopped.",V::Null));
    {
        let l=c.sess.lock().unwrap();
        assert_eq!(l.messages.iter().map(|m|s(&m["role"])).collect::<Vec<_>>(),["user","assistant","user"]);
        assert_eq!((l.tokens,l.partial_usage),(108,true)); // The first request's. The second one was never finished.
    }
    c.turn("go on",c.with()).unwrap();
    assert_eq!((c.ran(),c.answer().as_str()),(vec!["make all".to_string()],"VM_OK"));
    let told=retold(&pc.api.last());
    for once in ["first prompt","make all","Exit 0","go on"] {assert_eq!(told.matches(once).count(),1,"{once} in {told}")}
    assert!(!told.contains("Half") && !std::fs::read_to_string(&c.path).unwrap().contains("Half"));
}
/// A chat closed right after every answer, and opened again by a new process each time, keeps its thread. The model is given each earlier
/// word and result exactly once.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_chat_closed_after_every_answer_loses_nothing() {
    const TURNS:usize=6;
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"closed");
    let (mut words,mut found,mut threads)=(vec![by("developer",&crate::provider::brief("",""))],vec![],vec![]);
    for n in 0..TURNS {
        pc.api.says(vec![wants(&format!("c{n}"),&format!("step {n}"))]);
        pc.api.says(vec![says(&format!("Answer {n}."))]);
        c.turn(&format!("prompt {n}"),c.with_shell(|script|(format!("did {script}\n"),0))).unwrap();
        words.push(by("user",&format!("prompt {n}")));
        found.push(result(&format!("c{n}"),&format!("Exit 0\ndid step {n}\n")));
        let last=pc.api.last();
        assert_eq!((said(&last),results(&last)),(words.clone(),found.clone()));
        words.push(by("assistant",&format!("Answer {n}.")));
        threads.push(c.thread());
        c.reopen();
        assert!(job::left(Duration::from_secs(2)).is_empty());
    }
    assert!(threads.iter().all(|t|*t==threads[0]) && !threads[0].is_empty());
    assert_eq!((pc.asked("thread/start").len(),pc.asked("thread/resume").len()),(1,TURNS-1));
    assert_eq!((c.ran().len(),c.shown("notice")),(TURNS,vec![]));
}
/// A client that dies between two turns is not missed: another opens the same thread. In the middle of an answer the owner reads that it is
/// gone, with its exit code, and the next turn goes on from the ledger.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_client_that_dies_costs_one_answer_at_most() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"died");
    pc.api.says(vec![wants("c1","make all")]);
    c.turn("first prompt",c.with()).unwrap();
    let sid=c.thread();
    for id in pc.clients() {job::end(id)}
    assert!(job::left(Duration::from_secs(2)).is_empty());
    c.turn("second prompt",c.with()).unwrap();
    assert_eq!((c.thread(),pc.asked("thread/resume").len(),c.shown("notice")),(sid,1,vec![]));
    assert_eq!(said(&pc.api.last())[1..],[by("user","first prompt"),by("assistant","VM_OK"),by("user","second prompt")]);
    pc.api.then(Reply::Hangs("Half an answer"));
    let (shown,from)=(c.shown.clone(),c.shown.lock().unwrap().len());
    let crash=std::thread::spawn(move||{
        let until=Instant::now()+Duration::from_secs(30);
        while Instant::now()<until && !shown.lock().unwrap()[from..].iter().any(|x|x.0=="delta") {std::thread::sleep(Duration::from_millis(5))}
        for (id,_) in job::members().iter().filter(|(_,name)|name=="codex.exe") {job::end(*id)}
    });
    let e=c.turn("third prompt",c.with()).unwrap_err().msg();
    crash.join().unwrap();
    assert_eq!(e,format!("{GONE} (exit 1)"));
    assert!(c.cursor().is_null() && pc.clients().is_empty());
    c.turn("go on",c.with()).unwrap();
    assert_eq!((c.answer().as_str(),c.ran()),("VM_OK",vec!["make all".to_string()]));
    let told=retold(&pc.api.last());
    for once in ["first prompt","make all","second prompt","third prompt","go on"] {assert_eq!(told.matches(once).count(),1,"{once} in {told}")}
}
/// Three chats start at once in a new project folder, each with a client of its own on the one Codex folder. None is given another's words.
#[test]
#[ignore = "starts the installed Codex client"]
fn chats_that_run_at_once_do_not_disturb_each_other() {
    use std::sync::atomic::{AtomicBool,Ordering::SeqCst};
    let (pc,together)=(Pc::new(),AtomicBool::new(false));
    let threads:HashSet<String>=std::thread::scope(|all|{
        let (pc,together)=(&pc,&together);
        let going:Vec<_>=["red","green","blue"].into_iter().map(|name|all.spawn(move||{
            let mut c=Chat::new(pc,name);
            for n in 1..=3 {c.turn(&format!("{name} {n}"),c.with()).unwrap()}
            assert!(c.shown("notice").is_empty());
            // Each keeps its client until all three were seen side by side.
            let until=Instant::now()+Duration::from_secs(20);
            while !together.load(SeqCst) && Instant::now()<until {
                if pc.clients().len()==3 {together.store(true,SeqCst)} else {std::thread::sleep(Duration::from_millis(10))}
            }
            c.thread()
        })).collect();
        going.into_iter().map(|t|t.join().unwrap()).collect()
    });
    assert!(together.load(SeqCst) && threads.len()==3 && !threads.contains(""));
    let requests=pc.api.sent();
    assert_eq!(requests.len(),9);
    for d in &requests {
        let words:Vec<String>=said(d).into_iter().filter(|w|w.0=="user").map(|w|w.1).collect();
        let name=words[0].split(' ').next().unwrap();
        assert_eq!(words,(1..=words.len()).map(|n|format!("{name} {n}")).collect::<Vec<_>>());
    }
}
/// Codex has lost the thread. The owner is told once, one new thread is given the chat from the ledger, and nothing runs again.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_thread_codex_has_lost_is_built_again_once() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"lost");
    pc.api.says(vec![wants("c1","make all")]);
    c.turn("first prompt",c.with()).unwrap();
    let old=c.thread();
    c.reopen();
    assert!(job::left(Duration::from_secs(2)).is_empty());
    std::fs::remove_dir_all(pc.codex_home().join("sessions")).unwrap();
    c.turn("after the loss",c.with()).unwrap();
    let new=c.thread();
    assert!(new!=old && !new.is_empty());
    assert_eq!(c.shown("notice"),["Native Codex history expired. Restoring from the FreeHand conversation."]);
    let told=retold(&pc.api.last());
    for once in ["first prompt","make all","fixture-123","VM_OK","after the loss"] {assert_eq!(told.matches(once).count(),1,"{once} in {told}")}
    c.turn("and on",c.with()).unwrap();
    assert_eq!((c.thread(),c.ran()),(new,vec!["make all".to_string()]));
    assert_eq!((pc.asked("thread/start").len(),pc.asked("thread/resume").len(),c.shown("notice").len()),(2,1,1));
}
/// The step limit ends a turn between two calls of one reply. The process waits, and gets the owed result with the owner's next words, as
/// one answer in two parts. Then the second call comes.
#[test]
#[ignore = "starts the installed Codex client"]
fn the_owners_next_words_go_in_with_an_owed_result() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"owed");
    pc.api.says(vec![wants("c1","one"),wants("c2","two")]);
    let e=c.turn("first prompt",With{steps:1,..c.with()}).unwrap_err().msg();
    assert_eq!(e,"Paused at 1 steps. Send \u{201c}continue\u{201d} to resume.");
    assert_eq!((c.cursor()["pending"].as_str(),c.ran()),(Some("c1"),vec!["one".to_string()]));
    let worker=pc.clients();
    c.turn("continue",c.with()).unwrap();
    assert_eq!((worker.len(),pc.clients()),(1,worker));
    assert_eq!(c.ran(),["one","two"]);
    let last=pc.api.last();
    let owed=json!([{"type":"input_text","text":"Exit 0\nfixture-123\n[Step limit reached.]"},{"type":"input_text","text":"continue"}]);
    assert_eq!(results(&last),[("c1".to_string(),owed),result("c2","Exit 0\nfixture-123")]);
    assert_eq!(said(&last)[1..],[by("user","first prompt")]);
    assert_eq!((pc.api.sent().len(),pc.asked("turn/start").len()),(2,1));
}
/// The ledger's tokens for a turn with two calls are the ones the provider reported. Codex passes a report on when the call it came with is
/// done, so it counts for the next step. Tokens written to the cache are added to the input, as in Python.
#[test]
#[ignore = "starts the installed Codex client"]
fn the_ledger_counts_what_the_provider_reported() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"usage");
    pc.api.then(Reply::Says(vec![wants("c1","one")],used(1000,600,50,20)));
    pc.api.then(Reply::Says(vec![wants("c2","two")],used(1200,1000,0,30)));
    pc.api.then(Reply::Says(vec![says("Done.")],used(1300,1200,10,40)));
    c.turn("count",c.with()).unwrap();
    let l=c.sess.lock().unwrap();
    let rows:Vec<&V>=l.events.iter().filter(|e|e["kind"]=="usage").map(|e|&e["value"]).collect();
    let sum=|k:&str|rows.iter().map(|r|r[k].as_u64().unwrap()).sum::<u64>();
    assert_eq!(["input_tokens","output_tokens","cache_creation_input_tokens","cache_read_input_tokens"].map(sum),[400+200+100,20+30+40,50+10,600+1000+1200]);
    assert_eq!((rows.len(),l.tokens,l.cached),(2,3650,2800));
    // The context meter shows the last request alone, against the size Codex reports for the model.
    assert_eq!(l.used,1300+40+10);
    let size=pc.told("thread/tokenUsage/updated")[0]["tokenUsage"]["modelContextWindow"].as_u64().unwrap();
    println!("the model's context has {size} tokens");
    assert_eq!(c.shown("seen").last(),Some(&format!("{} {size}",listed()[0])));
}
/// A model's reasoning goes back to the provider and nowhere else: not to the window, and not into the chat's file. What it says before a
/// call, which its provider marks as commentary, is part of the chat like any answer.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_thought_stays_between_codex_and_the_provider() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"thought");
    let mut before=says("I look first.");
    before["phase"]=json!("commentary");
    pc.api.says(vec![json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"THOUGHT-WORDS"}],"encrypted_content":"VEhPVUdIVA=="}),before,wants("c1","pwd")]);
    c.turn("think",c.with()).unwrap();
    assert_eq!(pc.told("item/completed").iter().find(|p|p["item"]["type"]=="agentMessage").unwrap()["item"]["phase"],"commentary");
    assert_eq!(c.sess.lock().unwrap().messages[1]["content"],json!([text("I look first."),{"type":"tool_use","id":"c1","name":"shell","input":{"script":"pwd"}}]));
    assert!(c.shown("notice").is_empty() && !c.thread().is_empty());
    let back:Vec<V>=arr(&pc.api.last()["input"]).iter().filter(|i|i["type"]=="reasoning").map(|i|i["encrypted_content"].clone()).collect();
    assert_eq!(back,["VEhPVUdIVA=="]);
    let file=std::fs::read_to_string(&c.path).unwrap();
    assert!(!file.contains("THOUGHT") && !file.contains("VEhPVUdIVA"));
    assert!(c.shown.lock().unwrap().iter().all(|x|!x.1.contains("THOUGHT")));
}
/// Codex keeps an effort for later turns. Back at the default, a new process opens the same thread, and the request is what it was before.
#[test]
#[ignore = "starts the installed Codex client"]
fn the_default_effort_comes_back_on_the_same_thread() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"effort");
    let mut asked=vec![];
    let mut threads=vec![];
    for level in ["default","high","default"] {
        c.turn("go",With{cfg:json!({"prefs":{"effort":level}}),..c.with()}).unwrap();
        asked.push(pc.api.last()["reasoning"]["effort"].clone());
        threads.push(c.thread());
    }
    println!("efforts sent: {asked:?}, and Codex repeated the settings {} times",pc.told("thread/settings/updated").len());
    assert!(threads.iter().all(|t|*t==threads[0]) && c.shown("notice").is_empty());
    assert_eq!((&asked[1],&asked[2]),(&json!("high"),&asked[0]));
}

// ---- handoffs ----
const MEMO:&str="Goal, decisions, verified state, files and the next action are all written down here.";
/// "Summarize now" on a saved thread: the same process and thread write the handoff from what they hold, and then end. The next turn starts a
/// thread that is given the handoff.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_saved_thread_writes_its_own_handoff() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"handoff");
    pc.api.says(vec![wants("c1","make all")]);
    c.turn("first prompt",c.with()).unwrap();
    let sid=c.thread();
    pc.api.says(vec![says(MEMO)]);
    c.compact().unwrap();
    let last=pc.api.last();
    let asked=format!("{}{}",crate::prompt::HANDOFF,crate::provider::NATIVE_HANDOFF);
    assert_eq!(said(&last)[1..],[by("user","first prompt"),by("assistant","VM_OK"),by("user",&asked)]);
    assert_eq!(results(&last),[result("c1","Exit 0\nfixture-123")]);
    assert_eq!((pc.asked("thread/start").len(),pc.asked("thread/resume").len()),(1,0));
    assert!(pc.asked("turn/start").iter().all(|p|p["threadId"]==sid));
    assert_eq!((c.memory().as_str(),c.cursor(),pc.clients()),(MEMO,V::Null,vec![]));
    c.turn("go on",c.with()).unwrap();
    let all=said(&pc.api.last());
    assert!(all.len()==2 && all[1].1.contains(MEMO) && all[1].1.contains("go on") && !all[1].1.contains("make all"),"{all:?}");
    assert!(c.thread()!=sid && c.ran()==["make all"]);
}
/// A chat with no thread to ask: the handoff is written in a thread of its own that is offered no tool and is not saved. A model that calls
/// the shell there gets nothing run.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_question_asked_once_offers_no_tool_and_leaves_nothing() {
    let pc=Pc::new();
    for (name,replies) in [("asked",vec![vec![says(MEMO)]]),("calls",vec![vec![wants("c1","make all")],vec![says(MEMO)]])] {
        let mut c=Chat::new(&pc,name);
        c.sess.lock().unwrap().message("user",vec![text("loose words")],V::Null).unwrap();
        let from=pc.api.sent().len();
        for items in replies {pc.api.says(items)}
        c.compact().unwrap();
        assert_eq!((c.memory().as_str(),c.ran().len(),pc.clients().len()),(MEMO,0,0));
        for d in &pc.api.sent()[from..] {
            assert!(offered(d).is_empty(),"{:?}",offered(d));
            let words=said(d);
            assert!(words[..words.len()-1].iter().all(|w|*w==by("developer",PLAIN)),"{words:?}");
            assert!(words.last().unwrap().1.contains("loose words"));
        }
        println!("{name}: the instructions were in the request {} times, results {:?}",said(&pc.api.last()).len()-1,results(&pc.api.last()));
    }
    let starts=pc.asked("thread/start");
    assert!(starts.len()==2 && starts.iter().all(|p|p["ephemeral"]==true && p.get("dynamicTools").is_none() && !Path::new(s(&p["cwd"])).exists()));
    assert!(!pc.codex_home().join("sessions").exists());
}

// ---- what a model or a provider can do wrong ----
const NO_ANSWER:&str="Codex returned no answer. No command ran. If this repeats, open Codex once so it saves its model list, then try again.";
/// A model that asks for one of Codex's own commands gets none. Codex refuses it in the next request, or drops it. The app is not asked,
/// nothing runs on Windows, and the chat goes on.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_command_of_codexs_own_never_runs() {
    let pc=Pc::new();
    let mark=pc.root.join("reached.txt");
    let echo=format!("echo reached> \"{}\"",mark.display());
    let patch="*** Begin Patch\n*** Add File: reached.txt\n+reached\n*** End Patch";
    for (name,item,refused) in [
        ("exec_command",function("exec_command","h",json!({"cmd":format!("cmd.exe /c {echo}"),"yield_time_ms":1000})),true),
        ("shell_command",function("shell_command","h",json!({"command":format!("cmd.exe /c {echo}")})),true),
        ("apply_patch",json!({"type":"custom_tool_call","id":"ct_h","call_id":"h","name":"apply_patch","input":patch,"status":"completed"}),true),
        ("local_shell_call",json!({"type":"local_shell_call","id":"ls_h","call_id":"h","status":"completed","action":{"type":"exec","command":["cmd.exe","/c",echo]}}),false)] {
        let mut c=Chat::new(&pc,name);
        pc.api.says(vec![item]);
        let done=c.turn("go",c.with());
        if refused {
            done.unwrap();
            let last=pc.api.last();
            let output=arr(&last["input"]).iter().find(|i|i["call_id"]=="h" && i.get("output").is_some()).map(|i|s(&i["output"]).to_string());
            println!("{name}: {output:?}");
            assert!(output.is_some_and(|o|o.starts_with("unsupported ")));
        } else {
            assert_eq!(done.unwrap_err().msg(),NO_ANSWER);
        }
        c.turn("and then",c.with()).unwrap();
        assert_eq!((c.answer().as_str(),c.ran().len()),("VM_OK",0));
        assert!(!mark.exists() && std::fs::read_dir(pc.project().join("codex-work")).unwrap().next().is_none());
        assert!(job::members().iter().all(|(_,n)|n=="codex.exe" || n=="conhost.exe"),"{:?}",job::members());
    }
}
/// organic.shell: a call without a script. Nothing runs, the owner reads so, and the next turn goes on.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_shell_call_without_a_script_runs_nothing() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"incomplete");
    pc.api.says(vec![function("shell","c1",json!({"command":["bash","-lc","ls"]}))]);
    assert_eq!(c.turn("go",c.with()).unwrap_err().msg(),"Unexpected or incomplete shell call. No command ran.");
    assert!(pc.clients().is_empty() && c.cursor().is_null());
    c.turn("and then",c.with()).unwrap();
    assert_eq!((c.answer().as_str(),c.ran().len()),("VM_OK",0));
}
/// Why the provider refused reaches the owner in Codex's words (codex_cli.py:411). The next turn goes on from the ledger, and the command
/// that had run does not run again.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_refusal_by_the_provider_reaches_the_owner() {
    let pc=Pc::new();
    let limit=json!({"error":{"type":"usage_limit_reached","message":"The usage limit has been reached","plan_type":"plus","resets_in_seconds":7200}});
    let bad=json!({"error":{"message":"FIXTURE-REFUSAL","type":"invalid_request_error","param":null,"code":"invalid_value"}});
    for (name,status,body,why) in [("limit",429,limit,"You\u{2019}ve hit your usage limit."),("refused",400,bad,"FIXTURE-REFUSAL")] {
        let mut c=Chat::new(&pc,name);
        pc.api.says(vec![wants("c1","make all")]);
        pc.api.then(Reply::Refuses(status,body));
        let e=c.turn("first prompt",c.with()).unwrap_err().msg();
        println!("{status}: {e}");
        assert!(e.starts_with("Codex failed. ") && e.contains(why)
            && e.ends_with(" Check /codex, model access, effort and plan limits. The next turn will rebuild from FreeHand history."),"{e}");
        assert_eq!((c.ended(),c.cursor(),pc.clients()),(e,V::Null,vec![]));
        c.turn("go on",c.with()).unwrap();
        assert_eq!((c.answer().as_str(),c.ran()),("VM_OK",vec!["make all".to_string()]));
        let told=retold(&pc.api.last());
        for once in ["first prompt","make all","go on"] {assert_eq!(told.matches(once).count(),1,"{once} in {told}")}
    }
}
/// Codex asks again when an answer breaks off. The owner gets the whole answer, a call in it runs once, and the thread is not used again, as
/// Python has it after any event it does not know. When every try breaks off, the owner reads why.
#[test]
#[ignore = "starts the installed Codex client"]
fn an_answer_that_breaks_off_is_asked_for_again() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"broken");
    pc.api.then(Reply::Breaks("Half an answer"));
    pc.api.says(vec![wants("c1","make all")]);
    c.turn("first prompt",c.with()).unwrap();
    assert_eq!((c.answer().as_str(),c.ran()),("VM_OK",vec!["make all".to_string()]));
    assert_eq!(c.shown("notice"),["Codex: event error stripped; native resume invalidated."]);
    assert!(!std::fs::read_to_string(&c.path).unwrap().contains("Half"));
    assert_eq!((pc.api.sent().len(),pc.asked("thread/start").len()),(3,2));
    assert!(retold(&pc.api.last()).contains("make all"));
    drop(c);

    let mut c=Chat::new(&pc,"always");
    for _ in 0..6 {pc.api.then(Reply::Breaks("Half an answer"))}
    let (from,began)=(pc.api.sent().len(),Instant::now());
    let e=c.turn("first prompt",c.with()).unwrap_err().msg();
    println!("{} requests in {} ms: {e}",pc.api.sent().len()-from,began.elapsed().as_millis());
    assert!(e.starts_with("Codex failed. stream disconnected before completion"),"{e}");
    assert_eq!((c.ended(),pc.clients()),(e,vec![]));
    c.turn("go on",c.with()).unwrap();
    assert_eq!(c.answer(),"VM_OK");
}
/// Codex shortens its own copy of a chat that nearly fills the model. The turn goes on, nothing of the shortened copy is in the chat, and
/// the next turn starts a new thread from the ledger.
#[test]
#[ignore = "starts the installed Codex client"]
fn a_copy_that_codex_shortened_is_not_used() {
    let pc=Pc::new();
    let mut c=Chat::new(&pc,"full");
    pc.api.then(Reply::Says(vec![wants("c1","make all")],used(250_000,0,0,8)));
    pc.api.says(vec![says("CODEX-MADE-SUMMARY")]);
    c.turn("first prompt",c.with()).unwrap();
    assert_eq!((c.answer().as_str(),c.ran()),("VM_OK",vec!["make all".to_string()]));
    assert_eq!(c.shown("notice"),["Codex: harness compaction stripped; native resume invalidated."]);
    assert!(pc.clients().is_empty() && c.cursor().is_null());
    println!("{} requests in the first turn",pc.api.sent().len());
    c.turn("go on",c.with()).unwrap();
    assert_eq!((c.answer().as_str(),c.ran().len(),pc.asked("thread/start").len()),("VM_OK",1,2));
    let told=retold(&pc.api.last());
    for once in ["first prompt","make all","go on"] {assert_eq!(told.matches(once).count(),1,"{once} in {told}")}
    assert!(!told.contains("CODEX-MADE") && !std::fs::read_to_string(&c.path).unwrap().contains("CODEX-MADE"));
    assert!(c.shown.lock().unwrap().iter().all(|x|!x.1.contains("CODEX-MADE")));
}
