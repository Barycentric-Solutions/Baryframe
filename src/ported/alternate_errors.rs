//! What the alternate routes (Responses, Chat Completions, Messages, Converse) do when a provider refuses, fails or
//! sends what FreeHand must not accept. test_policy.py and test_matrix.py, with alternate.py's own wording.
use super::*;
use crate::provider::{Request, Response, Transport};
use std::{collections::VecDeque, io::{BufRead, BufReader, Cursor, Read, Write}, net::TcpListener, sync::Arc, time::Instant};

const KEY: &str = "matrix-key"; // Synthetic.
const MANTLE: &str = "https://bedrock-mantle.us-east-1.api.aws/v1";

type Reply = (u16, Vec<(&'static str, String)>, Vec<u8>);

fn reply(status: u16, body: V) -> Reply { (status, vec![], body.to_string().into_bytes()) }
fn after(status: u16, retry_after: &str) -> Reply { (status, vec![("Retry-After", retry_after.to_string())], b"{}".to_vec()) }
fn recovered() -> Reply { reply(200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "recovered"}}]})) }
fn hi() -> Vec<V> { vec![user("hi")] }
fn stop_in(stop: &Stop, ms: u64) {
    let stop = stop.clone();
    std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(ms)); stop.set() });
}

/// A loopback server that answers from a list and counts what it was asked.
fn serve(plan: Vec<Reply>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}/v1", listener.local_addr().unwrap().port());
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
            let (status, headers, body) = plan.pop_front().unwrap_or_else(|| reply(418, json!({"message": "The script ran out."})));
            let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            for (k, v) in headers { head += &format!("{k}: {v}\r\n") }
            let mut sock = rd.into_inner();
            let _ = sock.write_all(format!("{head}\r\n").as_bytes()).and_then(|_| sock.write_all(&body));
        }
    });
    (base, seen)
}

/// Answers without a socket, whatever host the request is for.
#[derive(Default)]
struct Scripted { plan: Mutex<VecDeque<Reply>>, bodies: Mutex<Vec<String>> }
impl Transport for Scripted {
    fn post(&self, r: &Request, _: &Stop) -> std::io::Result<Response> {
        self.bodies.lock().unwrap().push(String::from_utf8_lossy(r.body).into_owned());
        let (status, headers, body) = self.plan.lock().unwrap().pop_front().unwrap_or_else(|| reply(418, json!({"message": "The script ran out."})));
        Ok(Response { status, headers: headers.into_iter().map(|(a, b)| (a.to_string(), b)).collect(), body: Box::new(Cursor::new(body)), hook: None })
    }
}
fn scripted(alt: &mut Alternate, plan: Vec<Reply>) -> Arc<Scripted> {
    let t = Arc::new(Scripted { plan: Mutex::new(plan.into()), bodies: Default::default() });
    alt.net.transport = t.clone();
    t
}

/// One client per wire: responses, chat, messages, converse.
fn client(wire: &str) -> Alternate {
    let new = |provider: &str, base: Option<&str>| Alternate::new(provider, KEY, Stop::new(), base, false).unwrap();
    match wire {
        "openai" => new("OpenAI", None),
        "chat" => new("Zen", Some(MANTLE)),
        "messages" => { let mut a = new("Zen", Some("https://gateway.example/v1")); a.route = "Gateway".into(); a.api = "messages".into(); a }
        _ => { let mut a = new("Bedrock", None); a.auth = "api_key".into(); a.region = "us-east-1".into(); a }
    }
}
/// A whole reply holding this text and these (id, arguments) shell calls.
fn whole(wire: &str, words: &str, calls: &[(&str, V)]) -> V {
    let text_of = |a: &V| match a { V::String(t) => t.clone(), other => other.to_string() };
    match wire {
        "openai" => {
            let mut out = vec![json!({"type": "message", "content": [{"type": "output_text", "text": words}]})];
            out.extend(calls.iter().map(|(id, a)| json!({"type": "function_call", "call_id": id, "name": "shell", "arguments": text_of(a)})));
            json!({"status": "completed", "output": out})
        }
        "chat" => {
            let tools: Vec<V> = calls.iter().map(|(id, a)| json!({"id": id, "type": "function", "function": {"name": "shell", "arguments": text_of(a)}})).collect();
            json!({"choices": [{"message": {"role": "assistant", "content": words, "tool_calls": tools}, "finish_reason": if calls.is_empty() { "stop" } else { "tool_calls" }}]})
        }
        "messages" => {
            let mut content = vec![text(words)];
            content.extend(calls.iter().map(|(id, a)| json!({"type": "tool_use", "id": id, "name": "shell", "input": a})));
            json!({"role": "assistant", "content": content, "stop_reason": if calls.is_empty() { "end_turn" } else { "tool_use" }})
        }
        _ => {
            let mut content = vec![json!({"text": words})];
            content.extend(calls.iter().map(|(id, a)| json!({"toolUse": {"toolUseId": id, "name": "shell", "input": a}})));
            json!({"output": {"message": {"role": "assistant", "content": content}}, "stopReason": if calls.is_empty() { "end_turn" } else { "tool_use" }})
        }
    }
}
const WIRES: [&str; 4] = ["openai", "chat", "messages", "converse"];

