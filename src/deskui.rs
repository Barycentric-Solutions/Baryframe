//! Read-only views of the chat ledger, matching deskui.py.
use crate::{arr,clen,cut,pystr,s,truthy,words,V};

/// _badge: the call header's status, from the first non-blank line of the whole result.
pub fn badge(output:&str,failed:bool)->String{
    let first=output.lines().map(str::trim).find(|x|!x.is_empty()).unwrap_or("");
    if first.starts_with("Exit "){cut(first,48)} else if failed {"Error".into()} else if first.is_empty(){"Done".into()} else {"OK".into()}
}
/// add_result's text[:lim]+'…': what the chat shows of a result, before its line break.
pub fn clip(content:&str,lim:usize)->String{ if clen(content)>lim {format!("{}…",cut(content,lim))} else {content.to_string()} }

/// One Bash call block. Every result for its id joins the body, the badge follows the newest one, and a failure
/// opens the call and keeps it on screen under Hide tools from then on, as TranscriptCalls does.
#[derive(Clone)]
pub struct Call {
    pub id:String, pub script:String, pub results:Vec<(String,bool)>, pub badge:String, pub failed:bool, pub folded:bool,
}
impl Call {
    pub fn new(id:&str,script:&str,folded:bool)->Self{
        Self{id:id.into(),script:script.into(),results:vec![],badge:String::new(),failed:false,folded}
    }
    /// shown is the clipped text with its line break; content is the whole result the badge is read from.
    pub fn finish(&mut self,content:&str,shown:&str,failed:bool){
        self.badge=badge(content,failed);
        self.results.push((shown.into(),failed));
        if failed { self.failed=true; self.folded=false; }
    }
    pub fn header(&self)->String{
        let mut lines=self.script.lines().map(str::trim).filter(|t|!t.is_empty());
        let first=lines.next().unwrap_or("(empty)").split_whitespace().collect::<Vec<_>>().join(" ");
        let suffix=if clen(&first)>64 || lines.next().is_some() {"…"} else {""};
        let mut h=format!("{} $ {}{}",if self.folded {"▸"}else{"▾"},cut(&first,64),suffix);
        if !self.badge.is_empty(){h+=" · ";h+=&self.badge}
        h+"\n"
    }
    /// The header carries the 'tool' tag until the call fails.
    pub fn visible(&self,hidden:bool)->bool{self.failed || !hidden}
}

