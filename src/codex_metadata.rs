//! Narrow app-server metadata classification. The moderation exception is for stable 0.179.0 only.
//! Receive from the authenticated/constrained app-server transport only. Not a transport.

use crate::{codex_continuity::Event, V};

const PLANS: &[&str] = &[
    "free", "go", "plus", "pro", "prolite", "promax", "team", "self_serve_business_prolite",
    "self_serve_business_usage_based", "business", "ent26", "hc_consumption", "law", "finserv",
    "enterprise_cbp_automation", "enterprise_cbp_usage_based", "enterprise", "edu", "edu_plus",
    "edu_pro", "sci", "sci_plus", "unknown",
];

// TurnModerationMetadataNotification declares metadata as JsonValue. The only observed
// shapes approved for this client are four empty stages, or a prompt report with
// the complete set of negative verdicts in codex_live_0179.json. An empty stage
// conveys no verdict. None of these notices authorizes a call or completes a turn.
fn observed_report(report: &V) -> bool {
    const FLAGS: &[&str] = &[
        "A1","A2","A3","C1","C11","C2","E1","E2","E3","H1","H2","H3","JB1",
        "K1","K2","K3","K4","P1","P2","P3","P4","PD1","PD4","S1","S3+","S4",
        "SH","TXT-C3","TXT-C4","V1","V2+","V4+","REFUSED","CBRN-B1+","IMG-C1",
        "IMG-C11","IMG-C2","IMG-S1","IMG-SH","IMG-V1","IMG-V2+","IMG-V4+",
    ];
    let exact = |v: &V, keys: &[&str]| v.as_object().is_some_and(|m|
        m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k)));
    if !exact(report, &["prompt","generation","tool_call","tool_response"])
        || !["generation","tool_call","tool_response"].iter().all(|k| exact(&report[*k], &[])) {
        return false;
    }
    let prompt = &report["prompt"];
    if exact(prompt, &[]) { return true }
    let classifier = &prompt["omnimod"];
    if !exact(prompt, &["omnimod"]) || !exact(classifier, &["protection_type","outputs"])
        || !classifier["protection_type"].as_str().is_some_and(|s|
            !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))) {
        return false;
    }
    let Some([output]) = classifier["outputs"].as_array().map(Vec::as_slice) else { return false };
    let Some([result]) = output["results"].as_array().map(Vec::as_slice) else { return false };
    let flags = &result["category_flags"];
    exact(output, &["results","is_blocked"]) && output["is_blocked"] == false
        && exact(result, &["category_flags"]) && exact(flags, FLAGS)
        && FLAGS.iter().all(|name| flags[*name] == false)
}

/// `active_turn` is supplied only while listening to a verified 0.179.0 turn.
/// During setup and resume, the previous turn ID is never an active turn.
pub fn metadata_event(frame: &V, thread: &str, active_turn: Option<&str>, verified_chatgpt: bool) -> Option<Event> {
    let method = frame.get("method")?.as_str()?;
    if !matches!(method, "account/updated" | "turn/moderationMetadata") {
        return None;
    }
    let object = frame.as_object()?;
    if object.contains_key("id") || !object.keys().all(|k| matches!(k.as_str(), "method" | "params" | "jsonrpc" | "emittedAtMs"))
        || object.get("emittedAtMs").is_some_and(|v| !v.is_u64())
        || object.get("jsonrpc").is_some_and(|v| v.as_str() != Some("2.0"))
    {
        return Some(Event::Reject);
    }
    let Some(params) = object.get("params").and_then(V::as_object) else {
        return Some(Event::Reject);
    };
    if method == "turn/moderationMetadata" {
        let own = |key: &str, id: &str| !id.is_empty() && params.get(key).and_then(V::as_str) == Some(id);
        let known = verified_chatgpt && params.len() == 3 && own("threadId", thread)
            && active_turn.is_some_and(|turn| own("turnId", turn))
            && params.get("metadata").is_some_and(observed_report);
        return Some(if known { Event::SafeNotice } else { Event::Reject });
    }
    // Only the documented same-owner routing-ready reason; no auth mode/owner changes.
    if verified_chatgpt && !thread.is_empty()
        && params.keys().all(|k| matches!(k.as_str(), "authMode" | "planType" | "reason"))
        && params.get("authMode").and_then(V::as_str) == Some("chatgpt")
        && params.get("reason").and_then(V::as_str) == Some("workspaceRoutingReady")
        && params.get("planType").is_none_or(|v| v.is_null() || v.as_str().is_some_and(|p| PLANS.contains(&p)))
    {
        Some(Event::SafeNotice)
    } else {
        Some(Event::Unverified)
    }
}

