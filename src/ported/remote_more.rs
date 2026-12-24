//! test_deskui.py::test_page_safari_fixes_and_headers
use super::*;

/// One request on its own connection: (status, head, body).
fn ask(port: u16, method: &str, path: &str, token: &str, body: &str) -> (u16, String, String) {
    let auth = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
    let length = if method == "POST" { format!("Content-Length: {}\r\n", body.len()) } else { String::new() };
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    c.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}{length}Connection: close\r\n\r\n{body}").as_bytes()).unwrap();
    let mut got = vec![];
    c.read_to_end(&mut got).unwrap();
    let text = String::from_utf8_lossy(&got).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head and a body");
    (head[9..12].parse().unwrap(), head.to_string(), body.to_string())
}
/// re.search(r'\bprompt\s*\(', page)
fn calls_prompt(page: &str) -> bool {
    page.match_indices("prompt").any(|(at, word)| {
        !page[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') && page[at + word.len()..].trim_start().starts_with('(')
    })
}

#[test]
fn test_page_safari_fixes_and_headers() {
    let secret = "synthetic-safari-token-0123456789";
    let act: Act = Arc::new(|name, args| match name {
        "send" if args[0] == "/set vm_egress web" => Some((403, json!({"error": "Only /wake commands work remotely."}))),
        "send" if args[0] == "busy" => Some((409, json!({"error": "FreeHand is busy."}))),
        "stop" => None,   // the app did not answer in time
        _ => Some((200, json!({"ok": true}))),
    });
    let mut srv = start(0, secret.to_string(), act).unwrap();
    let port = srv.port();

    let (status, head, html) = ask(port, "GET", "/", "", "");
    assert_eq!(status, 200);
    let header = |name: &str| head.lines().find_map(|l| l.strip_prefix(&format!("{name}: "))).unwrap_or("").to_string();
    assert_eq!(header("X-Frame-Options"), "DENY");
    assert_eq!(header("X-Content-Type-Options"), "nosniff");
    assert_eq!(header("Cache-Control"), "no-store");
    assert_eq!(header("Referrer-Policy"), "no-referrer");
    let csp = header("Content-Security-Policy");
    assert!(csp.contains("connect-src 'self'"), "{csp}");
    assert!(csp.contains("form-action 'none'"), "{csp}");
    assert!(!html.contains(secret));
    // A window.prompt() on every poll locked iOS Safari out.
    assert!(!calls_prompt(&html));
    for part in [
        // An inline password field and a Connect button.
        "type=\"password\"", "id=\"tok\"", "id=\"unlock\"",
        // Polling pauses on 401 and 429, and other failures back off.
        "r.status==401", "r.status==429", "if(!r.ok)", "paused=true", "clearTimeout(timer)", "Math.min(delay*2,15000)",
        // iOS Safari's moving viewport and home bar.
        "viewport-fit=cover", "100dvh", "env(safe-area-inset-bottom",
    ] {
        assert!(html.contains(part), "{part}");
    }

    for (path, body, want) in [("/api/send", "{\"text\":\"/set vm_egress web\"}", 403), ("/api/send", "{\"text\":\"busy\"}", 409), ("/api/stop", "{}", 503)] {
        let (status, _, reply) = ask(port, "POST", path, secret, body);
        assert_eq!(status, want, "{body}");
        let reply: V = serde_json::from_str(&reply).unwrap();
        assert!(reply["error"].is_string(), "{reply}");
    }
    // After too many wrong tokens even the right one waits.
    for _ in 0..MISSES { assert_eq!(ask(port, "GET", "/api/state", "wrong", "").0, 401); }
    let (status, _, reply) = ask(port, "GET", "/api/state", secret, "");
    assert_eq!(status, 429);
    assert!(serde_json::from_str::<V>(&reply).unwrap()["error"].is_string(), "{reply}");
    srv.stop();
}