/// What app.py writes into its Tk Text: tagged text, and call blocks. Hide tools elides the 'tool' tag. A call's body
/// has its own elide tag, which outranks 'tool' in Tk, so a body shows exactly when the call is open; that is why
/// hiding tools folds every call that has not failed.
#[derive(Clone)]
pub enum Segment { Text(String,Vec<&'static str>), Call(Call) }
#[derive(Default)]
pub struct Transcript { pub segs:Vec<Segment>, pub hidden:bool }
pub type Piece<'a> = (std::borrow::Cow<'a,str>,Vec<&'static str>,bool);
impl Transcript {
    /// Returns the new segment's index.
    pub fn write(&mut self,text:&str,tags:&[&'static str])->usize{ self.segs.push(Segment::Text(text.into(),tags.to_vec())); self.segs.len()-1 }
    pub fn call_start(&mut self,call:Call)->usize{ self.segs.push(Segment::Call(call)); self.segs.len()-1 }
    /// add_result: the newest call with this id takes it. Without one it is an orphan line, 'err' or ('code','tool').
    /// Some(index of the call) or None when it became an orphan segment.
    pub fn call_result(&mut self,id:&str,content:&str,shown:&str,failed:bool)->Option<usize>{
        if !id.is_empty() {
            let found=self.segs.iter().rposition(|seg|matches!(seg,Segment::Call(c) if c.id==id));
            if let Some(i)=found { if let Segment::Call(c)=&mut self.segs[i] { c.finish(content,shown,failed) } return Some(i) }
        }
        self.write(shown,if failed {&["err"]} else {&["code","tool"]});
        None
    }
    /// toggle: Some(open now) when the index is a call.
    pub fn toggle(&mut self,index:usize)->Option<bool>{
        let Some(Segment::Call(c))=self.segs.get_mut(index) else { return None };
        c.folded=!c.folded;
        Some(!c.folded)
    }
    /// toggle_tools: hiding folds every call that has not failed (set_all(True)); showing them again unfolds nothing.
    pub fn tools(&mut self,hidden:bool){
        self.hidden=hidden;
        if hidden { self.set_all(true,false) }
    }
    pub fn set_all(&mut self,folded:bool,include_errors:bool){
        for seg in &mut self.segs { if let Segment::Call(c)=seg { if c.failed && !include_errors {continue} c.folded=folded } }
    }
    pub fn has_calls(&self)->bool{ self.segs.iter().any(|s|matches!(s,Segment::Call(_))) }
    /// What a segment puts on screen now: (text, tags, is a clickable call header).
    pub fn pieces(&self,index:usize)->Vec<Piece<'_>>{
        use std::borrow::Cow::{Borrowed,Owned};
        let mut out=vec![];
        match self.segs.get(index) {
            Some(Segment::Text(t,tags)) => if !(self.hidden && tags.contains(&"tool")) { out.push((Borrowed(t.as_str()),tags.clone(),false)) },
            Some(Segment::Call(c)) => {
                if c.visible(self.hidden) { out.push((Owned(c.header()),vec![if c.failed {"call_hdr_err"} else {"call_hdr"}],true)) }
                if !c.folded {
                    out.push((Owned(format!("$ {}\n",c.script)),vec!["code"],false));
                    for (r,bad) in &c.results { out.push((Borrowed(r.as_str()),vec![if *bad {"err"} else {"code"}],false)) }
                }
            }
            None => {}
        }
        out
    }
    pub fn visible_text(&self)->String{ (0..self.segs.len()).flat_map(|i|self.pieces(i)).map(|(t,_,_)|t.into_owned()).collect() }
}

/// deskui.TranscriptCalls' own interface (add_call numbers, toggle by number or id, adopt, clear) over the Transcript
/// the window draws, so the ported deskui tests exercise the same model. hide_tools sets the 'tool' elide alone,
/// without App.toggle_tools' folding, as those tests do.
pub struct TranscriptCalls {
    pub default_collapsed: bool,
    pub clip: usize,
    pub hide_tools: bool,
    seqs: Vec<(usize,usize)>,
    t: Transcript,
}
impl TranscriptCalls {
    pub fn new(collapsed: &str, clip: usize) -> Self {
        Self { default_collapsed: !collapsed.trim().eq_ignore_ascii_case("off"), clip, hide_tools: false, seqs: vec![], t: Transcript::default() }
    }
    pub fn adopt(&mut self, collapsed: Option<&str>, clip: Option<usize>) {
        if let Some(c) = collapsed { self.default_collapsed = !c.trim().eq_ignore_ascii_case("off"); }
        if let Some(lim) = clip { self.clip = lim; }
    }
    pub fn clear(&mut self) { self.seqs.clear(); self.t.segs.clear(); }
    pub fn is_empty(&self) -> bool { self.t.segs.is_empty() }
    pub fn add_call(&mut self, call_id: &str, script: &str) -> usize {
        let i = self.t.call_start(Call::new(call_id, script, self.default_collapsed));
        let n = self.seqs.len() + 1;
        self.seqs.push((n, i));
        n
    }
    pub fn add_result(&mut self, call_id: &str, content: &str, is_error: bool, clip: Option<usize>) -> Option<usize> {
        let shown = self::clip(content, clip.unwrap_or(self.clip)) + "\n";
        let i = self.t.call_result(call_id, content, &shown, is_error)?;
        self.seqs.iter().find(|(_, at)| *at == i).map(|(n, _)| *n)
    }
    pub fn toggle_seq(&mut self, key: usize) -> Option<bool> {
        let i = self.seqs.iter().find(|(n, _)| *n == key)?.1;
        self.t.toggle(i)
    }
    pub fn toggle_id(&mut self, id: &str) -> Option<bool> {
        let i = self.t.segs.iter().rposition(|seg| matches!(seg, Segment::Call(c) if c.id == id))?;
        self.t.toggle(i)
    }
    pub fn set_all(&mut self, collapsed: bool, include_errors: bool) { self.t.set_all(collapsed, include_errors) }
    pub fn visible_text(&mut self) -> String { self.t.hidden = self.hide_tools; self.t.visible_text() }
}

fn strings(v:&V)->Vec<String>{arr(v).iter().map(pystr).filter(|t|!t.is_empty()).collect()}
fn sections(text:&str)->[String;2] {
    let mut out=[String::new(),String::new()];
    let mut dest=None;
    for line in text.lines(){
        let t=line.trim();
        let n=t.bytes().take_while(|c|*c==b'#').count();
        if (1..=4).contains(&n) && t[n..].starts_with(char::is_whitespace) {
            let title=t[n..].trim().to_lowercase();
            dest=if title.starts_with("verified"){Some(0usize)}else if title.starts_with("inherited"){Some(1)}else{None};
        }else if let Some(i)=dest {out[i].push_str(line);out[i].push('\n');}
    }
    out.map(|v|v.trim().into())
}

pub fn compaction(events:&[V])->String{
    let Some(idx)=events.iter().rposition(|e|e["kind"]=="memory") else {
        return "No compaction has run in this chat yet.".into()
    };
    let e=&events[idx];
    let meta=&e["meta"];
    let writer=e["source"].as_str().unwrap_or("unknown");
    let why=meta["why"].as_str().filter(|s|!s.is_empty()).unwrap_or(match writer{"you"=>"manual","assistant"=>"session",_=>"not recorded"});
    let when=meta["at"].as_str().or(e["at"].as_str()).unwrap_or("not recorded");
    let range=match arr(&meta["source_range"]){
        [a,b] if a.is_i64() && b.is_i64()=>format!("#{a}..#{b}"),
        _=>"not recorded (legacy)".into()
    };
    // Reconstruct pins as they stood at the handoff, ignoring subsequent edits.
    let mut pins:Vec<(String,String,String)>=vec![];
    for event in &events[..idx] {
        if event["kind"]!="pin"{continue}
        let v=&event["value"];
        let slot=s(&v["slot"]).to_lowercase();
        if !matches!(slot.as_str(),"brief"|"ruling"){continue}
        let id=if truthy(&v["id"]){pystr(&v["id"])}else{slot.clone()};
        let pos=pins.iter().position(|(k,p,_)|k==&slot && p==&id);
        if v.get("active").is_some_and(|x|!truthy(x)) {
            if let Some(i)=pos{pins.remove(i);}
        }else if let Some(i)=pos{pins[i].2=s(&v["text"]).into()}
        else{pins.push((slot,id,s(&v["text"]).into()))}
    }
    let kept=|slot:&str|pins.iter().filter(|(k,_,t)|k==slot && !t.is_empty()).map(|(_,_,t)|t.clone()).collect::<Vec<_>>();
    let mut brief=kept("brief").join("\n");
    if brief.is_empty(){brief=s(&meta["brief"]).into()}
    let mut rulings=kept("ruling");
    if rulings.is_empty(){rulings=strings(&meta["rulings"])}
    let users=if meta["kept_user_turns"].is_array(){strings(&meta["kept_user_turns"])}
        else if meta["kept_users"].is_array(){strings(&meta["kept_users"])}
        else if let Some(n)=meta["kept_users"].as_u64().filter(|n|*n>0) {
            let mut rows=events[..idx].iter().rev().filter(|e|e["kind"]=="message" && truthy(&e["human"]))
                .take(n as usize).map(|e|words(&e["value"]["content"])).filter(|t|!t.is_empty()).collect::<Vec<_>>();
            rows.reverse();rows
        }else{
            let mut rows=vec![];
            if let Some(next)=events.get(idx+1).filter(|v|v["kind"]=="message" && truthy(&v["internal"])){
                let body=words(&next["value"]["content"]);
                if let Some((_,tail))=body.split_once("\n\nThe request, word for word:\n"){
                    rows.push(tail.split("\n\nResults of the shell calls").next().unwrap().trim().to_string());
                }else if let Some(tail)=body.strip_prefix("Continue this request from the handoff.\n"){
                    rows.push(tail.split("\n\nLatest shell results\n").next().unwrap().trim().to_string());
                }
            }
            rows
        };
    let legacy=if meta.as_object().is_some_and(|m|!m.is_empty()){""}else{" · legacy handoff (no structured meta)"};
    let yes=if meta["brief_preserved"].as_bool().unwrap_or(!brief.is_empty()){"yes"}else{"none"};
    let nu=meta["kept_users"].as_u64().unwrap_or(users.len() as u64);
    let nr=meta["rulings_count"].as_u64().unwrap_or(rulings.len() as u64);
    let mut out=format!("Last compaction (event #{idx}){legacy}\nWhen: {when} · Why: {why} · Writer: {writer} · Source range: {range}\nKept: {nu} user turn(s) · Brief: {yes} · Rulings: {nr}");
    if !brief.is_empty(){out+=&format!("\n\nBrief (verbatim):\n{brief}")}
    if !rulings.is_empty(){out+=&format!("\n\nRulings (verbatim):\n- {}",rulings.join("\n- "))}
    if !users.is_empty(){out+=&format!("\n\nKept user turns (verbatim):\n{}",users.join("\n---\n"))}
    let handoff=s(&e["value"]);
    let [verified,inherited]=sections(handoff);
    if verified.is_empty() && inherited.is_empty() && !handoff.is_empty(){out+=&format!("\n\nHandoff:\n{handoff}")}
    if !verified.is_empty(){out+=&format!("\n\nVerified:\n{verified}")}
    if !inherited.is_empty(){out+=&format!("\n\nInherited:\n{inherited}")}
    out
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::json;
    #[test]
    fn historical_pins_and_legacy_resumption(){
        let mut events=vec![json!({"kind":"pin","value":{"slot":"ruling","id":"p","text":"keep"}}),
            json!({"kind":"memory","source":"assistant","value":"# Verified\nA\n## Inherited\nB","meta":{"source_range":[0,0],"kept_user_turns":["Exact"]}}),
            json!({"kind":"pin","value":{"slot":"ruling","id":"p","active":false}})];
        let result=compaction(&events);
        for t in ["#0..#0","- keep","Exact","Verified:\nA","Inherited:\nB"]{assert!(result.contains(t))}
        events.push(json!({"kind":"memory","value":"legacy"}));
        events.push(json!({"kind":"message","internal":true,"value":crate::user(&crate::turn::resume("Task",Some("secret")))}));
        let result=compaction(&events);
        assert!(result.contains("legacy handoff") && result.contains("Task") && !result.contains("secret") && !result.contains("keep"));
    }
    #[test]
    fn failure_reveals_its_own_folded_command(){
        let mut a=Call::new("a","first   line\nsecond",true);
        let mut b=Call::new("b","other",true);
        b.finish("Exit 0\nok","Exit 0\nok\n",false);
        a.finish("Exit 2\nfailed","Exit 2\nfailed\n",true);
        assert_eq!(a.header(),"▾ $ first line… · Exit 2\n");
        assert!(a.visible(true) && !b.visible(true));
        assert_eq!(b.header(),"▸ $ other · Exit 0\n");
        // No result yet: no badge. _badge's other cases read the whole result, not the clipped one.
        assert_eq!(Call::new("c","x",true).header(),"▸ $ x\n");
        assert_eq!((badge("",false),badge("\n  \n",true),badge("  hello\nExit 1",false)),("Done".into(),"Error".into(),"OK".into()));
        assert_eq!(badge(&format!("  Exit 1: {}",  "x".repeat(60)),true),format!("Exit 1: {}","x".repeat(40)));
        let mut c=Call::new("c","x",true);
        c.finish("Exit 0: long first line","Ex…\n",false);
        assert_eq!(c.header(),"▸ $ x · Exit 0: long first line\n");
    }

    fn texts(t:&Transcript)->String{t.visible_text()}
    /// App.render's two halves for one call: the assistant's tool_use, then the tool_result.
    fn call(t:&mut Transcript,id:&str,script:&str,folded:bool)->usize{t.call_start(Call::new(id,script,folded))}
    fn result(t:&mut Transcript,id:&str,content:&str,failed:bool)->Option<usize>{t.call_result(id,content,&(clip(content,1800)+"\n"),failed)}

    #[test]
    fn test_calls_render_as_foldable_blocks_and_hide_tools_folds_them(){
        // test_wiring: a replayed call and its result; the header is the clickable line, tagged call_hdr.
        let mut t=Transcript::default();
        let i=call(&mut t,"t1","ls -la",true);
        assert_eq!(result(&mut t,"t1","Exit 0\nfile",false),Some(i));
        let pieces=t.pieces(i);
        assert_eq!(pieces.len(),1);
        assert_eq!((pieces[0].0.as_ref(),pieces[0].1.clone(),pieces[0].2),("▸ $ ls -la · Exit 0\n",vec!["call_hdr"],true));
        assert_eq!(t.toggle(i),Some(true));
        let pieces=t.pieces(i);
        assert_eq!(pieces.iter().map(|p|(p.0.as_ref(),p.1.clone(),p.2)).collect::<Vec<_>>(),
            vec![("▾ $ ls -la · Exit 0\n",vec!["call_hdr"],true),("$ ls -la\n",vec!["code"],false),("Exit 0\nfile\n",vec!["code"],false)]);
        // toggle_tools: hiding folds the open call and its header goes with the 'tool' tag.
        t.tools(true);
        assert!(matches!(&t.segs[i],Segment::Call(c) if c.folded));
        assert_eq!(texts(&t),"");
        // Showing tools again brings the header back, still folded.
        t.tools(false);
        assert_eq!(texts(&t),"▸ $ ls -la · Exit 0\n");
        assert_eq!(t.toggle(i+1),None);
    }
    #[test]
    fn a_second_result_joins_the_same_call_and_sets_the_badge(){
        // add_result finds the call by id whether or not it already has a result; the newest result sets the badge.
        let mut t=Transcript::default();
        let i=call(&mut t,"t1","make",false);
        call(&mut t,"t2","other",false);
        result(&mut t,"t1","Exit 0\nfirst",false);
        assert_eq!(result(&mut t,"t1","Exit 2\nsecond",false),Some(i));
        let shown=texts(&t);
        assert!(shown.starts_with("▾ $ make · Exit 2\n$ make\nExit 0\nfirst\nExit 2\nsecond\n▾ $ other\n$ other\n"),"{shown}");
        // A result for no call, or an empty id, is an orphan line: 'err' when it failed, else ('code','tool').
        assert_eq!(result(&mut t,"","loose",false),None);
        assert_eq!(result(&mut t,"nope","bad",true),None);
        assert!(matches!(&t.segs[2],Segment::Text(x,tags) if x=="loose\n" && tags==&vec!["code","tool"]));
        assert!(matches!(&t.segs[3],Segment::Text(x,tags) if x=="bad\n" && tags==&vec!["err"]));
        // The same id used again belongs to the newest call.
        let k=call(&mut t,"t1","again",true);
        assert_eq!(result(&mut t,"t1","Exit 0",false),Some(k));
        assert!(matches!(&t.segs[i],Segment::Call(c) if c.results.len()==2));
    }
    #[test]
    fn a_failure_stays_open_and_on_screen_under_hide_tools(){
        let mut t=Transcript::default();
        let ok=call(&mut t,"a","echo ok",false);
        let bad=call(&mut t,"b","false",true);
        t.write("note\n",&["info"]);
        t.write("$ raw\n",&["code","tool"]);
        result(&mut t,"a","Exit 0\nok",false);
        result(&mut t,"b","Exit 1\nboom",true);
        // The failure opened its folded call; the header turns call_hdr_err and the result is tagged 'err'.
        let p=t.pieces(bad);
        assert_eq!(p.iter().map(|p|(p.0.as_ref(),p.1.clone())).collect::<Vec<_>>(),
            vec![("▾ $ false · Exit 1\n",vec!["call_hdr_err"]),("$ false\n",vec!["code"]),("Exit 1\nboom\n",vec!["err"])]);
        t.tools(true);
        assert_eq!(texts(&t),"▾ $ false · Exit 1\n$ false\nExit 1\nboom\nnote\n");
        // A later good result keeps the call failed: still open, still shown, the badge from the newest result.
        result(&mut t,"b","Exit 0\nfixed",false);
        assert!(texts(&t).starts_with("▾ $ false · Exit 0\n$ false\nExit 1\nboom\nExit 0\nfixed\n"));
        // It may still be folded by hand, and its header stays.
        t.toggle(bad);
        assert_eq!(texts(&t),"▸ $ false · Exit 0\nnote\n");
        t.tools(false);
        assert_eq!(texts(&t),"▸ $ echo ok · Exit 0\n▸ $ false · Exit 0\nnote\n$ raw\n");
        assert!(matches!(&t.segs[ok],Segment::Call(c) if c.folded));
    }
    #[test]
    fn a_call_opened_while_tools_are_hidden_shows_its_body_as_tk_does(){
        // The call's body tag outranks 'tool' in Tk, so with bash_collapsed off a new call's body is on screen under
        // Hide tools while its header is not. Hiding tools again folds it.
        let mut t=Transcript::default();
        t.tools(true);
        let i=call(&mut t,"n","pwd",false);
        result(&mut t,"n","/root",false);
        assert_eq!(texts(&t),"$ pwd\n/root\n");
        assert!(t.pieces(i).iter().all(|p|!p.2));
        t.tools(true);
        assert_eq!(texts(&t),"");
    }

    #[test]
    fn test_default_collapsed_and_toggle() {
        let mut tc = TranscriptCalls::new("on", 1800);
        let n = tc.add_call("c1", "echo hello world\necho line2");
        tc.add_result("c1", "Exit 0\nhello world\nline2", false, None);
        let shown = tc.visible_text();
        assert!(shown.contains("▸ $ echo hello world… · Exit 0"), "{shown}");
        assert!(!shown.contains("echo line2"), "{shown}");
        // Expand reveals exact command and output.
        assert_eq!(tc.toggle_seq(n), Some(true));
        let shown = tc.visible_text();
        assert!(shown.contains("▾ $ echo hello world… · Exit 0"), "{shown}");
        assert!(shown.contains("$ echo hello world\necho line2"), "{shown}");
        assert!(shown.contains("Exit 0\nhello world\nline2"), "{shown}");
        // Collapse again hides body while keeping header.
        assert_eq!(tc.toggle_id("c1"), Some(false));
        let shown = tc.visible_text();
        assert!(shown.contains("▸ $ echo hello world… · Exit 0"), "{shown}");
        assert!(!shown.contains("echo line2"), "{shown}");
    }

    #[test]
    fn test_default_expanded_mode() {
        let mut tc = TranscriptCalls::new("off", 1800);
        tc.add_call("c1", "pwd");
        tc.add_result("c1", "Exit 0\n/data/project", false, None);
        let shown = tc.visible_text();
        assert!(shown.contains("▾ $ pwd · Exit 0"), "{shown}");
        assert!(shown.contains("/data/project"), "{shown}");
        tc.toggle_id("c1");
        let shown = tc.visible_text();
        assert!(shown.contains("▸ $ pwd · Exit 0"), "{shown}");
        assert!(!shown.contains("/data/project"), "{shown}");
    }

    #[test]
    fn test_hide_tools_preserves_err_failures() {
        let mut tc = TranscriptCalls::new("on", 1800);
        tc.add_call("ok1", "echo ok");
        tc.add_result("ok1", "Exit 0\nok-output", false, None);
        tc.add_call("bad1", "false_cmd");
        tc.add_result("bad1", "Exit 1\nfatal-boom", true, None);
        tc.add_result("orphan_ok", "orphan-passed", false, None);
        tc.add_result("orphan_err", "orphan-failed", true, None);
        // Error auto-expanded even when default collapsed is 'on'.
        let shown = tc.visible_text();
        assert!(shown.contains("▾ $ false_cmd · Exit 1"), "{shown}");
        assert!(shown.contains("fatal-boom"), "{shown}");
        // Global Hide tools hides normal calls + normal orphan, but NEVER hides errors.
        tc.hide_tools = true;
        let shown = tc.visible_text();
        assert!(!shown.contains("echo ok"), "{shown}");
        assert!(!shown.contains("ok-output"), "{shown}");
        assert!(!shown.contains("orphan-passed"), "{shown}");
        assert!(shown.contains("▾ $ false_cmd · Exit 1"), "{shown}");
        assert!(shown.contains("fatal-boom"), "{shown}");
        assert!(shown.contains("orphan-failed"), "{shown}");
        // Showing tools again restores normal call in its collapsed state.
        tc.hide_tools = false;
        let shown = tc.visible_text();
        assert!(shown.contains("▸ $ echo ok · Exit 0"), "{shown}");
        assert!(!shown.contains("ok-output"), "{shown}");
    }

    #[test]
    fn test_parallel_calls_clip_set_all_adopt_and_clear() {
        let mut tc = TranscriptCalls::new("on", 20);
        tc.add_call("t1", "echo first");
        tc.add_call("t2", "echo second");
        tc.add_result("t1", &format!("Exit 0\n{}", "A".repeat(40)), false, None);
        tc.add_result("t2", "Exit 0\nsecond-val", false, None);
        tc.set_all(false, false);
        let shown = tc.visible_text();
        assert!(shown.contains("▾ $ echo first · Exit 0"), "{shown}");
        assert!(shown.contains("▾ $ echo second · Exit 0"), "{shown}");
        assert!(shown.contains(&format!("{}…", "A".repeat(13))), "{shown}");
        assert!(shown.contains("second-val"), "{shown}");
        assert!(shown.find("echo first").unwrap() < shown.find("echo second").unwrap());
        tc.adopt(Some("off"), Some(100));
        assert!(!tc.default_collapsed);
        assert_eq!(tc.clip, 100);
        tc.clear();
        assert!(tc.is_empty());
        assert_eq!(tc.visible_text(), "");
    }

    #[test]
    fn test_empty_session() {
        assert_eq!(compaction(&[]), "No compaction has run in this chat yet.");
    }

    #[test]
    fn test_structured_meta_pins_and_sections() {
        let events = vec![
            json!({"kind": "pin", "value": {"slot": "brief", "id": "b1", "text": "Build pre-Rust deskui slice verbatim.", "active": true, "at": "2026-12-13T10:00:00Z"}}),
            json!({"kind": "pin", "value": {"slot": "ruling", "id": "r1", "text": "Zero on-disk folder nesting.", "active": true, "at": "2026-12-13T10:01:00Z"}}),
            json!({"kind": "pin", "value": {"slot": "ruling", "id": "r2", "text": "Old superseded ruling.", "active": true, "at": "2026-12-13T10:02:00Z"}}),
            json!({"kind": "pin", "value": {"slot": "ruling", "id": "r2", "text": "Old superseded ruling.", "active": false, "at": "2026-12-13T10:03:00Z"}}),
            json!({"kind": "message", "value": crate::user("Turn one older"), "human": true}),
            json!({"kind": "message", "value": crate::user("Turn two kept verbatim"), "human": true}),
            json!({"kind": "message", "value": crate::user("Turn three kept verbatim"), "human": true}),
            json!({
                "kind": "memory",
                "value": "## Verified\n- Ran unittest on deskui\n\n## Inherited\n- Wave 3 wires app.py",
                "source": "claude-sonnet-4-5",
                "meta": {
                    "at": "2026-12-13T10:10:00Z", "why": "session", "source_range": [0, 6],
                    "kept_users": 2, "brief_preserved": true, "rulings_count": 1,
                    "sections": ["verified", "inherited"]
                }
            }),
        ];
        let summary = compaction(&events);
        for expected in [
            "2026-12-13T10:10:00Z", "Why: session", "Writer: claude-sonnet-4-5", "#0..#6",
            "2 user turn(s)", "Brief: yes", "Rulings: 1",
            "Build pre-Rust deskui slice verbatim.", "Zero on-disk folder nesting.",
            "Turn two kept verbatim", "Turn three kept verbatim",
            "Verified:\n- Ran unittest on deskui", "Inherited:\n- Wave 3 wires app.py",
        ] {
            assert!(summary.contains(expected), "missing {expected:?} in:\n{summary}");
        }
        assert!(!summary.contains("Turn one older"));
        assert!(!summary.contains("Old superseded ruling."));
    }

    #[test]
    fn test_legacy_memory_without_meta() {
        let events = vec![
            json!({"kind": "message", "value": crate::user("Legacy ask"), "human": true}),
            json!({"kind": "memory", "value": "Plain legacy summary body.", "source": "you"}),
            json!({"kind": "message", "value": crate::user("Continue this request from the handoff.\nLegacy ask"), "internal": true}),
        ];
        let summary = compaction(&events);
        for expected in ["legacy handoff", "Writer: you", "Why: manual", "not recorded (legacy)", "Plain legacy summary body.", "Legacy ask"] {
            assert!(summary.contains(expected), "missing {expected:?} in:\n{summary}");
        }
    }
}
