//! Bedrock with an AWS profile, where Python hands the request to boto3: the signature, what is sent, and what each refusal says.
//! The expected signatures are botocore 1.44.21's own, for made-up keys and a fixed time (harness\sigv4_truth.py prints them).
use super::*;
use crate::{aws::{Creds, OWN}, provider::{Request, Response, Transport}};
use std::{collections::VecDeque, io::Cursor, sync::Arc};

const AT: f64 = 1797878707.0; // 2026-12-21 18:45:07 UTC
const MODEL: &str = "us.amazon.nova-2-lite-v1:0";
const HOST: &str = "bedrock-runtime.us-east-1.amazonaws.com";
const TOKEN: &str = "IQoJb3JpZ2luX2VjEXAMPLE//token+with/marks==";
fn creds(token: &str) -> Creds { Creds { key: "AKIDEXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(), token: token.into(), expires: None } }

#[test]
fn signatures_are_the_ones_botocore_gives() {
    let body = "{\"messages\":[{\"role\":\"user\",\"content\":[{\"text\":\"caf\\u00e9 \u{2192} ok\"}]}]}".as_bytes();
    let converse = |model: &str| format!("/model/{}/converse", catalog::quote(model, ""));
    let typed: &[(&str, &str)] = &[("Content-Type", "application/json")];
    let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123xyz";
    let page = aws::canonical_query(&[("type", "SYSTEM_DEFINED"), ("nextToken", "a/b+c=="), ("maxResults", "1000")]);
    assert_eq!(page, "maxResults=1000&nextToken=a%2Fb%2Bc%3D%3D&type=SYSTEM_DEFINED");
    let mcp: &[(&str, &str)] = &[("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream"), ("Mcp-Session-Id", "a  b"), ("MCP-Protocol-Version", "2025-06-18")];
    for (method, host, path, query, own, body, service, token, signed, signature) in [
        ("POST", HOST, converse(MODEL), "", typed, body, "bedrock", "", "content-type;host;x-amz-date", "77acdb3b7cff0560b26e8ccd5f391194b8e7dd4ba610f6f9a626b470a0fe8e1f"),
        ("POST", HOST, converse(MODEL), "", typed, body, "bedrock", TOKEN, "content-type;host;x-amz-date;x-amz-security-token", "c1d9ea6e1dc9f99d58e6825be4152f865cb85b58535f90725a6febc68f96a29b"),
        ("POST", HOST, converse(arn), "", typed, body, "bedrock", "", "content-type;host;x-amz-date", "f2fa8680f539daa820f021a99bd9f4639a8aa326cbcce039f44c404d16ef2301"),
        ("GET", "bedrock.us-east-1.amazonaws.com", "/foundation-models".into(), "", &[], b"", "bedrock", "", "host;x-amz-date", "f4bd053405390092715f981c34a0cd9d87285739879db0737464c4cf83504adc"),
        ("GET", "bedrock.us-east-1.amazonaws.com", "/inference-profiles".into(), page.as_str(), &[], b"", "bedrock", TOKEN, "host;x-amz-date;x-amz-security-token", "1dde16de9be54d3b590490286e4f89dbf23a93c9cbf2a33ddf7bef81255d2865"),
        ("POST", "fixture.gateway.bedrock-agentcore.us-east-1.amazonaws.com", "/mcp".into(), "", mcp, body, "bedrock-agentcore", TOKEN,
            "accept;content-type;host;mcp-protocol-version;mcp-session-id;x-amz-date;x-amz-security-token", "f800e799f0179cf0afeab99ceb7a353b4c89a712675bf6a865e015b1e5195cd0"),
    ] {
        let mut want = vec![("X-Amz-Date".to_string(), "20261221T184507Z".to_string()), ("Authorization".to_string(),
            format!("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261221/us-east-1/{service}/aws4_request, SignedHeaders={signed}, Signature={signature}"))];
        if !token.is_empty() { want.push(("X-Amz-Security-Token".into(), token.into())) }
        assert_eq!(aws::sign_with(&creds(token), method, host, &path, query, own, body, "us-east-1", service, AT), want, "{method} {path}");
    }
}

type Answer = std::io::Result<(u16, &'static str, V)>;
#[derive(Default)]
struct Aws { plan: Mutex<VecDeque<Answer>>, sent: Mutex<Vec<(String, Vec<(String, String)>, V)>> }
impl Transport for Aws {
    fn post(&self, r: &Request, _: &Stop) -> std::io::Result<Response> {
        self.sent.lock().unwrap().push((format!("{} {}://{}:{}{}", r.method, if r.https { "https" } else { "http" }, r.host, r.port, r.path),
            r.headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.to_string())).collect(), serde_json::from_slice(r.body).unwrap()));
        let (status, kind, body) = self.plan.lock().unwrap().pop_front().expect("one more request than planned")?;
        Ok(Response { status, headers: vec![("x-amzn-errortype".into(), kind.into())], body: Box::new(Cursor::new(body.to_string().into_bytes())), hook: None })
    }
}
/// One turn on the profile "fixture", whose sign-in is `found`.
fn ask(found: Option<std::result::Result<Creds, String>>, plan: Vec<Answer>) -> (Result<(Vec<V>, V, String)>, Arc<Aws>) {
    OWN.with(|o| *o.borrow_mut() = found.map(|f| ("fixture".into(), f)));
    let net = Arc::new(Aws { plan: Mutex::new(plan.into()), sent: Default::default() });
    let mut a = Alternate::new("Bedrock", "", Stop::new(), None, false).unwrap();
    a.profile = "fixture".into(); a.region = "us-east-1".into(); a.net.transport = net.clone();
    let out = a.call(MODEL, &[user("hello")], &mut |_| {}, false);
    OWN.with(|o| o.borrow_mut().take());
    assert!(net.plan.lock().unwrap().is_empty(), "a planned answer was not asked for");
    (out, net)
}

/// The whole signed route: one HTTPS request to Bedrock Runtime in the profile's region, and nothing of the key but its ID.
#[test]
fn a_signed_turn_sends_one_request_and_reads_the_reply() {
    let reply = json!({"output": {"message": {"role": "assistant", "content": [{"text": "On it."}, {"toolUse": {"toolUseId": "t1", "name": "shell", "input": {"script": "pwd"}}}]}},
        "stopReason": "tool_use", "usage": {"inputTokens": 11, "outputTokens": 3, "totalTokens": 14}, "metrics": {"latencyMs": 1}});
    let (out, net) = ask(Some(Ok(creds(TOKEN))), vec![Ok((200, "", reply))]);
    let (parts, usage, why) = out.unwrap();
    assert_eq!((V::Array(parts), why.as_str()), (json!([{"type": "text", "text": "On it."}, {"type": "tool_use", "id": "t1", "name": "shell", "input": {"script": "pwd"}}]), "tool_use"));
    assert_eq!((&usage["input_tokens"], &usage["output_tokens"]), (&json!(11), &json!(3)));
    let sent = net.sent.lock().unwrap();
    let (line, headers, body) = &sent[0];
    assert_eq!((sent.len(), line.as_str()), (1, "POST https://bedrock-runtime.us-east-1.amazonaws.com:443/model/us.amazon.nova-2-lite-v1%3A0/converse"));
    let head = |k: &str| headers.iter().filter(|h| h.0 == k).map(|h| h.1.as_str()).collect::<Vec<_>>();
    assert_eq!((head("content-type"), head("x-amz-security-token")), (vec!["application/json"], vec![TOKEN]));
    let day = &head("x-amz-date")[0][..8];
    assert!(head("authorization")[0].starts_with(&format!("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/{day}/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, Signature=")));
    assert!(!format!("{headers:?}{body}").contains("wJalrXUtnFEMI"));
    assert_eq!((&body["messages"], &body["system"][0]["text"]), (&json!([{"role": "user", "content": [{"text": "hello"}]}]), &json!(SYSTEM)));
}

#[test]
fn test_quota_and_auth_are_distinct() {
    let good = || Some(Ok(creds("")));
    let no = |kind: &'static str, words: &str| -> Answer { Ok((400, kind, json!({"message": words}))) };
    let sign_in = "AWS credentials expired or missing. Choose Models & keys \u{2192} Sign in to AWS.";
    let quota = |what: &str| format!("Bedrock {what} for {MODEL} in us-east-1. Check AWS model quotas or choose another provider. Signing in again will not change quotas.");
    let throttled = |words: &str| (0..3).map(|_| no("ThrottlingException", words)).collect::<Vec<_>>();
    let gone = |kind: std::io::ErrorKind| (0..3).map(|_| Err(std::io::Error::from(kind))).collect::<Vec<Answer>>();
    for (found, plan, words) in [
        // A quota is not an expired sign-in, and signing in again would not help.
        (good(), throttled("Too many tokens per day"), quota("daily token quota reached")),
        (good(), throttled("Too many requests"), quota("request throttled")+RESERVED),
        (good(), vec![no("ExpiredToken", "x")], sign_in.into()),
        (good(), vec![no("ExpiredTokenException:http://internal.amazon.com/", "x")], sign_in.into()),
        (Some(Err("TokenRetrievalError".into())), vec![], sign_in.into()),
        (Some(Err("CredentialRetrievalError".into())), vec![], "Bedrock failure: CredentialRetrievalError".into()),
        (None, vec![], "Bedrock failure: ProfileNotFound".into()),
        (good(), vec![no("ValidationException", "The provided model identifier is invalid.")], "Bedrock failure: ValidationException \u{b7} The provided model identifier is invalid.".into()),
        (good(), vec![no("AccessDeniedException", "User: arn:aws:iam::123456789012:user/fixture is not authorized")], "Bedrock failure: AccessDeniedException".into()),
        (good(), gone(std::io::ErrorKind::TimedOut), "Bedrock failure: ReadTimeoutError".into()),
        (good(), gone(std::io::ErrorKind::ConnectionRefused), "Bedrock failure: EndpointConnectionError".into()),
    ] {
        let n = plan.len();
        let (out, net) = ask(found, plan);
        assert_eq!((out.unwrap_err().msg(), net.sent.lock().unwrap().len()), (words, n));
    }
    // A throttled request that then succeeds is one turn.
    let done = json!({"output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}}, "stopReason": "end_turn", "usage": {"inputTokens": 1, "outputTokens": 1}});
    let (out, net) = ask(good(), vec![no("ThrottlingException", "Too many requests"), Ok((200, "", done))]);
    assert_eq!((out.unwrap().0, net.sent.lock().unwrap().len()), (vec![json!({"type": "text", "text": "ok"})], 2));
}
