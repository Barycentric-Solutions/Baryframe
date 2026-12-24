//! What each API route does when a provider refuses, fails, cuts a reply or sends what FreeHand must not accept.
//! test_benchmark.py (retries, stripped blocks), test_policy.py (retry dates, streaming) and test_matrix.py (provider side).
use super::*;
use std::{collections::VecDeque, io::Cursor, net::TcpListener, sync::Mutex, time::Instant};

const KEY: &str = "matrix-key"; // Synthetic.
const MANTLE: &str = "https://bedrock-mantle.us-east-1.api.aws/v1";
const RUNTIME: &str = "bedrock-runtime.us-east-1.amazonaws.com";
const MARK: &str = "FOREIGN_MARK"; // Anything FreeHand refused.

type Reply = (u16, Vec<(String, String)>, Vec<u8>);

fn reply(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Reply {
    (status, headers.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), body.into())
}
fn said(status: u16, headers: &[(&str, &str)], message: &str) -> Reply {
    reply(status, headers, json!({"error": {"message": message}}).to_string())
}
fn events(list: &[V]) -> Vec<u8> { list.iter().map(|e| format!("data: {e}\n")).collect::<String>().into_bytes() }
fn sse_ok() -> Vec<u8> {
    events(&[json!({"type": "message_start", "message": {"role": "assistant", "usage": {"input_tokens": 12, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "sse-ok"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 4}}),
        json!({"type": "message_stop"})])
}
fn hi() -> Vec<V> { vec![user("hi")] }
fn stop_in(stop: &Stop, ms: u64) {
    let stop = stop.clone();
    std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(ms)); stop.set() });
}

/// A loopback server that answers from a list and counts what it was asked.
fn serve(plan: Vec<Reply>) -> (u16, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        let mut plan: VecDeque<Reply> = plan.into();
        for sock in listener.incoming() {
            let Ok(sock) = sock else { break };
            let mut rd = BufReader::new(sock);
            let mut length = 0;
            loop {
                let mut line = String::new();
                if rd.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" { break }
                if let Some((k, v)) = line.split_once(':') { if k.eq_ignore_ascii_case("content-length") { length = v.trim().parse().unwrap_or(0) } }
            }
            let mut body = vec![0; length];
            let _ = rd.read_exact(&mut body);
            *count.lock().unwrap() += 1;
            let (status, headers, body) = plan.pop_front().unwrap_or_else(|| said(418, &[], "The script ran out."));
            let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            for (k, v) in headers { head += &format!("{k}: {v}\r\n") }
            let mut sock = rd.into_inner();
            let _ = sock.write_all(format!("{head}\r\n").as_bytes()).and_then(|_| sock.write_all(&body));
        }
    });
    (port, seen)
}

/// model.Claude pointed at a loopback server, with one call made.
struct Tried { out: Result<(Vec<V>, V, String)>, requests: usize, took: Duration }
fn claude(plan: Vec<Reply>, stop: Stop) -> Tried {
    let (port, seen) = serve(plan);
    let mut client = Claude::new("sk-test", stop, false);
    client.endpoint(false, "127.0.0.1", port);
    let began = Instant::now();
    let out = client.call(SONNET, &hi(), &mut |_| {}, false);
    let requests = *seen.lock().unwrap();
    Tried { out, requests, took: began.elapsed() }
}
fn failure(t: &Tried) -> String { t.out.clone().unwrap_err().msg() }

/// test_benchmark.py::test_anthropic_and_alternate_http_retries_and_cancel
/// Python records the waits (0 and 2 s). Here the header-less 503 goes first, so that the real wait is 1 s; the doubling is
/// checked by the Stop below.
#[test]
fn test_anthropic_and_alternate_http_retries_and_cancel() {
    assert_eq!((retry_delay(Some("0"), 0), retry_delay(None, 1)), (0, 2));
    let ok = claude(vec![said(503, &[], "busy"), said(429, &[("Retry-After", "0")], "rate"), reply(200, &[], sse_ok())], Stop::new());
    let (parts, usage, reason) = ok.out.clone().unwrap();
    assert_eq!((parts, usage["output_tokens"].clone(), reason, ok.requests), (vec![text("sse-ok")], json!(4), "end_turn".to_string(), 3));
    assert!(ok.took >= Duration::from_millis(900), "{:?}", ok.took);

    // The second backoff is 2 s: a Stop after 1.2 s still finds it waiting.
    let stop = Stop::new();
    stop_in(&stop, 1200);
    let t = claude(vec![said(429, &[("Retry-After", "0")], "rate"), said(503, &[], "busy"), reply(200, &[], sse_ok())], stop);
    assert_eq!((t.out.clone().map(|_| ()), t.requests), (Err(Fail::Stopped), 2));

    let late = claude(vec![said(429, &[("Retry-After", "120")], "later")], Stop::new());
    assert_eq!((failure(&late), late.requests), ("Anthropic 429 · later".to_string(), 1));
    assert!(late.took < Duration::from_millis(900));

    for code in [400, 401] {
        let t = claude(vec![said(code, &[], "nope")], Stop::new());
        assert_eq!((failure(&t), t.requests), (format!("Anthropic {code} · nope"), 1));
    }

    let stop = Stop::new();
    stop_in(&stop, 100);
    let t = claude(vec![said(502, &[], "bad gw"), reply(200, &[], sse_ok())], stop);
    assert_eq!((t.out.clone().map(|_| ()), t.requests), (Err(Fail::Stopped), 1));
    assert!(t.took < Duration::from_millis(900), "Stop ends the wait itself: {:?}", t.took);

    // The alternate route: one backoff, then the answer.
    let (port, seen) = serve(vec![reply(503, &[], "{}"), reply(200, &[], json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "zen-ok"}}]}).to_string())]);
    let mut alt = crate::alternate::Alternate::new("Zen", "sk-test", Stop::new(), Some(&format!("http://127.0.0.1:{port}/v1")), false).unwrap();
    let began = Instant::now();
    let (parts, _, _) = alt.call("example", &hi(), &mut |_| {}, false).unwrap();
    assert_eq!((parts, *seen.lock().unwrap()), (vec![text("zen-ok")], 2));
    assert!(began.elapsed() >= Duration::from_millis(900));
}

