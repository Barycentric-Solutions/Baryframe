//! App.warm and App.keep: the Claude Code prompt caches read again past an hour, and what ends that (test_claude.py,
//! test_wiring.py). A child of app_more, for its window and its fixtures.
use super::*;
use crate::claude_native::ported_claude_session::warm;
use crate::claude_native::KEEP;

/// The open chat, another chat of the project and a chat of another project, each with a cache kept since now.
fn kept(a: &mut App, reads: Option<u64>, extra: bool) -> [PathBuf; 3] {
    let folder = a.folder.clone().unwrap();
    let elsewhere = folder.parent().unwrap().join("b0b0b0b0b0");
    fs::create_dir_all(&elsewhere).unwrap();
    let chats = [a.chat.clone(), folder.join("feedfacefeedfacefe.jsonl"), elsewhere.join("cafecafecafecafeca.jsonl")];
    let now = Instant::now();
    a.warm.clear();
    for chat in &chats {
        if !chat.exists() { fs::write(chat, "").unwrap() }
        a.warm.insert(chat.clone(), Kept { request: Arc::new(warm(reads, extra)), since: now, last: now, count: 0, read: 0 });
    }
    chats
}
fn left(a: &App, chats: &[PathBuf; 3]) -> [bool; 3] { std::array::from_fn(|i| a.warm.contains_key(&chats[i])) }
fn past_an_hour(a: &mut App) { assert!(a.command("/set claude_cache 120").contains("claude_cache = 120")) }
/// Waits for the refresh under way and takes in what it found.
fn refreshed(a: &mut App) {
    let till = Instant::now() + Duration::from_secs(20);
    while a.keeping.is_some() && Instant::now() < till { thread::sleep(Duration::from_millis(5)); a.poll(); }
    assert!(a.keeping.is_none(), "the refresh did not end");
}

/// test_claude.py::test_window_keeps_cache_past_an_hour, without the client. App.keep is given the time, so no test waits.
#[test]
fn test_window_keeps_cache_past_an_hour() {
    let (mut a, _tmp) = desk();
    past_an_hour(&mut a);
    let chats = kept(&mut a, Some(71), false);
    a.warm.retain(|chat, _| *chat == chats[0]);
    let began = a.warm[&chats[0]].since;
    // Nothing is sent until the cache is close to lapsing.
    a.keep_at = began;
    a.keep(began + KEEP - Duration::from_secs(1));
    assert!(a.keeping.is_none());
    // Nor while a turn runs in the chat, which reads the cache itself.
    let due = began + KEEP;
    (a.keep_at, a.busy) = (began, true);
    a.keep(due);
    assert!(a.keeping.is_none());
    (a.keep_at, a.busy) = (began, false);
    a.keep(due);
    assert!(a.keeping.is_some());
    refreshed(&mut a);
    let entry = &a.warm[&chats[0]];
    // The cache clock runs from when the request started.
    assert_eq!((entry.count, entry.read, entry.last, entry.since), (1, 71, due, began));
    let said = a.command("/claude session");
    assert!(said.contains("This chat's cache is being kept for another 119 minutes. 1 refreshes so far read 71 tokens from the cache."), "{said}");
    assert_eq!(a.session().lock().unwrap().tokens, 0, "the chat's own counters are untouched");
    // It is read again fifty minutes after that, and let go when the time in Settings is up.
    a.keep_at = began;
    a.keep(due + KEEP);
    refreshed(&mut a);
    assert_eq!((a.warm[&chats[0]].count, a.warm[&chats[0]].read), (2, 142));
    a.keep_at = began;
    a.keep(began + Duration::from_secs(120 * 60));
    assert!(a.warm.is_empty() && a.keeping.is_none());
    // An hour or less needs no refreshing: lowering the time ends it, and a finished turn starts none.
    kept(&mut a, Some(71), false);
    assert!(a.command("/set claude_cache 60").contains("claude_cache = 60"));
    assert!(a.warm.is_empty());
    let chat = a.chat.clone();
    a.teller(None)(Msg::Warm(chat, Arc::new(warm(Some(71), false))));
    a.poll();
    assert!(a.warm.is_empty());
}