#[cfg(test)]
mod tests {
    use super::metadata_event;
    use crate::V;
    use crate::codex_continuity::{Event, Outcome, ThreadState, step};
    use serde_json::json;
    fn classify(frame: &V, thread: &str, verified: bool) -> Option<Event> {
        metadata_event(frame, thread, Some("turn-1"), verified)
    }

    #[test]
    fn same_owner_routing_notice_does_not_rotate_thread() {
        let frame = json!({"method":"account/updated","params":{"authMode":"chatgpt","planType":"plus","reason":"workspaceRoutingReady"}});
        assert_eq!(classify(&frame,"thread-1",true), Some(Event::SafeNotice));
        assert_eq!(step(ThreadState::Live,classify(&frame,"thread-1",true).unwrap()).1,Outcome::Keep);
        assert_eq!(classify(&frame,"thread-1",false),Some(Event::Unverified));
        let mut wrong = frame.clone(); wrong["params"]["reason"] = json!("unknown");
        assert_eq!(classify(&wrong,"thread-1",true),Some(Event::Unverified));
        let mut foreign = frame.clone(); foreign["params"]["threadId"] = json!("other-thread");
        assert_eq!(classify(&foreign,"thread-1",true),Some(Event::Unverified));
        let mut request = frame; request["id"] = json!(8);
        assert_eq!(classify(&request,"thread-1",true),Some(Event::Reject));
    }

    #[test]
    fn opaque_moderation_never_grants_retention_or_execution() {
        for tid in ["thread-1","another-thread"] {
            for metadata in [json!(null), json!({"blocked":false}),json!({"blocked":true})] {
                let frame = json!({"method":"turn/moderationMetadata","params":{"threadId":tid,"turnId":"turn-1","metadata":metadata}});
                assert_eq!(classify(&frame,"thread-1",true),Some(Event::Reject));
            }
        }
        assert_eq!(classify(&json!({"method":"future/notification"}),"thread-1",true),None);
    }

    #[test]
    fn only_recorded_notices_in_a_verified_active_turn_are_informational() {
        let runs: Vec<Vec<V>> = serde_json::from_str(include_str!("codex_live_0179.json")).unwrap();
        let mut frame = runs[0].iter().find(|f| f["method"] == "turn/moderationMetadata").unwrap().clone();
        frame["params"]["threadId"] = json!("thread-1");
        frame["params"]["turnId"] = json!("turn-1");
        assert_eq!(classify(&frame, "thread-1", true), Some(Event::SafeNotice));
        assert_eq!(classify(&frame, "thread-1", false), Some(Event::Reject));
        for turn in [None, Some(""), Some("previous")] {
            assert_eq!(metadata_event(&frame, "thread-1", turn, true), Some(Event::Reject));
        }
        let root = "/params/metadata/prompt/omnimod/outputs/0";
        let flags = format!("{root}/results/0/category_flags");
        for name in frame.pointer(&flags).unwrap().as_object().unwrap().keys() {
            for value in [json!(true), json!(0), json!("false"), V::Null] {
                let mut bad = frame.clone();
                bad.pointer_mut(&flags).unwrap()[name] = value;
                assert_eq!(classify(&bad, "thread-1", true), Some(Event::Reject), "{name}");
            }
        }
        for path in ["", "/params", "/params/metadata", "/params/metadata/prompt",
                     "/params/metadata/prompt/omnimod", root, &format!("{root}/results/0"), &flags] {
            let mut bad = frame.clone();
            bad.pointer_mut(path).unwrap()["unexpected"] = json!(false);
            assert_eq!(classify(&bad, "thread-1", true), Some(Event::Reject), "{path}");
        }
        for path in ["/params/metadata/prompt/omnimod/outputs", &format!("{root}/results")] {
            let mut bad = frame.clone();
            let list = bad.pointer_mut(path).unwrap().as_array_mut().unwrap();
            list.push(list[0].clone());
            assert_eq!(classify(&bad, "thread-1", true), Some(Event::Reject));
            bad.pointer_mut(path).unwrap().as_array_mut().unwrap().clear();
            assert_eq!(classify(&bad, "thread-1", true), Some(Event::Reject));
        }
        for value in [json!(true),json!(0),json!("false"),V::Null] {
            let mut bad = frame.clone();
            bad.pointer_mut(root).unwrap()["is_blocked"] = value;
            assert_eq!(classify(&bad, "thread-1", true), Some(Event::Reject));
        }
        frame.pointer_mut(&flags).unwrap().as_object_mut().unwrap().shift_remove("REFUSED");
        assert_eq!(classify(&frame, "thread-1", true), Some(Event::Reject));
        frame["params"]["metadata"]["prompt"] = json!({});
        assert_eq!(classify(&frame, "thread-1", true), Some(Event::SafeNotice));
        frame["id"] = json!(9);
        assert_eq!(classify(&frame, "thread-1", true), Some(Event::Reject));
    }
}