/// Which statuses are tried again, and that four tries are all there are.
#[test]
fn anthropic_retries_only_transient_statuses_four_times() {
    for code in [429, 500, 502, 503, 504, 529] {
        let t = claude(vec![said(code, &[("Retry-After", "0")], "busy"), reply(200, &[], sse_ok())], Stop::new());
        assert_eq!((t.out.clone().map(|x| x.0), t.requests), (Ok(vec![text("sse-ok")]), 2), "{code}");
    }
    for code in [400, 401, 403, 404, 408, 413, 501, 505] {
        let t = claude(vec![said(code, &[("Retry-After", "0")], "no"), reply(200, &[], sse_ok())], Stop::new());
        assert_eq!((failure(&t), t.requests), (format!("Anthropic {code} · no"), 1));
    }
    let t = claude((0..5).map(|_| said(529, &[("Retry-After", "0")], "Overloaded")).collect(), Stop::new());
    assert_eq!((failure(&t), t.requests), ("Anthropic 529 · Overloaded".to_string(), 4));
}

fn http_date_text(at: f64) -> String {
    let (days, secs) = ((at as i64).div_euclid(86400), (at as i64).rem_euclid(86400));
    let (y, m, d) = crate::civil_from_days(days);
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1) as usize];
    let day = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    format!("{day}, {d:02} {month} {y} {:02}:{:02}:{:02} GMT", secs / 3600, secs / 60 % 60, secs % 60)
}

/// test_policy.py::test_retry_dates
#[test]
fn test_retry_dates() {
    // Python holds the clock at 100.25 s. Here the date is read on its own, and the waits are counted from the real clock.
    assert_eq!(http_date("Thu, 01 Jan 1970 00:02:00 GMT"), Some(120.0));
    assert_eq!(http_date("Thu, 01 Jan 1970 01:02:00 +0100"), Some(120.0));
    assert_eq!(retry_delay(Some("Thu, 01 Jan 1970 00:01:00 GMT"), 0), 0);
    let soon = retry_delay(Some(&http_date_text(unix() + 30.0)), 0);
    assert!((28..=30).contains(&soon), "{soon}");
    assert!(retry_delay(Some(&http_date_text(unix() + 240.0)), 0) > 60);
    assert!(retry_delay(Some(&"9".repeat(5000)), 0) > 60);
    assert_eq!(retry_delay(Some("bad"), 2), 4);
    // model.retry_delay's own answers: digits, padding, signs, and a date with no zone.
    for (value, attempt, want) in [(None, 0, 1), (None, 2, 4), (Some("007"), 0, 7), (Some(" 5 "), 0, 5), (Some("60"), 0, 60), (Some("99"), 0, 99), (Some("100"), 0, 61),
                                   (Some(""), 3, 8), (Some("-1"), 1, 2), (Some("1.5"), 1, 2), (Some("\u{b2}"), 1, 2),
                                   (Some("Thu, 01 Jan 1970 00:02:00"), 2, 4), (Some("Thu, 01 Jan 1970 00:02:00 -0000"), 2, 4)] {
        assert_eq!(retry_delay(value, attempt), want, "{value:?}");
    }
}

/// test_benchmark.py::test_anthropic_and_alternate_http_retries_and_cancel (the header as a date, and the limit of 60 s)
#[test]
fn a_retry_after_date_is_obeyed_up_to_sixty_seconds() {
    let past = claude(vec![said(429, &[("Retry-After", "Thu, 01 Jan 1970 00:01:00 GMT")], "rate"), reply(200, &[], sse_ok())], Stop::new());
    assert_eq!((past.out.clone().map(|x| x.0), past.requests), (Ok(vec![text("sse-ok")]), 2));
    assert!(past.took < Duration::from_millis(900), "a past date is no wait: {:?}", past.took);
    for header in [http_date_text(unix() + 3600.0), "61".to_string()] {
        let t = claude(vec![said(429, &[("Retry-After", &header)], "later"), reply(200, &[], sse_ok())], Stop::new());
        assert_eq!((failure(&t), t.requests), ("Anthropic 429 · later".to_string(), 1), "{header}");
    }
    // 60 s is still waited for, so only a Stop ends it.
    let stop = Stop::new();
    stop_in(&stop, 100);
    let t = claude(vec![said(429, &[("Retry-After", "60")], "later"), reply(200, &[], sse_ok())], stop);
    assert_eq!((t.out.clone().map(|_| ()), t.requests), (Err(Fail::Stopped), 1));
}