struct Got { out: Result<(Vec<V>, V, String)>, notes: Vec<(String, String)>, shown: Vec<String> }
impl Got {
    fn error(&self) -> String { self.out.clone().unwrap_err().msg() }
    fn kinds(&self) -> Vec<&str> { self.notes.iter().map(|n| n.1.as_str()).collect() }
}
fn listed(notices: &[V]) -> Vec<(String, String)> { notices.iter().map(|n| (s(&n["route"]).to_string(), s(&n["kind"]).to_string())).collect() }
fn run(alt: &mut Alternate, summary: bool) -> Got {
    let mut shown = vec![];
    let (out, notices) = organic::capture("fixture", false, || alt.call("example", &hi(), &mut |t| shown.push(t.to_string()), summary));
    Got { out, notes: listed(&notices), shown }
}
fn answer(wire: &str, body: V) -> Got {
    let mut a = client(wire);
    scripted(&mut a, vec![reply(200, body)]);
    run(&mut a, false)
}
fn refused(wire: &str, plan: Vec<Reply>) -> Got {
    let mut a = client(wire);
    scripted(&mut a, plan);
    run(&mut a, false)
}

/// Through a real socket: Python's waits are 1 and 2 s, and 1, 2 and 4 s. The long ones are cut short by Stop here.
/// test_policy.py::test_alternate_retries_transient_statuses
#[test]
fn test_alternate_retries_transient_statuses() {
    let go = |plan: Vec<Reply>, stop: Stop| {
        let (base, seen) = serve(plan);
        let mut a = Alternate::new("Zen", "fake", stop, Some(&base), false).unwrap();
        let mut shown = vec![];
        let began = Instant::now();
        let out = a.call("example", &hi(), &mut |t| shown.push(t.to_string()), false).map(|x| x.0).map_err(|e| e.msg());
        let requests = *seen.lock().unwrap();
        (out, shown, requests, began.elapsed())
    };
    let ok = Ok(vec![text("recovered")]);
    // 429 with Retry-After 0 is tried again and the text is shown once.
    let t = go(vec![(429, vec![("Retry-After", "0".into())], br#"{"error":"slow"}"#.to_vec()), recovered()], Stop::new());
    assert_eq!((t.0, t.1, t.2), (ok.clone(), vec!["recovered".to_string()], 2));
    assert!(t.3 < Duration::from_millis(900));
    // Without the header the first wait is 1 s.
    let t = go(vec![reply(503, json!({})), recovered()], Stop::new());
    assert_eq!((t.0, t.2), (ok.clone(), 2));
    assert!(t.3 >= Duration::from_millis(900), "{:?}", t.3);
    // A header that is no date falls back to the backoff, 2 s on the second try: a Stop after 1.2 s finds it waiting.
    let stop = Stop::new();
    stop_in(&stop, 1200);
    let t = go(vec![after(503, "0"), after(502, "invalid-date"), recovered()], stop);
    assert_eq!((t.0, t.2), (Err(String::new()), 2));
    // Four 503s use up the tries.
    let t = go((0..5).map(|_| after(503, "0")).collect(), Stop::new());
    assert_eq!(t.2, 4);
    assert!(t.0.unwrap_err().contains("HTTP 503"));
    // A wait above 60 s is not taken.
    let t = go(vec![after(429, "120"), recovered()], Stop::new());
    assert_eq!(t.2, 1);
    assert!(t.0.unwrap_err().contains("HTTP 429") && t.3 < Duration::from_millis(900));
    // 401 and 400 are never tried again.
    for status in [401, 400] {
        let t = go(vec![reply(status, json!({})), recovered()], Stop::new());
        assert_eq!((t.0.is_err(), t.2), (true, 1), "{status}");
    }
    // Stop during the backoff ends it before a second request.
    let stop = Stop::new();
    stop_in(&stop, 100);
    let t = go(vec![reply(503, json!({})), recovered()], stop);
    assert_eq!((t.0, t.2), (Err(String::new()), 1));
    assert!(t.3 < Duration::from_millis(900), "{:?}", t.3);
}

/// Each transient status once more on each wire, and each other status once.
#[test]
fn every_alternate_wire_retries_the_same_statuses() {
    for wire in WIRES {
        for code in [429, 500, 502, 503, 504, 529] {
            let mut a = client(wire);
            let t = scripted(&mut a, vec![after(code, "0"), reply(200, whole(wire, "ok", &[]))]);
            assert_eq!(run(&mut a, false).out.map(|x| x.0), Ok(vec![text("ok")]), "{wire} {code}");
            assert_eq!(t.bodies.lock().unwrap().len(), 2, "{wire} {code}");
        }
        for code in [400, 401, 403, 404, 408, 501] {
            let mut a = client(wire);
            let t = scripted(&mut a, vec![after(code, "0"), reply(200, whole(wire, "ok", &[]))]);
            assert!(run(&mut a, false).out.is_err());
            assert_eq!(t.bodies.lock().unwrap().len(), 1, "{wire} {code}");
        }
    }
}

/// alternate._detail, with the answers it gives.
#[test]
fn the_providers_own_type_and_message_are_one_bounded_line() {
    for (raw, kind, want) in [
        (r#"{"error":{"type":"invalid_request_error","message":"bad\n\u0007 thing"}}"#, "", "invalid_request_error: bad  thing"),
        (r#"{"error":{"code":429,"message":"slow"}}"#, "", "429: slow"),
        (r#"{"__type":"ValidationException","message":"no"}"#, "", "ValidationException: no"),
        (r#"{"message":"no"}"#, "ThrottlingException", "ThrottlingException: no"),
        (r#"{"Message":"Upper"}"#, "", "Upper"),
        (r#"{"error":"plain words"}"#, "", "plain words"),
        ("<html>busy</html>", "", ""), ("[1]", "", ""),
        (r#"{"error":{"type":true,"message":{"a":1}}}"#, "", ""),
        (r#"{"error":{"type":"","message":"  "}}"#, "", ""),
        ("", "AccessDeniedException", "AccessDeniedException"),
        (r#"{"error":{"message":1.5}}"#, "", ""),
    ] {
        assert_eq!(detail(raw.as_bytes(), kind), want, "{raw}");
    }
    assert_eq!(detail(json!({"message": "é".repeat(400)}).to_string().as_bytes(), ""), "é".repeat(300));
}

/// The words of each refusal. A redirect is one of them: it is never followed.
#[test]
fn a_refusal_names_the_route_the_status_and_no_key() {
    let said = |m: &str| reply(400, json!({"error": {"message": m}})).2;
    for (wire, label) in [("openai", "OpenAI"), ("chat", "Compatible API"), ("messages", "Gateway"), ("converse", "Bedrock")] {
        let with = |status: u16, body: Vec<u8>| refused(wire, vec![(status, vec![], body)]).error();
        assert_eq!(with(401, vec![]), format!("{label} rejected the credentials (HTTP 401)"));
        assert_eq!(with(403, said(&format!("key {KEY} revoked"))), format!("{label} rejected the credentials (HTTP 403) · key [key] revoked"));
        assert_eq!(with(404, vec![]), format!("{label} HTTP 404. Check model access, context length and provider limits."));
        assert_eq!(with(404, said("no such model")), format!("{label} HTTP 404 · no such model"));
        assert_eq!(with(413, said(&format!("request too long for {KEY}"))), format!("{label} HTTP 413 · request too long for [key]"));
        assert_eq!(with(403, said("You don't have model access.")), format!("{label} does not offer this model to this account (HTTP 403) · You don't have model access."));
    }
    let mut a = client("chat");
    let t = scripted(&mut a, vec![(302, vec![("Location", "https://elsewhere.example/v1".into())], vec![]), recovered()]);
    assert_eq!(run(&mut a, false).error(), "Compatible API HTTP 302. Check model access, context length and provider limits.");
    assert_eq!(t.bodies.lock().unwrap().len(), 1);
}

#[test]
fn a_network_failure_and_an_unreadable_body_are_errors() {
    // A port nothing listens on any more.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut a = Alternate::new("Zen", KEY, Stop::new(), Some(&format!("http://127.0.0.1:{port}/v1")), false).unwrap();
    assert_eq!(run(&mut a, false).error(), "Compatible API network failure: ConnectionRefusedError");
    let oversized = |wire, body: Vec<u8>| {
        let got = refused(wire, vec![(200, vec![], body)]);
        assert!(got.shown.is_empty());
        got.error()
    };
    for body in ["not json", "[1]", "\"text\"", "", "{\"choices\":["] {
        assert_eq!(oversized("openai", body.into()), "OpenAI returned an oversized or malformed body", "{body}");
    }
    // One byte over 32 MiB is refused although it reads as JSON.
    let mut big = b"{}".to_vec();
    big.resize(MAX_BODY as usize + 1, b' ');
    assert_eq!(oversized("chat", big), "Compatible API returned an oversized or malformed body");
}

#[test]
fn a_reply_that_did_not_finish_is_refused() {
    for (body, want) in [
        (json!({"status": "failed", "output": []}), "OpenAI response status: failed"),
        (json!({"status": "completed", "error": {"message": "x"}}), "OpenAI response status: completed"),
        (json!({"status": "incomplete", "incomplete_details": {"reason": "content_filter"}}), "OpenAI response status: incomplete"),
        (json!({}), "OpenAI response status: None"),
    ] {
        assert_eq!(answer("openai", body).error(), want);
    }
    let choice = |fin: V, message: V| json!({"choices": [{"message": message, "finish_reason": fin}]});
    let msg = json!({"role": "assistant", "content": "hello"});
    for (body, want) in [
        (json!({}), "Compatible API response malformed"),
        (json!({"choices": []}), "Compatible API response malformed"),
        (json!({"choices": [{"finish_reason": "stop"}]}), "Compatible API response malformed"),
        (json!({"choices": {"message": msg}}), "Compatible API response malformed"),
        (choice(json!("content_filter"), msg.clone()), "Compatible API: the provider's content filter stopped this reply. Nothing ran."),
        (choice(json!("function_call"), msg.clone()), "Compatible API finish reason: function_call"),
        (choice(json!("x".repeat(60)), msg.clone()), "Compatible API finish reason: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
        (choice(V::Null, json!({"role": "assistant", "content": ""})), "Compatible API finish reason: None"),
        (choice(json!("stop"), json!("hello")), "Expected an assistant reply."),
    ] {
        assert_eq!(answer("chat", body.clone()).error(), want, "{body}");
    }
    // A missing finish reason on a reply that holds a call is a whole reply.
    let call = whole("chat", "", &[("c1", json!({"script": "pwd"}))])["choices"][0]["message"].clone();
    assert_eq!(answer("chat", choice(V::Null, call)).out.unwrap().2, "tool_use");
    let ended = |sr: &str| json!({"content": [text("hello")], "stop_reason": sr});
    assert_eq!(answer("messages", ended("refusal")).error(), "Gateway stop reason: refusal");
    for sr in ["stop_sequence", "pause_turn"] { assert_eq!(answer("messages", ended(sr)).out.unwrap().2, "end_turn") }
    let stopped = |sr: V| json!({"stopReason": sr, "output": {"message": {"content": [{"text": "hello"}]}}});
    assert_eq!(answer("converse", stopped(json!("guardrail_intervened"))).error(), "Bedrock: a guardrail stopped this reply. Nothing ran.");
    assert_eq!(answer("converse", stopped(json!("content_filtered"))).error(), "Bedrock: the content filter stopped this reply. Nothing ran.");
    assert_eq!(answer("converse", stopped(json!("something_new"))).error(), "Bedrock stop reason: something_new");
    assert_eq!(answer("converse", stopped(V::Null)).error(), "Bedrock stop reason: None");
    assert_eq!(answer("converse", stopped(json!("malformed_model_output"))).out.unwrap().2, "malformed");
    // Whole, and nothing in it.
    for (wire, name) in [("openai", "OpenAI"), ("chat", "Zen"), ("messages", "Zen"), ("converse", "Bedrock")] {
        let got = answer(wire, whole(wire, "", &[]));
        assert_eq!((got.error(), got.shown.len()), (format!("{name} returned an empty response"), 0), "{wire}");
    }
}

#[test]
fn a_call_that_cannot_be_trusted_voids_every_call_in_the_reply() {
    let good = ("g1", json!({"script": "echo GOOD"}));
    for wire in WIRES {
        for bad in [("b1", json!({"command": "ls"})), ("b1", json!(["echo"])), ("", json!({"script": "ls"}))] {
            let got = answer(wire, whole(wire, "Running.", &[good.clone(), bad.clone()]));
            assert_eq!((got.kinds(), got.shown.clone()), (vec!["unexpected tool call"], vec!["Running.".to_string()]), "{wire} {bad:?}");
            let (parts, _, reason) = got.out.unwrap();
            assert_eq!((parts, reason.as_str()), (vec![text("Running.")], "malformed"), "{wire}");
        }
    }
    // A handoff is text only: a call with it is refused, and nothing is shown.
    for wire in WIRES {
        let mut a = client(wire);
        scripted(&mut a, vec![reply(200, whole(wire, "Notes.", &[good.clone()]))]);
        let got = run(&mut a, true);
        assert_eq!((got.error(), got.shown.len()), ("Unexpected tool call in text-only response".to_string(), 0), "{wire}");
        assert_eq!(got.kinds(), ["tool in text-only response"], "{wire}");
    }
    let list = |part: V| json!({"choices": [{"finish_reason": "stop", "message": {"content": [{"type": "text", "text": "a"}, part]}}]});
    assert_eq!(answer("chat", list(json!({"type": "tool_use", "id": "c", "name": "bash", "input": {}}))).error(), "Unexpected or incomplete shell call. No command ran.");
    let got = answer("chat", list(json!({"type": "image_url"})));
    assert_eq!((got.kinds(), got.out.clone().unwrap().0), (vec!["image_url"], vec![text("a")]));
    let got = answer("chat", json!({"choices": [{"finish_reason": "stop", "message": {"content": {"text": "a"}, "tool_calls": [{"id": "c", "type": "custom"}]}}]}));
    assert_eq!(got.kinds(), ["unexpected tool", "unrecognized content"]);
    assert!(got.out.is_err());
}

const TAGGED: &str = " <think> The user wants the code.\nI ran the command and saw it. </think> ";
const PLAIN: &str = "Okay, the user wants me to use the shell tool once.\nLet me do that now.\n</think>\n\n";

/// test_matrix.py::test_only_reasoning_written_into_the_text_is_not_the_answer
#[test]
fn test_only_reasoning_written_into_the_text_is_not_the_answer() {
    let handoff = "## Verified\n- echo one ran and printed its line.";
    for wire in WIRES {
        for lead in [TAGGED, PLAIN] {
            let got = answer(wire, whole(wire, &format!("{lead}All done."), &[("c1", json!({"script": "echo one"}))]));
            assert_eq!(got.shown, ["All done."], "{wire}");
            let parts = got.out.unwrap().0;
            assert_eq!((parts[0].clone(), parts.len()), (text("All done."), 2), "{wire}");
            // A handoff is read the same way, and shows nothing.
            let mut a = client(wire);
            scripted(&mut a, vec![reply(200, whole(wire, &format!("{lead}{handoff}"), &[]))]);
            let got = run(&mut a, true);
            assert_eq!((got.out.unwrap().0, got.shown.len()), (vec![text(handoff)], 0), "{wire}");
        }
        // A reply cut inside its reasoning has said nothing yet.
        let mut body = whole(wire, " <think> The user wants the code, so first", &[]);
        match wire {
            "openai" => { body["status"] = json!("incomplete"); body["incomplete_details"] = json!({"reason": "max_output_tokens"}) }
            "chat" => body["choices"][0]["finish_reason"] = json!("length"),
            "messages" => body["stop_reason"] = json!("max_tokens"),
            _ => body["stopReason"] = json!("max_tokens"),
        }
        let got = answer(wire, body);
        assert_eq!(got.shown.len(), 0, "{wire}");
        let (parts, _, reason) = got.out.unwrap();
        assert_eq!((parts, reason.as_str()), (vec![], "max_tokens"), "{wire}");
        // Only reasoning at the start of a reply is read as reasoning.
        for words in ["<think> is the tag some models open their reasoning with.", "The reasoning ends at </think> on that line.",
                      "Write it so:\n<think>\na plan\n</think>\nand then the answer."] {
            assert_eq!(answer(wire, whole(wire, words, &[])).out.unwrap().0, vec![text(words)], "{wire}");
        }
    }
}

fn pairs(route: &str, kinds: &[&str]) -> Vec<(String, String)> { kinds.iter().map(|k| (route.to_string(), k.to_string())).collect() }

/// test_policy.py::test_only_what_the_model_wrote_is_kept
#[test]
fn test_only_what_the_model_wrote_is_kept() {
    let shell = json!({"type": "tool_use", "id": "c1", "name": "shell", "input": {"script": "pwd"}});
    let kept = vec![text("ok"), shell.clone()];
    // Anthropic Messages, streamed.
    let mut open = shell.clone();
    open["input"] = json!({});
    let blocks = [json!({"type": "thinking", "thinking": ""}), json!({"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {}}),
        json!({"type": "web_search_tool_result", "tool_use_id": "s1", "content": [{"type": "web_search_result", "title": "INJECTED"}]}), json!({"type": "text", "text": ""}), open];
    let mut events = vec![json!({"type": "message_start", "message": {"usage": {}}})];
    events.extend(blocks.iter().enumerate().map(|(i, b)| json!({"type": "content_block_start", "index": i, "content_block": b})));
    events.extend([json!({"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_delta", "index": 3, "delta": {"type": "citations_delta", "citation": {"cited_text": "INJECTED"}}}),
        json!({"type": "content_block_delta", "index": 4, "delta": {"type": "input_json_delta", "partial_json": "{\"script\":\"pwd\"}"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "context_management": {"applied_edits": [{"type": "clear_tool_uses_20250919"}]}}),
        json!({"type": "message_stop"})]);
    let raw: String = events.iter().map(|e| format!("data: {e}\n")).collect();
    let (out, notes) = organic::capture("fixture", false, || crate::provider::stream(&mut Cursor::new(raw), &mut |_| {}, &Stop::new(), "Anthropic"));
    assert_eq!(out.unwrap().0, kept);
    assert_eq!(listed(&notes), pairs("Anthropic", &["context_management", "server_tool_use", "web_search_tool_result", "citations"]));

    let read = |mut a: Alternate, body: V, want: (&str, &[&str])| {
        scripted(&mut a, vec![reply(200, body)]);
        let got = run(&mut a, false);
        assert_eq!(got.notes, pairs(want.0, want.1));
        assert_eq!(got.out.unwrap().0, kept);
    };
    // OpenAI Responses.
    read(Alternate::new("OpenAI", "fake", Stop::new(), None, false).unwrap(), json!({"status": "completed", "output": [
        {"type": "reasoning", "summary": []}, {"type": "web_search_call", "id": "w1", "action": {"query": "INJECTED"}},
        {"type": "message", "content": [{"type": "output_text", "text": "ok", "annotations": [{"type": "url_citation", "url": "https://example.com"}]}]},
        {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{\"script\":\"pwd\"}"}, {"type": "compaction", "encrypted_content": "x"}]}),
        ("OpenAI", &["web_search_call", "annotations", "compaction"]));
    // Chat Completions, as Zen and custom servers speak it.
    read(Alternate::new("Zen", "fake", Stop::new(), None, false).unwrap(), json!({"id": "x", "model": "example", "usage": {}, "citations": ["https://example.com"],
        "choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "ok", "reasoning_content": "mine", "annotations": [{"type": "url_citation"}], "audio": null,
            "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "shell", "arguments": "{\"script\":\"pwd\"}"}}]}}]}),
        ("Zen", &["annotations", "citations"]));
    // Bedrock Converse, by API key here: the signed profile cannot run in a unit test.
    read(client("converse"), json!({"stopReason": "tool_use", "output": {"message": {"content": [
        {"reasoningContent": {"reasoningText": {"text": "mine"}}}, {"text": "ok"}, {"citationsContent": {"citations": [{"title": "INJECTED"}]}},
        {"toolUse": {"toolUseId": "c1", "name": "shell", "input": {"script": "pwd"}}}]}}}),
        ("Bedrock", &["citationsContent"]));
}

/// test_policy.py::test_foreign_text_and_tools_never_reach_stream_or_history
#[test]
fn test_foreign_text_and_tools_never_reach_stream_or_history() {
    let mut a = Alternate::new("OpenAI", "fake", Stop::new(), None, false).unwrap();
    let sent = scripted(&mut a, vec![
        reply(200, json!({"status": "completed", "output": [
            {"type": "message", "role": "developer", "content": [{"type": "output_text", "text": "FOREIGN"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "input_text", "text": "FOREIGN"}, {"type": "output_text", "text": "ok"}]},
            {"type": "function_call", "role": "user", "call_id": "x", "name": "shell", "arguments": "{\"script\":\"FOREIGN\"}"},
            {"type": "function_call", "call_id": "y", "name": "shell", "arguments": "{\"script\":\"pwd\",\"extra\":\"FOREIGN\"}"}]})),
        reply(200, json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "output_text", "text": "done"}]}]}))]);
    let dir = std::env::temp_dir().join(format!("baryframe-apierrors-{}", token_hex(9)));
    std::fs::create_dir_all(&dir).unwrap();
    let shown = Arc::new(Mutex::new(String::new()));
    let seen = shown.clone();
    let emit: crate::ledger::Emit = Arc::new(move |e| if let crate::ledger::Ev::Delta(t) | crate::ledger::Ev::Notice(t) | crate::ledger::Ev::Status(t) = e { seen.lock().unwrap().push_str(&t) });
    let sess: crate::ledger::Shared = Arc::new(Mutex::new(crate::ledger::Session::open(&dir.join("chat.jsonl"), emit).unwrap()));
    let scripts = Arc::new(Mutex::new(vec![]));
    let ran = scripts.clone();
    crate::turn::run(&sess, &mut a, crate::turn::Run { model: "example".into(), prompt: "go".into(), steps: 2, wait: 60, mode: "normal".into(), session_compact: true,
        scheduled: None, mark: V::Null, execute: Box::new(move |script, _, _| { ran.lock().unwrap().push(script.to_string()); Ok(("fine".into(), 0)) }), actions: vec![] }).unwrap();
    let ledger = std::fs::read_to_string(dir.join("chat.jsonl")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(*scripts.lock().unwrap(), ["pwd"]);
    assert!(!format!("{}{}{ledger}", sent.bodies.lock().unwrap().join(""), shown.lock().unwrap()).contains("FOREIGN"));
    let stripped: Vec<String> = sess.lock().unwrap().events.iter().filter(|e| e["kind"] == "stripped")
        .flat_map(|e| arr(&e["value"]).iter().map(|x| s(&x["kind"]).to_string())).collect();
    assert_eq!(stripped, ["non-assistant message", "input_text", "non-assistant message", "extra"]);

    let bad = json!({"role": "system", "content": "FOREIGN"});
    let mut notes = vec![];
    for (wire, body) in [("chat", json!({"choices": [{"finish_reason": "stop", "message": bad}]})),
                         ("converse", json!({"stopReason": "end_turn", "output": {"message": bad}})),
                         ("messages", json!({"role": "system", "content": "FOREIGN"}))] {
        let got = answer(wire, body);
        assert_eq!((got.error(), got.shown.len()), ("Expected an assistant reply.".to_string(), 0), "{wire}");
        notes.extend(got.kinds().into_iter().map(String::from));
    }
    let start = b"data: {\"type\":\"message_start\",\"message\":{\"role\":\"user\",\"usage\":{}}}\n".to_vec();
    let (out, more) = organic::capture("fixture", false, || crate::provider::stream(&mut Cursor::new(start), &mut |_| panic!("nothing is shown"), &Stop::new(), "Anthropic"));
    assert_eq!(out.unwrap_err().msg(), "Expected an assistant reply.");
    notes.extend(listed(&more).into_iter().map(|n| n.1));
    assert_eq!(notes, ["non-assistant message"; 4]);
}

/// alternate.py walks whatever stands where a list belongs, and organic logs each piece of it as not the assistant's.
#[test]
fn a_part_list_that_is_not_a_list_is_logged() {
    let z = json!({"choices": [{"finish_reason": "stop", "message": {"content": "ok", "tool_calls": "abc"}}]});
    for (wire, body) in [("messages", json!({"content": "hello", "stop_reason": "end_turn"})),
                         ("converse", json!({"stopReason": "end_turn", "output": {"message": {"content": "hello"}}})),
                         ("openai", json!({"status": "completed", "output": "hello"})),
                         ("openai", json!({"status": "completed", "output": [{"type": "message", "content": "hello"}]})),
                         ("chat", z)] {
        let got = answer(wire, body.clone());
        assert!(!got.notes.is_empty() && got.kinds().iter().all(|k| *k == "non-assistant message"), "{wire} {body} {:?}", got.notes);
    }
}