//! Session.run and Session.compact from session.py: the model loop, shell dispatch and handoffs.
use std::sync::atomic::Ordering::SeqCst;
use crate::{ledger::*, prompt::*, *};
use std::time::Instant;

pub const FAULTS: u32 = 3;
pub const MIN_HANDOFF: usize = 40;
/// Mutable execution limits and live counters (session.Turn).
pub struct Turn { pub max_steps: u32, pub shell_timeout: u64, pub shell_mode: String, pub step: u32, pub limit: u64 }
/// A model route as the loop sees it (providers.backend).
pub trait Client: Send {
    fn stop(&self) -> Stop;
    fn call(&mut self, model: &str, messages: &[V], emit: &mut dyn FnMut(&str), summary: bool) -> Result<(Vec<V>, V, String)>;
    fn limit(&self) -> u64;
    fn writer(&self, model: &str) -> String { model.into() }
    /// client.public['max_output'] when FreeHand sets it.
    fn max_output(&self) -> Option<u64> { None }
    /// roomy(): widen the handoff budget for a second try; returns it. unroomy() restores.
    fn roomy(&mut self, _writer: &str) -> Option<u64> { None }
    fn unroomy(&mut self) {}
    fn strip_detail(&self) -> bool { false }
    /// Session.run: active.bind(self) names the chat a client works for (alternate.py cache key and thought signatures).
    fn bind(&mut self, _path: Option<&std::path::Path>) {}
    fn durable_cursor(&self) -> bool { false }
    fn restore_cursor(&mut self, _value: V) {}
    fn checkpoint(&self) -> Option<V> { None }
    fn take_partial_usage(&mut self)->Option<V>{None}
    /// hasattr(client.active, 'handoff'): a signed-in native conversation can write this chat's handoff itself.
    fn can_handoff(&self) -> bool { false }
    /// active.handoff(session, model, HANDOFF), given the ledger's messages.
    fn handoff(&mut self, _model: &str, _messages: &[V], _instruction: &str) -> Result<(Vec<V>, V, String)> {
        err("This route has no native conversation to write the handoff.")
    }
}
pub type Execute<'a> = dyn FnMut(&str, u64, &Stop) -> Result<(String, i32)> + 'a;
/// A host command: (text for the model, whether it is an error). Err is Stop, or a ledger that could not be written, and
/// ends the turn the way an interrupted shell call does.
pub type Action<'a> = Box<dyn FnMut(&str, &mut Turn, &Shared) -> Result<(String, bool)> + Send + 'a>;
pub type Actions<'a> = Vec<(String, Action<'a>)>;
/// A host command's line for "fh status", read when it is asked for: a subagent's count of calls left changes during a turn.
pub type Hint = std::sync::Arc<dyn Fn() -> String + Send + Sync>;
/// A host command that always answers, with nothing in it that Stop could interrupt.
pub fn plain<'a>(mut f: impl FnMut(&str, &mut Turn, &Shared) -> (String, bool) + Send + 'a) -> Action<'a> {
    Box::new(move |script: &str, turn: &mut Turn, sess: &Shared| Ok(f(script, turn, sess)))
}