/// The key never comes back in a message, a long message is cut, and nothing is followed or guessed.
#[test]
fn anthropic_refusals_hide_the_key_and_are_bounded() {
    let t = claude(vec![said(403, &[], "key sk-test is disabled")], Stop::new());
    assert_eq!(failure(&t), "Anthropic 403 · key [key] is disabled");
    let t = claude(vec![said(400, &[], &"é".repeat(500))], Stop::new());
    assert_eq!(failure(&t), format!("Anthropic 400 · {}", "é".repeat(350)));
    for body in ["<html>gateway</html>", r#"{"error":"words only"}"#, "{}", ""] {
        let t = claude(vec![reply(404, &[], body)], Stop::new());
        assert_eq!(failure(&t), "Anthropic 404 · Check model access and account settings.", "{body}");
    }
    let t = claude(vec![reply(302, &[("Location", "http://127.0.0.1:1/elsewhere")], ""), reply(200, &[], sse_ok())], Stop::new());
    assert_eq!((failure(&t), t.requests), ("Anthropic 302 · Check model access and account settings.".to_string(), 1));
    // Only a 400 or 413 that speaks of length is something the session recovers from.
    for (code, over) in [(400, true), (413, true), (404, false), (422, false)] {
        let t = claude(vec![said(code, &[], "prompt is too long: 215000 tokens > 200000 maximum")], Stop::new());
        assert_eq!(matches!(t.out, Err(Fail::Overflow(_))), over, "{code}");
    }
}

fn read_stream(list: &[V]) -> (Result<(Vec<V>, V, String)>, Vec<String>, String) {
    let raw = events(list);
    let mut shown = String::new();
    let (out, notices) = organic::capture("fixture", false, || stream(&mut Cursor::new(raw), &mut |t| shown.push_str(t), &Stop::new(), "Anthropic"));
    (out, kinds(&notices), shown)
}
fn kinds(notices: &[V]) -> Vec<String> { notices.iter().map(|n| s(&n["kind"]).to_string()).collect() }
fn start() -> V { json!({"type": "message_start", "message": {"role": "assistant", "usage": {"input_tokens": 10, "output_tokens": 1}}}) }
fn block(i: u64, b: V) -> V { json!({"type": "content_block_start", "index": i, "content_block": b}) }
fn delta(i: u64, d: V) -> V { json!({"type": "content_block_delta", "index": i, "delta": d}) }
fn ending(reason: &str) -> [V; 2] { [json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 9}}), json!({"type": "message_stop"})] }
fn tool_block(i: u64, id: &str, args: &str) -> [V; 2] {
    [block(i, json!({"type": "tool_use", "id": id, "name": "shell", "input": {}})), delta(i, json!({"type": "input_json_delta", "partial_json": args}))]
}

/// test_benchmark.py::test_foreign_synthetic_blocks_stripped_and_no_limit_injection (the Anthropic stream)
#[test]
fn test_foreign_synthetic_blocks_stripped_and_no_limit_injection() {
    for (stop_reason, reason) in [("max_tokens", "cut_call"), ("model_context_window_exceeded", "overflow")] {
        let mut list = vec![start(), block(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "text_delta", "text": "half"}))];
        list.extend(tool_block(1, "cut1", "{\"script\":\"rm -rf"));
        list.push(block(2, json!({"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {}})));
        list.extend(ending(stop_reason));
        let (out, notes, _) = read_stream(&list);
        let (parts, usage, got) = out.unwrap();
        assert_eq!((&parts, got.as_str(), usage["output_tokens"].clone()), (&vec![text("half")], reason, json!(9)));
        assert_eq!(notes, ["call cut by output limit", "server_tool_use"]);
        assert!(!json!(parts).to_string().contains("rm -rf"));
    }
}

/// test_policy.py::test_stream
#[test]
fn test_stream() {
    let list = vec![block(0, json!({"type": "tool_use", "name": "shell", "id": "t", "input": {}})),
        delta(0, json!({"type": "input_json_delta", "partial_json": "{\"scr"})), delta(0, json!({"type": "input_json_delta", "partial_json": "ipt\":\"pwd\"}"})),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}), json!({"type": "message_stop"})];
    assert_eq!(read_stream(&list).0.unwrap().0[0]["input"]["script"], "pwd");
}