/// app.py keep() and poll(): a sign-in, a limit, a lapsed cache or a reply that had to be stripped is not tried again.
#[test]
fn a_refresh_that_reads_nothing_is_the_last() {
    let (mut a, _tmp) = desk();
    past_an_hour(&mut a);
    for (reads, extra) in [(None, false), (Some(0), false), (Some(71), true)] {
        let chats = kept(&mut a, reads, extra);
        a.warm.retain(|chat, _| *chat == chats[0]);
        let began = a.warm[&chats[0]].since;
        a.keep_at = began;
        a.keep(began + KEEP);
        refreshed(&mut a);
        assert!(a.warm.is_empty(), "{reads:?} {extra}");
    }
}

/// test_wiring.py::test_evidence_add_appends_notice_and_keeps_native_conversation and
/// test_evidence_remove_and_permission_change_trigger_safe_reset, the caches: a new set is appended to the chat, so they all
/// stay. A removed set or a changed permission is another prompt for every chat of the project.
#[cfg(unix)]
#[test]
fn evidence_and_permission_changes_end_only_the_caches_they_spoil() {
    let (mut a, tmp) = desk();
    past_an_hour(&mut a);
    let chats = kept(&mut a, Some(71), false);
    add_logs(&mut a, &tmp);
    assert_eq!(evidence::names(a.folder.as_ref().unwrap()).unwrap(), ["logs"], "{}", seen().written);
    assert_eq!(left(&a, &chats), [true, true, true]);
    a.evidence_update("logs".into(), None);
    settle(&mut a);
    assert!(seen().written.contains("Removed evidence set logs."), "{}", seen().written);
    assert_eq!(left(&a, &chats), [false, false, true]);
    let chats = kept(&mut a, Some(71), false);
    assert!(a.command("/set vm_ram 512").contains("vm_ram = 512"));
    assert_eq!(left(&a, &chats), [true, true, true], "memory is not a permission");
    assert!(a.command("/set vm_egress web").contains("vm_egress = web"));
    assert_eq!(left(&a, &chats), [false, false, true]);
    settle(&mut a);
}

/// app.py: a removal that fails keeps the caches too. The set can still be used.
#[cfg(unix)]
#[test]
fn a_failed_removal_ends_no_cache() {
    use std::os::unix::fs::PermissionsExt;
    let (mut a, _tmp) = desk();
    past_an_hour(&mut a);
    let folder = a.folder.clone().unwrap();
    write_set(&folder, "logs");
    let chats = kept(&mut a, Some(71), false);
    fs::set_permissions(folder.join("evidence"), fs::Permissions::from_mode(0o500)).unwrap();
    a.evidence_update("logs".into(), None);
    settle(&mut a);
    fs::set_permissions(folder.join("evidence"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(seen().written.contains("was not fully removed."), "{}", seen().written);
    assert_eq!(left(&a, &chats), [true, true, true]);
}

/// app.py: a handoff the owner writes, or a turn or handoff that starts, replaces that chat's conversation and no other.
#[test]
fn an_owners_handoff_ends_that_chats_cache() {
    let (mut a, _tmp) = desk();
    past_an_hour(&mut a);
    let chats = kept(&mut a, Some(71), false);
    let stop = Stop::new();
    a.keeping = Some((chats[0].clone(), stop.clone()));
    assert!(!a.memory_save("  "), "nothing to save");
    assert_eq!((left(&a, &chats), stop.is_set()), ([true, true, true], false));
    assert!(a.memory_save("The build is green. Next: ship it."));
    assert_eq!((left(&a, &chats), stop.is_set()), ([false, true, true], true));
    assert_eq!(a.session().lock().unwrap().memory, "The build is green. Next: ship it.");
}