pub fn valid_handoff(memo: &str) -> bool {
    let t = memo.trim();
    clen(t) >= MIN_HANDOFF && !t.contains('\0') && t.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count() >= 6
}
pub fn resume(prompt: &str, results: Option<&str>) -> String {
    format!("Continue this request from the handoff. It was already under way when the handoff was made, and the notes say how far it got: finish what is left of it and do not start it again.\n\nThe request, word for word:\n{prompt}{}",
            results.map(|r| format!("\n\nResults of the shell calls sent with the handoff:\n{r}")).unwrap_or_default())
}
fn room(cap: Option<u64>) -> String { cap.filter(|c| *c > 0).map(|c| format!(" ({} tokens, reasoning included)", commas(c))).unwrap_or_default() }
pub fn fault_note(reason: &str, cap: Option<u64>) -> String {
    match reason {
        "malformed" => "[Notice] Your last reply held a shell call that FreeHand could not accept, so no command in that reply ran. Call shell with one JSON object that has a string \"script\", then send the call again. If you were handing off, \"memory\" goes in that same object and \"script\" can be any short command.".into(),
        "cut_call" => format!("[Notice] Your last reply reached the output limit{} partway through a shell call, so no command in that reply ran. Send the call again in a shorter reply. Write a large file in several smaller calls.", room(cap)),
        _ => format!("[Notice] Your last reply reached the output limit{} before any text or shell call. Nothing ran. Think more briefly, then take one small step.", room(cap)),
    }
}
pub fn fault_stop(reason: &str, cap: Option<u64>) -> String {
    if reason == "malformed" {
        return format!("The model sent {FAULTS} replies in a row with a shell call FreeHand could not accept. No command in them ran. /stripped lists what was dropped. Send “continue” to try again, or choose another model.");
    }
    format!("The model reached its output limit{} {FAULTS} times in a row without finishing a step. Raise max_output in Settings, lower the effort, or choose a model that can write more. Send “continue” to try again.", room(cap))
}
/// session.fitted: a transcript cut to a token allowance, start and end kept.
pub fn fitted(record: &str, tokens: u64) -> (String, usize) {
    let keep = tokens as usize * 3;
    let chars: Vec<char> = record.chars().collect();
    if chars.len() <= keep { return (record.into(), 0) }
    let (head, gone) = (keep / 4, chars.len() - keep);
    let s: String = chars[..head].iter().collect::<String>() + &format!("\n[… {} characters left out here so that the transcript fits the model …]\n", commas(gone as u64)) + &chars[chars.len() - (keep - head)..].iter().collect::<String>();
    (s, gone)
}
pub fn command_name(script: &str) -> &str { py_split_max(script, 1).first().copied().unwrap_or("") }
pub fn action_cmd(script: &str, actions: &Actions) -> String {
    let name = command_name(script);
    if actions.iter().any(|(k, _)| k == name) || ["fh", "consult", "wake"].contains(&name) { name.into() } else { "shell".into() }
}
/// Only space and tab may separate command words: every other character must be printable, as Python's str.isprintable has it.
pub fn one_line(script: &str) -> bool { script.chars().all(|c| c == '\t' || printable_char(c)) }
fn sha16(t: &str) -> String { guest::sha256_hex(t.as_bytes())[..16].into() }
fn result(p: &V, t: &str, bad: bool) -> V { json!({"type": "tool_result", "tool_use_id": p["id"], "content": t, "is_error": bad}) }

/// session.dispatch: a host command by its first word, otherwise Bash in the guest.
pub fn dispatch(script: &str, actions: &mut Actions, turn: &mut Turn, sess: &Shared, execute: &mut Execute, timeout: &V, stop: &Stop) -> Result<(String, bool)> {
    let name = command_name(script).to_string();
    if let Some((_, act)) = actions.iter_mut().find(|(k, _)| *k == name) { return act(script.trim_matches([' ', '\t', '\r', '\n']), turn, sess) }
    if ["fh", "consult", "wake"].contains(&name.as_str()) { return Ok((format!("{name} disabled."), true)) }
    if script.len() > SCRIPT_BYTES || script.contains('\0') { return Ok(("Invalid script or script exceeds 256 KiB.".into(), true)) }
    { let e = sess.lock().unwrap().emit.clone(); e(Ev::Status("Running Bash".into())); }
    let int = timeout.as_i64().or(timeout.as_u64().map(|_| i64::MAX));
    let seconds = int.map_or(turn.shell_timeout, |t| t.clamp(1, MAX_TIMEOUT as i64) as u64);
    let strict = turn.shell_mode == "strict";
    let note = match int { Some(t) if seconds as i64 != t => format!(" [timeout_s clamped to {seconds}]"), None if !timeout.is_null() => " [Invalid timeout_s ignored.]".into(), _ => String::new() };
    let (out, code) = execute(&format!("{}{script}", if strict { STRICT } else { "" }), seconds, stop)?;
    Ok((format!("Exit {code}{}{note}\n{out}", if strict { " [strict]" } else { "" }), code != 0))
}