/// A stream that does not end as a reply should gives an error, and so no command.
#[test]
fn a_broken_stream_gives_no_reply() {
    let mut open = vec![start()];
    open.extend(tool_block(0, "c1", "{\"script\":\"pwd\"}"));
    assert_eq!(read_stream(&open).0.unwrap_err().msg(), "The stream ended early. No partial command ran.");
    open.push(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}));
    assert_eq!(read_stream(&open).0.unwrap_err().msg(), "The stream ended early. No partial command ran.");
    open.push(json!({"type": "error", "error": {"type": "overloaded_error", "message": "o".repeat(400)}}));
    assert_eq!(read_stream(&open).0.unwrap_err().msg(), "o".repeat(300));
    assert_eq!(read_stream(&[json!({"type": "error", "error": {}})]).0.unwrap_err().msg(), "Provider error");
    let other = json!({"type": "message_start", "message": {"role": "user", "usage": {}}});
    let (out, notes, _) = read_stream(&[other]);
    assert_eq!((out.unwrap_err().msg(), notes), ("Expected an assistant reply.".to_string(), vec!["non-assistant message".to_string()]));
    let torn = stream(&mut Cursor::new(b"data: {\"type\":\n".to_vec()), &mut |_| {}, &Stop::new(), "Anthropic");
    assert!(matches!(torn, Err(Fail::Error(_))));
    // A socket that Stop shut ends the stream; that is Stopped, not an early end.
    let stop = Stop::new();
    stop.set();
    assert_eq!(stream(&mut Cursor::new(Vec::new()), &mut |_| {}, &stop, "Anthropic").map(|_| ()), Err(Fail::Stopped));
}

/// test_policy.py::test_foreign_text_and_tools_never_reach_stream_or_history (the Anthropic stream)
/// Text of a block FreeHand does not take is neither shown nor kept, and what it does not know is logged.
#[test]
fn a_stream_shows_only_the_models_own_blocks() {
    let mut list = vec![start(), block(0, json!({"type": "injected", "text": MARK})), delta(0, json!({"type": "text_delta", "text": MARK})),
        block(1, json!({"type": "text", "role": "user", "text": MARK})), delta(1, json!({"type": "text_delta", "text": MARK})),
        block(2, json!({"type": "text", "text": "kept"})), delta(2, json!({"type": "text_delta", "role": "system", "text": MARK})),
        delta(2, json!({"type": "server_delta", "data": MARK})), delta(2, json!({"type": "thinking_delta", "thinking": "mine"})),
        delta(2, json!({"type": "signature_delta", "signature": "x"})), json!({"type": "ping"}), json!({"type": "content_block_stop", "index": 2}),
        json!({"type": "server_event", "data": MARK})];
    list.extend(ending("end_turn"));
    let (out, notes, shown) = read_stream(&list);
    assert_eq!((out.unwrap().0, shown.as_str()), (vec![text("kept")], "kept"));
    assert_eq!(notes, ["text_delta", "non-assistant message", "non-assistant message", "server_delta", "server_event", "injected"]);
}

/// test_matrix.py::test_each_call_freehand_will_not_run (arguments that are not JSON, on the Anthropic stream)
#[test]
fn unreadable_arguments_void_every_call_in_the_stream() {
    let mut list = vec![start(), block(0, json!({"type": "text", "text": "Running."}))];
    list.extend(tool_block(1, "g1", "{\"script\":\"echo GOOD\"}"));
    list.extend(tool_block(2, "b1", "echo FOREIGN_MARK"));
    list.extend(ending("tool_use"));
    let (out, notes, _) = read_stream(&list);
    let (parts, _, reason) = out.unwrap();
    assert_eq!((parts, reason.as_str(), notes), (vec![text("Running.")], "malformed", vec!["unexpected tool call".to_string()]));
}

// ---- test_matrix.py: the same trouble on every wire, through providers.backend ----
#[derive(Default)]
struct Scripted { plan: Mutex<VecDeque<Reply>>, hosts: Mutex<Vec<String>> }
impl Transport for Scripted {
    fn post(&self, r: &Request, _: &Stop) -> io::Result<Response> {
        self.hosts.lock().unwrap().push(r.host.to_string());
        let (status, headers, body) = self.plan.lock().unwrap().pop_front().unwrap_or_else(|| said(418, &[], "The script ran out."));
        Ok(Response { status, headers, body: Box::new(Cursor::new(body)), hook: None })
    }
}

#[derive(Clone)]
struct Route { name: &'static str, mid: &'static str, wire: &'static str, cfg: V, host: &'static str }
/// test_matrix.py ROUTES, without the signed-profile one: a unit test cannot sign a Converse request.
fn routes() -> Vec<Route> {
    let keyed = json!({"bedrock_auth": "api_key", "region": "us-east-1"});
    let saved = |name: &str, base: &str, format: &str, model: &str| json!({"saved_connections": {name: {"base_url": base, "format": format, "model": model}}});
    let r = |name, mid, wire, cfg: &V, host| Route { name, mid, wire, cfg: cfg.clone(), host };
    let none = json!({});
    vec![
        r("Anthropic", "claude-mythos-5-2", "sse", &none, "api.anthropic.com"),
        r("Bedrock", "us.anthropic.claude-mythos-5-2", "converse", &keyed, RUNTIME),
        r("Bedrock", "us.amazon.ergo-1.0", "converse", &keyed, RUNTIME),
        r("Bedrock", "nvidia.nemotron-super-3-120b", "converse", &keyed, RUNTIME),
        r("Bedrock", "qwen.qwen3-32b-v1:0", "converse", &keyed, RUNTIME),
        r("Custom", "qwen.qwen3-coder-next", "chat", &json!({"CustomBase": MANTLE}), "bedrock-mantle.us-east-1.api.aws"),
        r("Saved:Mantle", "moonshotai.kimi-k2.5", "chat", &saved("Mantle", MANTLE, "chat-completions", "moonshotai.kimi-k2.5"), "bedrock-mantle.us-east-1.api.aws"),
        r("Saved:Gateway", "claude-mythos-5-2", "messages", &saved("Gateway", "https://gateway.example/v1", "messages", "claude-mythos-5-2"), "gateway.example"),
        r("OpenAI", "gpt-5.4", "responses", &none, "api.openai.com"),
        r("Saved:Runtime", "us.amazon.ergo-1.0", "responses", &saved("Runtime", &format!("https://{RUNTIME}/openai/v1"), "responses", "us.amazon.ergo-1.0"), RUNTIME),
    ]
}
fn only(wires: &[&str]) -> Vec<Route> { routes().into_iter().filter(|r| wires.contains(&r.wire)).collect() }
fn backend(route: &Route, plan: Vec<Reply>) -> (Backend, Arc<Scripted>) {
    let mut b = Backend::new(route.name, Stop::new(), &route.cfg, Some(route.mid), Arc::new(|_, _| KEY.into())).unwrap();
    let t = Arc::new(Scripted { plan: Mutex::new(plan.into()), hosts: Default::default() });
    b.active.set_transport(t.clone());
    (b, t)
}

/// One reply as each provider sends it. stop: whole, cut (output limit), window, malformed, filtered.
fn encode(wire: &str, words: &str, calls: &[(&str, V)], stop: &str) -> Reply {
    let text_of = |a: &V| match a { V::String(t) => t.clone(), other => other.to_string() };
    let reason = |whole: &'static str, cut: &'static str| match stop { "whole" => whole, "cut" => cut, "window" => "model_context_window_exceeded", other => panic!("{wire} has no {other}") };
    let body = match wire {
        "converse" => {
            let mut content = if words.is_empty() { vec![] } else { vec![json!({"text": words})] };
            content.extend(calls.iter().map(|(id, a)| json!({"toolUse": {"toolUseId": id, "name": "shell", "input": a}})));
            let why = match stop { "malformed" => "malformed_tool_use", "filtered" => "content_filtered", "guardrail" => "guardrail_intervened", _ => reason(if calls.is_empty() { "end_turn" } else { "tool_use" }, "max_tokens") };
            json!({"output": {"message": {"role": "assistant", "content": content}}, "stopReason": why, "usage": {"inputTokens": 100, "outputTokens": 20}})
        }
        "chat" => {
            let mut msg = json!({"role": "assistant", "content": words});
            if !calls.is_empty() { msg["tool_calls"] = V::Array(calls.iter().map(|(id, a)| json!({"id": id, "type": "function", "function": {"name": "shell", "arguments": text_of(a)}})).collect()) }
            let why = match stop { "filtered" => "content_filter", _ => reason(if calls.is_empty() { "stop" } else { "tool_calls" }, "length") };
            json!({"id": "x", "choices": [{"index": 0, "message": msg, "finish_reason": why}], "usage": {"prompt_tokens": 100, "completion_tokens": 20}})
        }
        "responses" => {
            let mut out = if words.is_empty() { vec![] } else { vec![json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": words}]})] };
            out.extend(calls.iter().map(|(id, a)| json!({"type": "function_call", "call_id": id, "name": "shell", "arguments": text_of(a)})));
            let mut d = json!({"status": "completed", "output": out, "usage": {"input_tokens": 100, "output_tokens": 20}});
            if stop == "cut" { d["status"] = json!("incomplete"); d["incomplete_details"] = json!({"reason": "max_output_tokens"}) }
            d
        }
        "messages" => {
            let mut content = if words.is_empty() { vec![] } else { vec![text(words)] };
            content.extend(calls.iter().map(|(id, a)| json!({"type": "tool_use", "id": id, "name": "shell", "input": a})));
            json!({"type": "message", "role": "assistant", "content": content, "stop_reason": reason(if calls.is_empty() { "end_turn" } else { "tool_use" }, "max_tokens"), "usage": {"input_tokens": 100, "output_tokens": 20}})
        }
        _ => {
            let mut list = vec![start()];
            let mut n = 0;
            if !words.is_empty() { list.extend([block(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "text_delta", "text": words}))]); n = 1 }
            for (id, a) in calls { list.extend(tool_block(n, id, &text_of(a))); n += 1 }
            list.extend(ending(reason(if calls.is_empty() { "end_turn" } else { "tool_use" }, "max_tokens")));
            return reply(200, &[], events(&list));
        }
    };
    reply(200, &[], body.to_string())
}
/// An HTTP error as each provider words it. A throttled caller may come straight back, so no row waits.
fn refusal(wire: &str, status: u16, message: &str, kind: &str) -> Reply {
    let mut headers: Vec<(&str, &str)> = if status == 429 { vec![("retry-after", "0")] } else { vec![] };
    if wire == "converse" {
        let kind = format!("{}:http://internal.amazon.com/coral/", if kind.is_empty() { "ValidationException" } else { kind });
        headers.push(("x-amzn-errortype", &kind));
        return reply(status, &headers, json!({"message": message}).to_string());
    }
    let err = json!({"type": if kind.is_empty() { "invalid_request_error" } else { kind }, "message": message});
    let body = if wire == "messages" || wire == "sse" { json!({"type": "error", "error": err}) } else { json!({"error": err}) };
    reply(status, &headers, body.to_string())
}
/// One call on a route: the outcome, what was stripped, and the text shown to the owner.
fn ask(route: &Route, plan: Vec<Reply>) -> (Result<(Vec<V>, V, String)>, Vec<String>, String, Arc<Scripted>) {
    let (mut b, t) = backend(route, plan);
    let mut shown = String::new();
    let (out, notices) = organic::capture("fixture", false, || b.call(route.mid, &hi(), &mut |x| shown.push_str(x), false));
    assert!(t.hosts.lock().unwrap().iter().all(|h| h == route.host), "{} went to {:?}", route.name, t.hosts.lock().unwrap());
    (out, kinds(&notices), shown, t)
}
fn shell_call(id: &'static str, script: &str) -> (&'static str, V) { (id, json!({"script": script})) }