pub struct Run<'a> {
    pub model: String, pub prompt: String, pub steps: u32, pub wait: u64, pub mode: String, pub session_compact: bool,
    pub scheduled: Option<V>, pub mark: V, pub execute: Box<Execute<'a>>, pub actions: Actions<'a>,
}
fn chat(sess: &Shared) -> String { sess.lock().unwrap().path.file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default() }
fn status(sess: &Shared, ev: Ev) { let e = sess.lock().unwrap().emit.clone(); e(ev) }

/// Session.run, audited: one owner turn to its end, every outcome recorded in the ledger.
pub fn run(sess: &Shared, client: &mut dyn Client, mut r: Run) -> Result<()> {
    let (res, notices) = organic::capture(&chat(sess), client.strip_detail(), || run_inner(sess, client, &mut r));
    if !notices.is_empty() { let _ = sess.lock().unwrap().add("stripped", V::Array(notices), V::Null); }
    res
}
fn run_inner(sess: &Shared, client: &mut dyn Client, r: &mut Run) -> Result<()> {
    let mut turn = Turn { max_steps: r.steps, shell_timeout: r.wait, shell_mode: r.mode.clone(), step: 0, limit: 0 };
    let started = Instant::now();
    let stop = client.stop();
    let path = sess.lock().unwrap().path.clone();
    client.bind(Some(&path));
    let live = sess.lock().unwrap().live.clone();
    live.step.store(0, SeqCst); live.max_steps.store(turn.max_steps, SeqCst); live.on.store(true, SeqCst);
    let res = steps(sess, client, r, &mut turn, &stop);
    live.on.store(false, SeqCst);
    let mut s = sess.lock().unwrap();
    if let Err(e) = &res {
        let why = if *e == Fail::Stopped || stop.is_set() { "Stopped.".to_string() } else { let m = e.msg(); cut(if m.trim().is_empty() { "RuntimeError" } else { m.trim() }, 550) };
        let _ = s.add("ended", json!(why), json!({"at": now(), "step": turn.step}));
    }
    s.add("elapsed", json!((started.elapsed().as_secs_f64() * 100.0).round() / 100.0), V::Null)?;
    res
}
fn steps(sess: &Shared, client: &mut dyn Client, r: &mut Run, turn: &mut Turn, stop: &Stop) -> Result<()> {
    let model = r.model.clone();
    let budget = |c: &dyn Client| { let base = c.limit(); base.min(*sess.lock().unwrap().ceilings.get(&model).unwrap_or(&base)) };
    let used = || sess.lock().unwrap().used;
    let mut limit = budget(client);
    let cap = client.max_output();
    let (mut faults, mut refitted) = (0u32, false);
    let needed = estimate(&user(&r.prompt));
    if needed < limit && limit <= used() + needed { compact(sess, client, &model, "context limit before a new request", false, false)? }
    if used() + needed >= limit { return err("This request and memory exceed the working context. Shorten them or choose a larger model.") }
    let mut kw = json!({"human": true});
    if let Some(t) = &r.scheduled { kw["scheduled"] = t.clone() }
    if let V::Object(m) = &r.mark { for (k, v) in m { kw[k] = v.clone() } }
    sess.lock().unwrap().message("user", vec![text(&r.prompt)], kw)?;
    let live = sess.lock().unwrap().live.clone();
    while { turn.max_steps = live.max_steps.load(SeqCst); turn.step < turn.max_steps } {
        if stop.is_set() { return Err(Fail::Stopped) }
        limit = budget(client); turn.limit = limit;
        if turn.step > 0 && used() >= limit {
            compact(sess, client, &model, "context limit", true, false)?;
            sess.lock().unwrap().internal(&resume(&r.prompt, None))?;
        }
        turn.step += 1;
        live.step.store(turn.step, SeqCst);
        status(sess, Ev::Status("Thinking".into()));
        status(sess, Ev::Begin(model.clone()));
        let messages = sess.lock().unwrap().messages.clone();
        let emit = sess.lock().unwrap().emit.clone();
        if client.durable_cursor() {
            // As native.Signed.turn does: the saved cursor is read, and then retired before anything is sent.
            let mut s = sess.lock().unwrap();
            client.restore_cursor(s.claude_cursor.clone());
            s.add("claude_pending", V::Null, V::Null)?;
        }
        let (mut parts, u, mut reason) = match client.call(&model, &messages, &mut |t| emit(Ev::Delta(t.into())), false) {
            Ok(x) => x,
            Err(Fail::Overflow(m)) => { if refitted || used() < FLOOR { return Err(Fail::Overflow(m)) } (vec![], json!({}), "overflow".into()) }
            Err(e) => {
                if let Some(usage)=client.take_partial_usage(){
                    sess.lock().unwrap().add("usage",usage,json!({"model":model,"partial":true}))?;
                }
                return Err(e)
            }
        };
        if u.as_object().is_some_and(|o| o.values().any(truthy)) { sess.lock().unwrap().add("usage", u, json!({"model": model}))? }
        limit = budget(client); turn.limit = limit;
        let mut work: Vec<V> = parts.iter().filter(|p| p["type"] == "tool_use").cloned().collect();
        if ["max_tokens", "cut_call", "malformed", "overflow"].contains(&reason.as_str()) && !work.is_empty() {
            organic::drop("session", "call in incomplete reply", &V::Array(work.clone()), false);
            parts.retain(|p| p["type"] != "tool_use"); work.clear();
            if reason == "max_tokens" { reason = "cut_call".into() }
        }
        if !parts.is_empty() {
            let mut meta = json!({"model": model});
            if let Some(cursor) = client.checkpoint() { meta["claude"] = cursor; }
            sess.lock().unwrap().message("assistant", parts.clone(), meta)?;
        }
        if reason == "overflow" {
            if refitted || used() < FLOOR { return err("The model ran out of context window. Start a new chat, or choose a model with a larger window.") }
            refitted = true;
            compact(sess, client, &model, "context overflow", true, true)?;
            sess.lock().unwrap().internal(&resume(&r.prompt, None))?;
            continue;
        }
        if reason == "cut_call" || reason == "malformed" || (reason == "max_tokens" && parts.is_empty()) {
            faults += 1;
            if faults >= FAULTS { return err(fault_stop(&reason, cap)) }
            sess.lock().unwrap().internal(&fault_note(&reason, cap))?;
            continue;
        }
        if reason == "max_tokens" { sess.lock().unwrap().internal("Continue from where your reply was cut.")?; continue }
        if work.is_empty() {
            if parts.is_empty() { return err("Model returned no actionable content.") }
            if reason == "pause_turn" { sess.lock().unwrap().internal("Continue.")?; continue }
            return Ok(());
        }
        let mut answers: Vec<V> = vec![];
        let mut memo: Option<String> = None;
        let ran: Result<()> = (|| {
            for p in &work {
                if stop.is_set() { return Err(Fail::Stopped) }
                let spec = &p["input"];
                if p["name"] != "shell" || !spec.is_object() || !spec["script"].is_string() { answers.push(result(p, "Use shell with a script string.", true)); continue }
                if let Some(m) = spec["memory"].as_str().map(str::trim).filter(|m| !m.is_empty()) { memo = Some(m.into()) }
                let script = s(&spec["script"]);
                let (id, cmd, digest) = (s(&p["id"]), action_cmd(script, &r.actions), sha16(script));
                sess.lock().unwrap().action(id, &cmd, "started", &digest)?;
                turn.max_steps = live.max_steps.load(SeqCst);
                let had = turn.max_steps;
                let done = dispatch(script, &mut r.actions, turn, sess, &mut *r.execute, spec.get("timeout_s").unwrap_or(&V::Null), stop);
                // What this command set counts. Otherwise the owner's word does, which may have come while it ran.
                if turn.max_steps != had { live.max_steps.store(turn.max_steps, SeqCst) } else { turn.max_steps = live.max_steps.load(SeqCst) }
                match done {
                    Ok((out, bad)) => {
                        sess.lock().unwrap().action(id, &cmd, "done", &digest)?;
                        let note = organic::shell_notice(id);
                        answers.push(result(p, &if note.is_empty() { out } else { format!("{note}\n{out}") }, bad));
                    }
                    Err(e) => {
                        let _ = sess.lock().unwrap().action(id, &cmd, "aborted", &digest);
                        answers.push(result(p, if matches!(e, Fail::Timeout(_)) { "[Host deadline exceeded. Action started; side effects unconfirmed. Do not blindly replay; verify state first.]" }
                                               else { "Interrupted while running. Action started; side effects unconfirmed. Do not blindly replay; verify state first." }, true));
                        return Err(e);
                    }
                }
            }
            turn.max_steps = live.max_steps.load(SeqCst);
            if turn.step >= turn.max_steps { if let Some(a) = answers.last_mut() { let c = s(&a["content"]).to_string() + "\n[Step limit reached.]"; a["content"] = json!(c) } }
            Ok(())
        })();
        for p in &work[answers.len()..] { answers.push(result(p, "Interrupted before execution started (never ran). Check state before proceeding.", true)) }
        {
            let mut s = sess.lock().unwrap();
            let mut content = answers.clone();
            if s.used * 2 >= limit { content.push(text(&format!("\n[Meter] ~{}/{limit} context used", s.used))) }
            s.message("user", content, V::Null)?;
        }
        ran?;
        faults = 0;
        if let Some(memo) = memo {
            if r.session_compact && valid_handoff(&memo) {
                let mut s = sess.lock().unwrap();
                let meta = s.span("model handoff", true);
                s.add("memory", json!(memo), json!({"source": "assistant", "meta": meta}))?;
            } else {
                let why = if r.session_compact { "auto fallback (invalid model handoff)" } else { "auto fallback (session compaction off)" };
                match compact(sess, client, &model, why, true, false) {
                    Err(Fail::Incomplete(m)) => {
                        if used() >= budget(client) { return Err(Fail::Incomplete(m)) }
                        sess.lock().unwrap().internal(KEPT)?;
                        continue;
                    }
                    other => other?,
                }
            }
            let joined = answers.iter().map(|a| s(&a["content"]).to_string()).collect::<Vec<_>>().join("\n");
            sess.lock().unwrap().internal(&resume(&r.prompt, Some(&joined)))?;
        }
    }
    err(format!("Paused at {} steps. Send “continue” to resume.", turn.max_steps))
}