/// test_matrix.py::test_a_call_in_a_cut_reply_never_runs
#[test]
fn test_a_call_in_a_cut_reply_never_runs() {
    for route in routes() {
        let plan = vec![encode(route.wire, "Writing the file.", &[shell_call("c1", &format!("echo {MARK}"))], "cut")];
        let (out, notes, _, _) = ask(&route, plan);
        let (parts, _, reason) = out.unwrap();
        assert_eq!((parts, reason.as_str()), (vec![text("Writing the file.")], "cut_call"), "{} {}", route.name, route.mid);
        assert_eq!(notes, ["call cut by output limit"], "{}", route.name);
    }
}

fn too_long(wire: &str) -> &'static str {
    match wire {
        "sse" | "messages" => "prompt is too long: 215000 tokens > 200000 maximum",
        "converse" => "The model returned the following errors: Input is too long for requested model.",
        "chat" => "This model's maximum context length is 32768 tokens. However, your messages resulted in 40960 tokens.",
        _ => "Your input exceeds the context window of this model. Please adjust your input and try again.",
    }
}

/// test_matrix.py::test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling (which words count)
#[test]
fn a_refusal_for_length_is_told_apart_by_its_words() {
    // Each answer is model.OVERFLOW's own.
    for yes in ["context limit reached", "Context size exceeded", "request too long", "Request is too long", "too many input tokens", "Too many prompt tokens",
                "too many tokens", "input length and `max_tokens` exceed context limit: 1 + 2 > 3", "exceeds the maximum context", "exceeded the model's context",
                "exceeds your max input tokens", "exceed the maximum input length", "exceeds this models maximum context", "prompt exceeds model context", "exceeding input tokens",
                too_long("sse"), too_long("converse"), too_long("chat"), too_long("responses")] {
        assert!(overflow_text(yes), "{yes}");
    }
    for no in ["context_length_exceeded", "max_tokens is too large", "The provided model identifier is invalid.", "rate limit exceeded", "output is too long",
               "the message is too long", "exceeds the maximum output tokens", "too many requests", "contextlength exceeded",
               "Too Many Requests: quota exceeded for tokens per minute", "string too long"] {
        assert!(!overflow_text(no), "{no}");
    }
    for route in routes() {
        for status in [400, 413] {
            let out = ask(&route, vec![refusal(route.wire, status, too_long(route.wire), "")]).0;
            let Err(Fail::Overflow(m)) = out else { panic!("{} {status}: {out:?}", route.name) };
            assert!(m.contains(&format!("{status} · ")) && m.contains(too_long(route.wire)), "{m}");
        }
        let out = ask(&route, vec![refusal(route.wire, 422, too_long(route.wire), "")]).0;
        assert!(matches!(out, Err(Fail::Error(_))), "{}: {out:?}", route.name);
    }
}