/// Session.compact, audited: replace the active context with a handoff the writer model returns whole.
pub fn compact(sess: &Shared, client: &mut dyn Client, model: &str, why: &str, resent: bool, overflow: bool) -> Result<()> {
    let (res, notices) = organic::capture(&chat(sess), client.strip_detail(), || compact_inner(sess, client, model, why, resent, overflow));
    if !notices.is_empty() { let _ = sess.lock().unwrap().add("stripped", V::Array(notices), V::Null); }
    res
}
fn compact_inner(sess: &Shared, client: &mut dyn Client, model: &str, why: &str, resent: bool, overflow: bool) -> Result<()> {
    let (mut meta, record, used, cursor, path) = {
        let s = sess.lock().unwrap();
        if s.messages.is_empty() { return Ok(()) }
        (s.span(why, resent), V::Array(s.messages.clone()).to_string(), s.used, s.claude_cursor.clone(), s.path.clone())
    };
    let writer = client.writer(model);
    status(sess, Ev::Status(format!("Writing memory · {writer}")));
    let whole = |parts: &[V], reason: &str| !words(&V::Array(parts.to_vec())).trim().is_empty() && (reason == "end_turn" || reason == "stop_sequence");
    let any = |u: &V| u.as_object().is_some_and(|o| o.values().any(truthy));
    let (parts, usage, reason) = if writer == model && truthy(&cursor) && client.can_handoff() {
        // Finish the native thread with its cached prefix before rotating into fresh context. As native.Signed.turn does,
        // the saved cursor is read and then retired before anything is sent: a handoff never leaves one to resume.
        client.bind(Some(&path));
        client.restore_cursor(cursor);
        let messages = { let mut s = sess.lock().unwrap(); s.add("claude_pending", V::Null, V::Null)?; s.messages.clone() };
        match client.handoff(model, &messages, HANDOFF) {
            Ok(step) => step,
            Err(e) => {
                if let Some(u) = client.take_partial_usage() { sess.lock().unwrap().add("usage", u, json!({"model": model, "partial": true}))? }
                return Err(e)
            }
        }
    } else {
        let mut fit = if overflow { sess.lock().unwrap().lower(model) / 2 } else { 0 };
        let ask = |client: &mut dyn Client, instruction: &str, fit: u64, meta: &mut V| {
            let (body, gone) = if fit > 0 { fitted(&record, fit) } else { (record.clone(), 0) };
            if gone > 0 { meta["trimmed"] = json!(gone) }
            let messages = [user(&format!("{instruction}\n<transcript>\n{body}\n</transcript>\n{instruction}"))];
            client.call(&writer, &messages, &mut |_| {}, true)
        };
        let (mut parts, mut usage, mut reason) = match ask(client, HANDOFF, fit, &mut meta) {
            Err(Fail::Overflow(m)) => {
                if fit > 0 || used < FLOOR { return Err(Fail::Overflow(m)) }
                fit = sess.lock().unwrap().lower(model) / 2;
                ask(client, HANDOFF, fit, &mut meta)?
            }
            other => other?,
        };
        if !whole(&parts, &reason) {
            if any(&usage) { sess.lock().unwrap().add("usage", usage.clone(), json!({"model": writer, "helper": "handoff"}))? }
            if client.stop().is_set() { return Err(Fail::Stopped) }
            status(sess, Ev::Status(format!("Writing memory again · {writer}")));
            let cap = client.roomy(&writer);
            let tight = format!("{TIGHT}{}", cap.filter(|c| *c > 0).map(|c| format!(" Your whole reply, reasoning included, must fit in {} tokens.", commas(c))).unwrap_or_default());
            let again = ask(client, &tight, fit, &mut meta);
            client.unroomy();
            (parts, usage, reason) = again?;
        }
        if fit > 0 { let c = sess.lock().unwrap().ceilings.get(model).copied().unwrap_or(0); meta["ceiling"] = json!([model, c]) }
        (parts, usage, reason)
    };
    let mut s = sess.lock().unwrap();
    if !whole(&parts, &reason) {
        if any(&usage) { s.add("usage", usage, json!({"model": writer, "helper": "handoff"}))? }
        return Err(Fail::Incomplete("Incomplete handoff. Previous context preserved.".into()));
    }
    s.add("usage", usage, json!({"model": writer}))?;
    s.add("memory", json!(words(&V::Array(parts)).trim()), json!({"source": writer, "meta": meta}))
}
#[cfg(test)]
#[path = "ported/turn_loop.rs"]
mod ported_turn_loop;