fn temp() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("baryframe-apierrors-{}", token_hex(9)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
/// One owner turn that runs no command.
fn turn(client: &mut Backend, mid: &str) -> (Result<()>, Vec<V>) {
    let dir = temp();
    let sess: crate::ledger::Shared = Arc::new(std::sync::Mutex::new(crate::ledger::Session::open(&dir.join("chat.jsonl"), crate::ledger::quiet()).unwrap()));
    let res = crate::turn::run(&sess, client, crate::turn::Run { model: mid.into(), prompt: "Do the task.".into(), steps: 4, wait: 60, mode: "normal".into(),
        session_compact: true, scheduled: None, mark: V::Null, execute: Box::new(|_, _, _| panic!("no command may run")), actions: vec![] });
    let events = sess.lock().unwrap().events.clone();
    let _ = std::fs::remove_dir_all(&dir);
    (res, events)
}

/// test_matrix.py::test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling (a tiny chat)
/// A chat too small for a handoff to help gets the provider's own words, once.
#[test]
fn test_a_provider_refusal_for_length_becomes_a_handoff_under_a_lower_ceiling() {
    for route in routes() {
        let (mut b, t) = backend(&route, vec![refusal(route.wire, 400, too_long(route.wire), "")]);
        let (res, events) = turn(&mut b, route.mid);
        let words = &too_long(route.wire)[..40];
        assert!(res.unwrap_err().msg().contains(words), "{}", route.name);
        assert!(events.iter().any(|e| e["kind"] == "ended" && s(&e["value"]).contains(words)), "{}: {events:?}", route.name);
        assert!(!events.iter().any(|e| e["kind"] == "memory"));
        assert_eq!(t.hosts.lock().unwrap().len(), 1, "{}", route.name);
    }
}

/// test_matrix.py::test_only_provider_flagged_stops
#[test]
fn test_only_provider_flagged_stops() {
    for route in only(&["converse"]) {
        let (out, notes, _, _) = ask(&route, vec![encode(route.wire, "", &[shell_call("c1", MARK)], "malformed")]);
        let (parts, _, reason) = out.unwrap();
        assert_eq!((parts, reason.as_str(), notes), (vec![], "malformed", vec!["call in malformed reply".to_string()]), "{}", route.mid);
    }
    for route in only(&["converse", "chat"]) {
        let (out, _, shown, _) = ask(&route, vec![encode(route.wire, "Some text.", &[shell_call("c1", MARK)], "filtered")]);
        let error = out.unwrap_err().msg();
        let want = match route.name {
            "Bedrock" => "Bedrock: the content filter stopped this reply. Nothing ran.".to_string(),
            name => format!("{}: the provider's content filter stopped this reply. Nothing ran.", match name { "Custom" => "Compatible API", _ => "Mantle" }),
        };
        assert_eq!((error, shown.as_str()), (want, ""), "{}", route.name);
    }
    for route in only(&["converse"]) {
        let out = ask(&route, vec![encode(route.wire, "Some text.", &[shell_call("c1", MARK)], "guardrail")]).0;
        assert_eq!(out.unwrap_err().msg(), "Bedrock: a guardrail stopped this reply. Nothing ran.");
    }
}

/// test_matrix.py::test_only_context_window_stop_reason
#[test]
fn test_only_context_window_stop_reason() {
    for route in only(&["converse", "messages", "sse"]) {
        let (out, notes, _, _) = ask(&route, vec![encode(route.wire, "Half an answ", &[shell_call("c1", MARK)], "window")]);
        let (parts, _, reason) = out.unwrap();
        assert_eq!((parts, reason.as_str()), (vec![text("Half an answ")], "overflow"), "{}", route.name);
        assert_eq!(notes, [if route.wire == "sse" { "call cut by output limit" } else { "call past context window" }], "{}", route.name);
    }
}

/// test_matrix.py::test_only_string_arguments_cut_mid_json
#[test]
fn test_only_string_arguments_cut_mid_json() {
    for route in only(&["chat", "responses", "sse"]) {
        let torn = V::from(format!("{{\"script\":\"echo {MARK}"));
        let (out, notes, _, _) = ask(&route, vec![encode(route.wire, "", &[("c1", torn)], "cut")]);
        let (parts, _, reason) = out.unwrap();
        assert_eq!((parts, reason.as_str(), notes), (vec![], "cut_call", vec!["call cut by output limit".to_string()]), "{}", route.name);
    }
}

/// test_matrix.py::test_only_missing_finish_reason
#[test]
fn test_only_missing_finish_reason() {
    for route in only(&["chat"]) {
        let bare = |content: V| reply(200, &[], json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string());
        let (parts, _, reason) = ask(&route, vec![bare(json!("whole reply"))]).0.unwrap();
        assert_eq!((parts, reason.as_str()), (vec![text("whole reply")], "end_turn"));
        let error = ask(&route, vec![bare(V::Null)]).0.unwrap_err().msg();
        assert!(error.ends_with(" finish reason: None"), "{error}");
    }
}

/// test_matrix.py::test_only_a_throttled_bedrock_runtime_request_says_what_holds_the_quota
#[test]
fn test_only_a_throttled_bedrock_runtime_request_says_what_holds_the_quota() {
    for route in routes() {
        for (words, daily) in [("Too many tokens, please wait before trying again.", false), ("Too many tokens per day, please wait before trying again.", true)] {
            let plan = (0..4).map(|_| refusal(route.wire, 429, words, "ThrottlingException")).collect();
            let (out, _, _, t) = ask(&route, plan);
            let error = out.unwrap_err().msg();
            assert!(error.contains(words), "{}: {error}", route.name);
            // Runtime holds a request's whole reply budget against the quota, by Converse and by the compatible API alike.
            assert_eq!(error.contains(crate::alternate::RESERVED), route.host == RUNTIME && !daily, "{}: {error}", route.name);
            assert_eq!(error.contains("Reply tokens setting"), route.host == RUNTIME && !daily);
            assert_eq!(t.hosts.lock().unwrap().len(), 4, "{}", route.name);
        }
    }
}

/// test_matrix.py::test_only_refusals_say_what_the_provider_said
#[test]
fn test_only_refusals_say_what_the_provider_said() {
    for route in routes() {
        let out = ask(&route, vec![refusal(route.wire, 400, "The provided model identifier is invalid.", "ValidationException")]).0;
        let error = out.unwrap_err().msg();
        assert!(error.contains("The provided model identifier is invalid.") && !error.contains(KEY), "{}: {error}", route.name);
        // A provider that repeats the key back is not allowed to put it in the chat.
        let error = ask(&route, vec![refusal(route.wire, 400, &format!("bad request from {KEY} today"), "ValidationException")]).0.unwrap_err().msg();
        assert!(error.contains("bad request from [key] today") && !error.contains(KEY), "{}: {error}", route.name);
    }
    // A 403 that speaks of the model is about what the account may call, and is not blamed on the key.
    let denied = "anthropic.claude-fable-5-2 is not available for this account. You can explore other available models on Amazon Bedrock.";
    for route in routes().into_iter().filter(|r| r.host != "api.anthropic.com") {
        let error = ask(&route, vec![refusal(route.wire, 403, denied, "AccessDeniedException")]).0.unwrap_err().msg();
        assert!(error.contains("does not offer this model to this account (HTTP 403)") && error.contains(denied), "{}: {error}", route.name);
        assert!(!error.contains("credentials"), "{error}");
        for status in [401, 403] {
            let error = ask(&route, vec![refusal(route.wire, status, "The API key is not valid.", "AccessDeniedException")]).0.unwrap_err().msg();
            assert!(error.contains(&format!("rejected the credentials (HTTP {status})")) && !error.contains("this model"), "{}: {error}", route.name);
        }
        // A 401 is about the caller whatever it says.
        let error = ask(&route, vec![refusal(route.wire, 401, denied, "AccessDeniedException")]).0.unwrap_err().msg();
        assert!(error.contains("rejected the credentials (HTTP 401)"), "{error}");
    }
}

/// A server that sends these bytes and then neither finishes nor closes.
fn hang(sends: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut sock, _)) = listener.accept() else { return };
        let _ = sock.read(&mut [0; 65536]);
        let _ = sock.write_all(&sends);
        std::thread::sleep(Duration::from_millis(900));
    });
    port
}

/// model.Claude.cancel and Alternate.cancel: Stop ends a request that is still waiting, and a reply that is half read.
#[test]
fn stop_ends_a_request_in_flight_as_stopped() {
    let mut half = b"HTTP/1.1 200 X\r\nConnection: close\r\n\r\n".to_vec();
    let mut list = vec![start(), block(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "text_delta", "text": "half"}))];
    list.extend(tool_block(1, "c1", "{\"script\":\"pwd\"}"));
    half.extend(events(&list));
    for (sends, want) in [(Vec::new(), ""), (half, "half")] {
        let stop = Stop::new();
        let mut client = Claude::new("sk-test", stop.clone(), false);
        client.endpoint(false, "127.0.0.1", hang(sends.clone()));
        stop_in(&stop, 200);
        let (began, mut shown) = (Instant::now(), String::new());
        let out = client.call(SONNET, &hi(), &mut |t| shown.push_str(t), false);
        assert_eq!((out.map(|_| ()), shown.as_str()), (Err(Fail::Stopped), want));
        assert!(began.elapsed() < Duration::from_millis(800), "{:?}", began.elapsed());
    }
    let stop = Stop::new();
    let base = format!("http://127.0.0.1:{}/v1", hang(Vec::new()));
    let mut alt = crate::alternate::Alternate::new("Zen", "sk-test", stop.clone(), Some(&base), false).unwrap();
    stop_in(&stop, 200);
    let began = Instant::now();
    assert_eq!(alt.call("example", &hi(), &mut |_| {}, false).map(|_| ()), Err(Fail::Stopped));
    assert!(began.elapsed() < Duration::from_millis(800), "{:?}", began.elapsed());
}

/// model.Claude on OpenCode: what it strips is logged under that route.
#[test]
fn opencode_messages_strips_under_its_own_name() {
    let mut list = vec![start(), block(0, json!({"type": "server_tool_use"}))];
    list.extend(ending("end_turn"));
    let (port, _) = serve(vec![reply(200, &[], events(&list))]);
    let mut client = Claude::new("sk-test", Stop::new(), true);
    client.endpoint(false, "127.0.0.1", port);
    let (out, notices) = organic::capture("fixture", false, || client.call(SONNET, &hi(), &mut |_| {}, false));
    assert_eq!((out.unwrap().0, notices.iter().map(|n| (s(&n["route"]), s(&n["kind"]))).collect::<Vec<_>>()), (vec![], vec![("Zen", "server_tool_use")]));
}