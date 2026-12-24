//! model_discovery.py: background model lists, only for connections that are already configured. Metadata requests only:
//! no prompt, no project content, no change of the selected model, and no route the owner has not set up.
//! A route is what a list depends on. Only file metadata identifies the credential here.
use crate::{catalog, claude_native, codex_native, features::present, profile::{self, Seal}, provider, store, Stop, V};
use serde_json::{json, Map};
use std::{collections::HashSet, path::{Path, PathBuf}, time::Duration};
#[cfg(any(not(windows),test))]
use std::time::UNIX_EPOCH;

pub const FRESH: Duration = Duration::from_secs(900);
const RETRY: u64 = 180;
/// Marks a row in the last successful automatic list.
pub const LISTED: &str = "auto_listed";
const SCOPE: &str = "model_discovery_scope";
// The Python catalog removes LISTED from an omitted selection. Keep its origin
// separately so its old capabilities cannot become a hand-entered model on restart.
const RETAINED: &str = "model_discovery_retained";
// A row that no list of the connection's present account holds, kept only because it is the model in use: the ID that
// outlived a change of account, a default that the list does not have, or a selection that /codex left out. The Python
// catalog has no record of this kind: where it keeps such a row at all, the row is unmarked and stays, with what the old
// account said of it. Here the row takes no place of its own in a list that offers it again, and it goes with the first
// list that arrives once another model is in use.
const HELD: &str = "model_discovery_held";
// Connect & list writes ordinary Python catalog rows. A hand-typed ID can have
// exactly the same {"api": ...} as a returned row on a saved connection.
// Save the origin alongside the catalog, atomically, without changing either row.
const EXPLICIT: &str = "model_discovery_explicit";
pub type Rows = Map<String, V>;

/// Wait after the nth failure in a row on one route: 3 minutes, doubling, never longer than a good list is kept.
pub fn retry(failures: u32) -> Duration {
    Duration::from_secs(RETRY.saturating_mul(1u64 << failures.saturating_sub(1).min(8))).min(FRESH)
}

/// Modification time, size, volume and file ID. Atomic replacement can preserve both time and size.
pub(crate) type Stamp = (u64, u64, u64, u64);
/// What a list depends on: the endpoint or program, the account's credential stamp and, for Bedrock, profile and region.
#[derive(Clone, Debug, PartialEq)]
pub struct Route { base: String, format: String, profile: String, region: String, auth: String, stamps: Vec<Option<Stamp>> }
impl Route {
    fn new(base: &str, stamps: Vec<Option<Stamp>>) -> Self {
        Route { base: base.into(), format: String::new(), profile: String::new(), region: String::new(), auth: String::new(), stamps }
    }
    pub fn signature(&self) -> String {
        crate::guest::sha256_hex(crate::dumps(&json!([self.base, self.format, self.profile, self.region, self.auth, self.stamps])).as_bytes())
    }
}
#[cfg(windows)]
fn stamp(path: &Path) -> Option<Stamp> {
    let m = crate::windows::file_info(path).ok()?;
    let pair = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
    Some((pair(m.ftLastWriteTime.dwHighDateTime, m.ftLastWriteTime.dwLowDateTime),
          pair(m.nFileSizeHigh, m.nFileSizeLow), u64::from(m.dwVolumeSerialNumber),
          pair(m.nFileIndexHigh, m.nFileIndexLow)))
}
#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    let at = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((u64::try_from(at.as_nanos()).ok()?, m.len(), m.dev(), m.ino()))
}
fn keystamp(data: &Path, name: &str) -> Option<Stamp> { profile::keyfile(data, name).ok().and_then(|p| stamp(&p)) }
/// The two files an AWS profile is read from. The credentials kept for a profile are good for these and no others.
pub(crate) fn aws_stamps() -> Vec<Option<Stamp>> {
    vec![stamp(&crate::aws::file("config", "AWS_CONFIG_FILE")), stamp(&crate::aws::file("credentials", "AWS_SHARED_CREDENTIALS_FILE"))]
}

/// Identity of the request made from the fields in Models & keys. The old file
/// still has to be the same one when the reply arrives, even for a newly typed key.
pub fn request_route(data: &Path, p: &catalog::Params) -> Route {
    let stamps = if p.name == "Bedrock" && p.auth == "profile" { aws_stamps() }
        else { vec![keystamp(data, &p.name)] };
    Route { base:p.base.clone(), format:p.format.clone(), profile:p.profile.clone(),
            region:p.region.clone(), auth:p.auth.clone(), stamps }
}

fn subscription(exe: PathBuf, account: &str) -> Route {
    Route::new(&exe.to_string_lossy(), vec![stamp(&exe), stamp(&crate::aws::home().join(account))])
}
pub fn codex_route(cfg: &V) -> Option<Route> {
    Some(subscription(codex_native::executable(cfg).ok()?, ".codex/auth.json"))
}

/// Every configured connection. `subscriptions` is false in a fixture build, which must not reach a real sign-in.
pub fn routes(cfg: &V, data: &Path, subscriptions: bool) -> Vec<(String, Route)> {
    let mut out = vec![];
    if subscriptions {
        if present("claude_cli") {
            if let Ok(exe) = claude_native::executable(cfg) {
                out.push(("Claude Code".to_string(), subscription(exe, ".claude/.credentials.json")));
            }
        }
        if present("codex_cli") {
            if let Some(route) = codex_route(cfg) { out.push(("Codex".to_string(), route)); }
        }
    }
    for (name, _) in provider::names() {
        if name == "Bedrock" {
            let auth = provider::bedrock_auth(cfg);
            let region = cfg["region"].as_str().unwrap_or("");
            let stamps = if auth == "profile" {
                let files = aws_stamps();
                if region.is_empty() && files.iter().all(Option::is_none) { continue }
                files
            } else {
                let key = keystamp(data, name);
                if key.is_none() { continue }
                vec![key]
            };
            out.push((name.to_string(), Route { profile: cfg["profile"].as_str().unwrap_or("default").into(), region: region.into(), auth: auth.into(), ..Route::new("", stamps) }));
            continue;
        }
        let base = provider::base_of(cfg, name);
        let key = keystamp(data, name);
        if key.is_some() || (name == "Custom" && !base.is_empty()) { out.push((name.to_string(), Route::new(&base, vec![key]))); }
    }
    if present("provider_store") && present("alternate") {
        for (cname, entry) in store::list_connections(cfg) {
            let Ok(id) = store::provider_id(&cname) else { continue };
            let key = keystamp(data, &id);
            out.push((id, Route { format: crate::s(&entry["format"]).into(), ..Route::new(crate::s(&entry["base_url"]), vec![key]) }));
        }
    }
    out
}

/// One connection's list. The key is read here, on the worker thread, and only for the address it was saved with.
pub fn discover(net: &catalog::Net, cfg: &V, data: &Path, seal: &dyn Seal, name: &str, route: &Route, stop: &Stop) -> Result<Rows, String> {
    if name == "Claude Code" { return claude_native::models(cfg, stop).map_err(|e| e.msg()) }
    if name == "Codex" { return codex_native::models(cfg, stop.clone()).map_err(|e| e.msg()) }
    // A Bedrock profile signs with the AWS files. A Bedrock key saved beside it is not read for it.
    let key = if name == "Bedrock" && route.auth == "profile" { String::new() } else { profile::credential(data, seal, name, &route.base)? };
    if name == "Bedrock" && route.auth == "api_key" && key.is_empty() { return Err("No Bedrock API key is saved.".into()) }
    catalog::discover(net, &catalog::Params { name: name.into(), key, base: route.base.clone(), profile: route.profile.clone(),
        region: route.region.clone(), format: route.format.clone(), auth: route.auth.clone() })
}

fn table<'a>(cfg: &'a mut V, key: &str) -> &'a mut Rows {
    if !cfg[key].is_object() { cfg[key] = json!({}) }
    cfg[key].as_object_mut().expect("an object")
}
fn listed(info: &V) -> bool { info[LISTED] == true }
fn unmarked(info: &V) -> V {
    let mut info = info.clone();
    if let Some(o) = info.as_object_mut() { o.shift_remove(LISTED); }
    info
}

fn remove(cfg: &mut V, key: &str, name: &str) {
    if let Some(map) = cfg.get_mut(key).and_then(V::as_object_mut) {
        map.shift_remove(name);
        if map.is_empty() { cfg.as_object_mut().unwrap().shift_remove(key); }
    }
}
fn clear_retained(cfg: &mut V, name: &str) { remove(cfg, RETAINED, name); }
/// Whether a list of this connection had the model. An ID typed in, or one that is only held, has no record of that.
pub fn offered(cfg: &V, name: &str, mid: &str) -> bool {
    let row = &cfg["catalog"][name][mid];
    listed(row) || explicit_ids(cfg, name).contains(mid) || row.as_object().is_some_and(|o| o.keys().any(|k| k != "api"))
}
/// The model of this connection that is only held, if there is one.
pub fn held<'a>(cfg: &'a V, name: &str) -> Option<&'a str> { cfg[HELD][name].as_str() }
fn hold(cfg: &mut V, name: &str, mid: Option<&str>) {
    match mid { Some(mid) => { table(cfg, HELD).insert(name.into(), json!(mid)); } None => remove(cfg, HELD, name) }
}
/// The owner used the held model in Models & keys. It is theirs from then on, like an ID typed in: a list that does not
/// have it leaves it alone, and once a list has it, it is a row of that list like any other.
pub fn release(cfg: &mut V, name: &str) { hold(cfg, name, None) }
/// A saved connection saved again under another spelling of its name is the same connection, and what is known of its rows
/// goes along with the name. Where its address, format or key changed as well, the usual rules then apply under the new name.
pub fn respell(cfg: &mut V, old: &str, new: &str) {
    for key in [SCOPE, EXPLICIT, RETAINED, HELD] {
        let Some(map) = cfg.get_mut(key).and_then(V::as_object_mut) else { continue };
        if let Some(record) = map.shift_remove(old) { map.insert(new.into(), record); }
    }
}
/// A manual save or deletion replaces the catalog, not the last automatic
/// refresh. As in Python, the next discovery pass validates that older scope.
pub fn clear_origin(cfg: &mut V, name: &str) {
    for key in [EXPLICIT, RETAINED, HELD] {
        if let Some(map) = cfg.get_mut(key).and_then(V::as_object_mut) {
            // A saved connection can be re-spelled without changing its key file.
            map.retain(|old,_| old != name && !(store::is_saved(name) && old.eq_ignore_ascii_case(name)));
            if map.is_empty() { cfg.as_object_mut().unwrap().shift_remove(key); }
        }
    }
}
/// Called after the credential has been sealed, so the stamp is the one that
/// will be seen on reopen. Null means there is no automatic route (public Zen).
pub fn bind_explicit(cfg: &mut V, data: &Path, name: &str) {
    clear_origin(cfg, name);
    let Some(rows) = cfg["catalog"][name].as_object().filter(|rows| !rows.is_empty()) else { return };
    let mut ids: Vec<_> = rows.keys().cloned().collect();
    ids.sort();
    let route = routes(cfg, data, false).into_iter().find(|(n,_)| n == name).map(|(_,r)| r.signature());
    table(cfg, EXPLICIT).insert(name.into(), json!({"route":route,"ids":ids}));
}
fn explicit_ids<'a>(cfg: &'a V, name: &str) -> HashSet<&'a str> {
    cfg[EXPLICIT][name]["ids"].as_array().into_iter().flatten().filter_map(V::as_str).collect()
}
fn forget(cfg: &mut V, name: &str, keep: Option<&str>) {
    let mut holding = None;
    if let Some(rows) = cfg["catalog"][name].as_object() {
        let (retained, before) = (cfg[RETAINED][name].as_str(), held(cfg, name));
        let explicit = explicit_ids(cfg, name);
        // Neither subscription offers manual ID entry. A list from /codex is
        // account-specific even though it lacks the automatic refresh marker.
        let native = matches!(name, "Codex" | "Claude Code");
        let kept: Rows = rows.iter().filter_map(|(mid, info)| {
            if !info.is_object() { return None }
            // Older builds could lose a listing marker. A typed ID stores no
            // advertised capabilities; saved connections also store their format.
            let reported = info.as_object().is_some_and(|o| o.keys().any(|k| k != "api" || !store::is_saved(name)));
            let own = Some(mid.as_str());
            let scoped = native || listed(info) || reported || explicit.contains(mid.as_str()) || own == retained || own == before;
            if !scoped { return Some((mid.clone(), info.clone())) }
            if own != keep { return None }
            // Only the ID of the model in use goes on, and it is written down that no list of the new route has it.
            holding = Some(mid.clone());
            Some((mid.clone(), json!({})))
        }).collect();
        table(cfg, "catalog").insert(name.into(), V::Object(kept));
    }
    // This could be an obsolete spelling. Only expire the exact entry;
    // a newly saved spelling can already have an independent list.
    for key in [EXPLICIT, RETAINED, SCOPE] { remove(cfg, key, name); }
    hold(cfg, name, holding.as_deref());
}

/// Invalidate only this connection before merging a new list, even when its
/// credentials changed during a turn and the earlier cleanup had to wait.
pub fn expire(cfg: &mut V, name: &str, current: Option<&Route>, selected: Option<&str>) -> bool {
    let changed = if let Some(record) = cfg[EXPLICIT].get(name) {
        record.get("route") != Some(&json!(current.map(Route::signature)))
    } else if let Some(saved) = cfg[SCOPE].get(name) {
        !current.is_some_and(|route| *saved == route.signature())
    } else { false };
    if !changed { return false }
    forget(cfg, name, selected);
    true
}

/// Never show one account's or endpoint's rows on a different route. Of the selected model the ID stays, held and without
/// what the old route said of it: a new sign-in does not change what the owner chose.
pub fn forget_mismatched(cfg: &mut V, current: &[(String, Route)], selected: Option<&(String, String)>) -> bool {
    let names: HashSet<_> = [SCOPE, EXPLICIT].into_iter().filter_map(|k| cfg[k].as_object())
        .flat_map(|m| m.keys().cloned()).collect();
    let mut changed = false;
    for name in names {
        let keep = selected.filter(|s| s.0 == name).map(|s| s.1.as_str());
        let now = current.iter().find(|(n,_)| *n == name).map(|(_,r)| r);
        if expire(cfg, &name, now, keep) {
            changed = true;
        } else if cfg[EXPLICIT].get(&name).is_some() && cfg[SCOPE].get(&name)
            .is_some_and(|saved| !now.is_some_and(|route| *saved == route.signature())) {
            // A new explicit list is valid, but the previous automatic list
            // was made on another route. Retire just that historical scope.
            remove(cfg, SCOPE, &name);
            changed = true;
        }
    }
    changed
}

/// Put a list that arrived into the settings. False leaves them untouched: no rows, or the route changed meanwhile.
/// Typed IDs stay. A provider row omitted by the new list stays only while selected. A row that was only held comes with
/// the reply if the list offers it, stays held while it is the model in use, and goes otherwise.
pub fn accept(cfg: &mut V, name: &str, route: &Route, current: Option<&Route>, rows: &Rows, selected: Option<&str>) -> bool {
    let good: Vec<(&String, &Rows)> = rows.iter().filter(|(mid, _)| catalog::model_ok(mid)).filter_map(|(mid, info)| Some((mid, info.as_object()?))).collect();
    if current != Some(route) || good.is_empty() { return false }
    expire(cfg, name, current, selected);
    let existing = cfg["catalog"][name].as_object().cloned().unwrap_or_default();
    let previous = cfg[RETAINED][name].as_str();
    let before = held(cfg, name).map(String::from);
    let explicit = explicit_ids(cfg, name);
    let offered: HashSet<&str> = good.iter().map(|(mid, _)| mid.as_str()).collect();
    let (mut retained, mut holding) = (None, None);
    let mut kept = Rows::new();
    for (mid, info) in &existing {
        if !info.is_object() { continue }
        let chosen = selected == Some(mid.as_str());
        let again = offered.contains(mid.as_str());
        if before.as_deref() == Some(mid.as_str()) {
            // Python has no row for a model that is only held. One that this list offers comes with the reply, in the
            // reply's order, and one that is no longer the model in use goes.
            if again || !chosen { continue }
            holding = Some(mid.as_str());
        } else if listed(info) {
            // As in Python, a marked row leaves its place and comes back in the reply's order. Only the selected one stays.
            if !chosen { continue }
            if !again { retained = Some(mid); }
        } else if explicit.contains(mid.as_str()) || previous == Some(mid.as_str()) {
            // An unmarked row keeps its place in Python and is updated there. One that came from this provider's
            // own list and is no longer offered goes, unless it is the selected model.
            if !again {
                if !chosen { continue }
                retained = Some(mid);
            }
        }
        kept.insert(mid.clone(), unmarked(info));
    }
    remove(cfg, EXPLICIT, name);
    if let Some(mid) = retained { table(cfg, RETAINED).insert(name.into(), json!(mid)); }
    else { clear_retained(cfg, name); }
    // A selected default that no list holds stays selectable, held for as long as it is the model in use. One that this
    // list offers takes its place in the reply, as in Python.
    if let Some(mid) = selected.filter(|mid| catalog::model_ok(mid)) {
        if !kept.contains_key(mid) && !offered.contains(mid) { kept.insert(mid.into(), json!({})); holding = Some(mid); }
    }
    hold(cfg, name, holding);
    for (mid, info) in good {
        let mut entry = info.clone();
        entry.insert(LISTED.into(), json!(true));
        // Codex lists no context size. The one a thread reported stays with its model. A row that was only held has none of this account's.
        if name == "Codex" && before.as_deref() != Some(mid.as_str()) {
            if let Some(size) = existing.get(mid).and_then(|old| old.get("context")) { entry.insert("context".into(), size.clone()); }
        }
        kept.insert(mid.clone(), V::Object(entry));
    }
    table(cfg, "catalog").insert(name.into(), V::Object(kept));
    table(cfg, SCOPE).insert(name.into(), json!(route.signature()));
    true
}

/// Bind an owner-requested Codex listing to the same identity used by automatic
/// discovery. Manual listings keep their original, unmarked catalog format.
pub fn manual_codex(cfg: &mut V, route: Option<&Route>, rows: Rows, selected: Option<&str>) {
    if rows.is_empty() { return }
    expire(cfg, "Codex", route, selected);
    let old = &cfg["catalog"]["Codex"];
    let before = held(cfg, "Codex");
    let mut found = rows;
    for (mid, item) in &mut found {
        // A row that was only held has no size of this account's to pass on.
        if before == Some(mid.as_str()) { continue }
        if let (Some(size), Some(o)) = (old[mid].get("context").filter(|v| crate::truthy(v)), item.as_object_mut()) {
            o.insert("context".into(),size.clone());
        }
    }
    // The model in use stays selectable when this list leaves it out, and is held from then on: Python's catalog would lose it.
    let holding = selected.filter(|mid| catalog::model_ok(mid) && !found.contains_key(*mid)).map(String::from);
    if let Some(mid) = &holding {
        found.insert(mid.clone(), old.get(mid).filter(|row| row.is_object()).map(unmarked).unwrap_or_else(|| json!({})));
    }
    clear_retained(cfg, "Codex");
    hold(cfg, "Codex", holding.as_deref());
    table(cfg, "catalog").insert("Codex".into(), V::Object(found));
    if let Some(r) = route { table(cfg, SCOPE).insert("Codex".into(), json!(r.signature())); }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(base: &str) -> Route { Route::new(base, vec![Some((1, 2, 3, 4))]) }
    fn rows(v: V) -> Rows { v.as_object().unwrap().clone() }
    /// The rows of a connection in the order the model menu and Models & keys show them.
    fn order(cfg: &V, name: &str) -> Vec<String> { cfg["catalog"][name].as_object().unwrap().keys().cloned().collect() }
    fn pick(name: &str, mid: &str) -> (String, String) { (name.to_string(), mid.to_string()) }

    /// test_model_discovery.py::test_no_results_keep_last_success_and_do_not_change_selection
    #[test]
    fn an_empty_answer_keeps_the_last_list_and_the_selection() {
        let r = at("endpoint");
        let mut cfg = json!({"selected":"old (ChatGPT)","catalog":{"Codex":{"old":{"context":230000}}}});
        let before = cfg.clone();
        assert!(!accept(&mut cfg, "Codex", &r, Some(&r), &Rows::new(), Some("old")));
        assert!(!accept(&mut cfg, "Codex", &r, Some(&r), &rows(json!({"bad id":{},"text":"x"})), Some("old")));
        assert_eq!(cfg, before);
        assert!(accept(&mut cfg, "Codex", &r, Some(&r), &rows(json!({"new":{"efforts":["high"]},"old":{}})), Some("old")));
        assert_eq!(cfg["selected"], "old (ChatGPT)");
        assert_eq!(cfg["catalog"]["Codex"], json!({"old":{"auto_listed":true,"context":230000},"new":{"efforts":["high"],"auto_listed":true}}));
        // A model the provider stopped listing goes, unless it is the selected one or was typed in.
        cfg["catalog"]["Codex"]["typed"] = json!({});
        assert!(accept(&mut cfg, "Codex", &r, Some(&r), &rows(json!({"next":{}})), Some("old")));
        assert_eq!(cfg["catalog"]["Codex"], json!({"old":{"context":230000},"typed":{},"next":{"auto_listed":true}}));
        assert_eq!((cfg[RETAINED]["Codex"].as_str(), held(&cfg, "Codex")), (Some("old"), None));
        // A default model that was never in a list stays selectable once a list exists. It is only held.
        let mut cfg = json!({});
        assert!(accept(&mut cfg, "Bedrock", &r, Some(&r), &rows(json!({"listed":{}})), Some("chosen")));
        assert_eq!(cfg["catalog"]["Bedrock"], json!({"chosen":{},"listed":{"auto_listed":true}}));
        assert_eq!((held(&cfg, "Bedrock"), cfg.get(RETAINED)), (Some("chosen"), None));
    }
    /// test_model_discovery.py::test_stale_response_cannot_replace_another_connections_list
    #[test]
    fn a_list_belongs_to_one_connection_account_and_region() {
        let (a, b, c) = (at("A"), at("B"), at("C"));
        let id = "Saved:Primary";
        let mut cfg = json!({});
        assert!(!accept(&mut cfg, id, &a, Some(&b), &rows(json!({"a":{}})), None));
        assert!(!accept(&mut cfg, id, &a, None, &rows(json!({"a":{}})), None));
        assert_eq!(cfg, json!({}));
        assert!(accept(&mut cfg, id, &b, Some(&b), &rows(json!({"b":{},"mine":{}})), None));
        assert!(!forget_mismatched(&mut cfg, &[(id.into(), b.clone())], None));
        let mut other = cfg.clone();
        assert!(forget_mismatched(&mut cfg, &[(id.into(), c)], None));
        assert_eq!(cfg["catalog"][id], json!({}));
        assert!(cfg.get(HELD).is_none());
        assert!(forget_mismatched(&mut other, &[], Some(&(id.to_string(), "mine".to_string()))));
        assert_eq!(other["catalog"][id], json!({"mine":{}}));
        assert_eq!(held(&other, id), Some("mine"));
        // Another key, region or profile is another route.
        let mut key = b.clone(); key.stamps = vec![Some((9, 2, 3, 4))];
        let mut region = b.clone(); region.region = "us-west-2".into();
        let mut profile = b.clone(); profile.profile = "team".into();
        for x in [key, region, profile] { assert_ne!(x.signature(), b.signature()); }
    }
    #[test]
    fn failures_back_off_no_further_than_a_fresh_list() {
        assert_eq!([1, 2, 3, 4, 40].map(|n| retry(n).as_secs()), [180, 360, 720, 900, 900]);
    }
    #[test]
    fn parity_replaced_key_same_length_and_timestamp_is_a_new_route() {
        let dir = std::env::temp_dir().join(format!("bf-stamp-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let key = dir.join("key");
        let replacement = dir.join("replacement");
        let when = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for file in [&key, &replacement] {
            std::fs::write(file, b"fixture").unwrap();
            std::fs::File::options().write(true).open(file).unwrap().set_modified(when).unwrap();
        }
        let original = stamp(&key).unwrap();
        std::fs::rename(&replacement, &key).unwrap();
        let changed = stamp(&key).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_ne!(original, changed);
    }
    #[test]
    fn parity_selected_id_survives_account_change_without_old_capabilities() {
        let mut cfg = json!({});
        let route = at("A");
        let old = rows(json!({"chosen":{"context":12345,"efforts":["max"]},"other":{}}));
        assert!(accept(&mut cfg,"Codex",&route,Some(&route),&old,Some("chosen")));
        assert!(forget_mismatched(&mut cfg,&[("Codex".into(),at("B"))],Some(&("Codex".into(),"chosen".into()))));
        assert_eq!(cfg["catalog"]["Codex"],json!({"chosen":{}}));
        assert_eq!(held(&cfg,"Codex"),Some("chosen"));
        assert!(cfg.get(SCOPE).is_none() && cfg.get(RETAINED).is_none());
    }
    /// model_discovery.py forget_mismatched drops every marked row, the selected one too, and accept then appends the reply in
    /// its order. The ID kept here for the model in use holds no place of its own in the new route's list.
    #[test]
    fn parity_kept_selection_takes_its_place_in_the_list_of_the_new_route() {
        let (a, b) = (at("A"), at("B"));
        let name = "Custom";
        let mut cfg = json!({"catalog":{"Custom":{"typed":{}}}});
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"a":{"context":8000},"b":{"context":9000}})),Some("b")));
        assert_eq!(order(&cfg,name),["typed","a","b"]);
        assert!(forget_mismatched(&mut cfg,&[(name.into(),b.clone())],Some(&pick(name,"b"))));
        assert_eq!(order(&cfg,name),["typed","b"]);
        assert_eq!((cfg["catalog"][name]["b"].clone(),held(&cfg,name)),(json!({}),Some("b")));
        assert!(cfg.get(SCOPE).is_none() && cfg.get(RETAINED).is_none());
        let forgotten = cfg.clone();
        // Python: [typed] after the change, then [typed, a, b, c].
        assert!(accept(&mut cfg,name,&b,Some(&b),&rows(json!({"a":{},"b":{},"c":{}})),Some("b")));
        assert_eq!(order(&cfg,name),["typed","a","b","c"]);
        assert_eq!(cfg["catalog"][name]["b"],json!({"auto_listed":true}));
        assert!(cfg.get(HELD).is_none() && cfg.get(RETAINED).is_none());
        // A list of the new route that does not offer it leaves it where it is, still only held, while it is the model in use.
        let mut cfg = forgotten;
        for _ in 0..2 {
            assert!(accept(&mut cfg,name,&b,Some(&b),&rows(json!({"c":{},"a":{}})),Some("b")));
            assert_eq!(order(&cfg,name),["typed","b","c","a"]);
            assert_eq!((cfg["catalog"][name]["b"].clone(),held(&cfg,name)),(json!({}),Some("b")));
            assert!(cfg.get(RETAINED).is_none());
        }
        // It is still the model in use at the next change of route: the ID goes on, held as before.
        let mut again = cfg.clone();
        assert!(forget_mismatched(&mut again,&[(name.into(),a.clone())],Some(&pick(name,"b"))));
        assert_eq!((again["catalog"][name].clone(),held(&again,name)),(json!({"typed":{},"b":{}}),Some("b")));
        let mut gone = cfg.clone();
        assert!(forget_mismatched(&mut gone,&[(name.into(),a)],Some(&pick(name,"typed"))));
        assert_eq!((gone["catalog"][name].clone(),gone.get(HELD)),(json!({"typed":{}}),None));
        // Python never had the row. Once another model is used, the next list takes it away.
        assert!(accept(&mut cfg,name,&b,Some(&b),&rows(json!({"c":{},"a":{}})),Some("a")));
        assert_eq!(order(&cfg,name),["typed","a","c"]);
        assert!(cfg.get(HELD).is_none());
    }
    /// A default that the list does not have is put ahead of the list so that it stays selectable. Python has no row for it,
    /// so the row goes once another model is used, and it holds no place of its own in a list that comes to offer it.
    #[test]
    fn parity_default_that_no_list_holds_is_only_held() {
        let r = at("A");
        let name = "Custom";
        let mut cfg = json!({});
        let list = rows(json!({"a":{},"b":{}}));
        for _ in 0..2 {
            assert!(accept(&mut cfg,name,&r,Some(&r),&list,Some("mine")));
            assert_eq!(order(&cfg,name),["mine","a","b"]);
            assert_eq!((cfg["catalog"][name]["mine"].clone(),held(&cfg,name)),(json!({}),Some("mine")));
        }
        assert!(accept(&mut cfg,name,&r,Some(&r),&list,Some("a")));
        assert_eq!(order(&cfg,name),["a","b"]);
        assert_eq!(cfg["catalog"][name],json!({"a":{"auto_listed":true},"b":{"auto_listed":true}}));
        assert!(cfg.get(HELD).is_none());
        let mut cfg = json!({});
        assert!(accept(&mut cfg,name,&r,Some(&r),&rows(json!({"a":{},"z":{}})),Some("mine")));
        assert!(accept(&mut cfg,name,&r,Some(&r),&rows(json!({"a":{},"mine":{},"z":{}})),Some("mine")));
        assert_eq!(order(&cfg,name),["a","mine","z"]);
        assert_eq!(cfg["catalog"][name]["mine"],json!({"auto_listed":true}));
        assert!(cfg.get(HELD).is_none() && cfg.get(RETAINED).is_none());
    }
    /// A model the owner typed in is no row of any list. It stays as it is across a change of route, ahead of what arrives.
    #[test]
    fn parity_typed_selection_stays_typed_across_a_route_change() {
        let (a, b) = (at("A"), at("B"));
        let name = "Custom";
        let mut cfg = json!({"catalog":{"Custom":{"typed":{}}}});
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"a":{}})),Some("typed")));
        assert!(forget_mismatched(&mut cfg,&[(name.into(),b.clone())],Some(&pick(name,"typed"))));
        assert_eq!(cfg["catalog"][name],json!({"typed":{}}));
        assert!(cfg.get(HELD).is_none());
        assert!(accept(&mut cfg,name,&b,Some(&b),&rows(json!({"a":{},"typed":{"context":5000}})),Some("typed")));
        assert_eq!(order(&cfg,name),["typed","a"]);
        assert_eq!(cfg["catalog"][name]["typed"],json!({"context":5000,"auto_listed":true}));
        assert!(cfg.get(HELD).is_none() && cfg.get(RETAINED).is_none());
    }
    /// A saved connection's rows can hold nothing but its format, as a typed one does. Where they came from is in the records.
    #[test]
    fn parity_rows_that_look_typed_are_told_apart_by_their_origin() {
        let (a, b) = (at("A"), at("B"));
        let name = "Saved:Studio";
        let row = json!({"api":"messages"});
        let mut cfg = json!({"catalog":{"Saved:Studio":{"typed":row}}});
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"chosen":row,"other":row})),Some("chosen")));
        // Delisted while selected: unmarked like the typed row, and recorded as the provider's.
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"next":row})),Some("chosen")));
        assert_eq!(order(&cfg,name),["typed","chosen","next"]);
        assert_eq!((cfg["catalog"][name]["chosen"].clone(),cfg[RETAINED][name].clone()),(row.clone(),json!("chosen")));
        assert!(cfg.get(HELD).is_none());
        let mut typed = cfg.clone();
        assert!(forget_mismatched(&mut typed,&[(name.into(),b.clone())],Some(&pick(name,"typed"))));
        assert_eq!(typed["catalog"][name],json!({"typed":row}));
        assert!(typed.get(HELD).is_none() && typed.get(RETAINED).is_none());
        assert!(forget_mismatched(&mut cfg,&[(name.into(),b)],Some(&pick(name,"chosen"))));
        assert_eq!(cfg["catalog"][name],json!({"typed":row,"chosen":{}}));
        assert_eq!((held(&cfg,name),cfg.get(RETAINED)),(Some("chosen"),None));
        // The same for a row of a list the owner asked for: it stays while it is the model in use and goes with the first list after.
        let mut cfg = json!({"catalog":{"Saved:Studio":{"x":row,"y":row,"typed":row}}});
        cfg[EXPLICIT] = json!({"Saved:Studio":{"route":a.signature(),"ids":["x","y"]}});
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"y":row})),Some("x")));
        assert_eq!(order(&cfg,name),["x","y","typed"]);
        assert_eq!((cfg["catalog"][name]["x"].clone(),cfg[RETAINED][name].clone()),(row.clone(),json!("x")));
        assert!(cfg.get(EXPLICIT).is_none() && cfg.get(HELD).is_none());
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"y":row})),Some("y")));
        assert_eq!(order(&cfg,name),["y","typed"]);
        assert!(cfg.get(RETAINED).is_none());
    }
    /// A row that says more than a typed one could came from a list, even where an older build lost its mark and its record.
    #[test]
    fn parity_unmarked_rows_with_reported_facts_do_not_outlive_their_route() {
        let (a, b) = (at("A"), at("B"));
        for (name, lost, typed) in [("Custom", json!({"context":9000}), json!({})),
                                    ("Saved:Studio", json!({"api":"messages","context":9000}), json!({"api":"messages"}))] {
            let mut cfg = json!({"catalog":{(name):{"lost":lost,"typed":typed}}});
            cfg[SCOPE] = json!({(name):a.signature()});
            assert!(!forget_mismatched(&mut cfg,&[(name.into(),a.clone())],None),"{name}");
            let mut used = cfg.clone();
            assert!(forget_mismatched(&mut cfg,&[(name.into(),b.clone())],Some(&pick(name,"typed"))),"{name}");
            assert_eq!(cfg["catalog"][name],json!({"typed":typed}),"{name}");
            assert!(cfg.get(SCOPE).is_none() && cfg.get(HELD).is_none(),"{name}");
            assert!(forget_mismatched(&mut used,&[(name.into(),b.clone())],Some(&pick(name,"lost"))),"{name}");
            assert_eq!(order(&used,name),["lost","typed"],"{name}");
            assert_eq!((used["catalog"][name]["lost"].clone(),held(&used,name)),(json!({}),Some("lost")),"{name}");
        }
    }
    #[test]
    fn respelling_moves_what_is_known_of_a_list_and_a_manual_save_clears_it() {
        let (old, new) = ("Saved:Local Chat", "Saved:local chat");
        let mut cfg = json!({});
        for key in [SCOPE, EXPLICIT, RETAINED, HELD] { cfg[key] = json!({(old):key,"Custom":"other"}); }
        respell(&mut cfg,old,new);
        for key in [SCOPE, EXPLICIT, RETAINED, HELD] { assert_eq!(cfg[key],json!({"Custom":"other",(new):key}),"{key}"); }
        let before = cfg.clone();
        respell(&mut cfg,old,"Saved:LOCAL CHAT");
        assert_eq!(cfg,before);
        // A manual save clears the origin of the rows under every spelling of the connection. The scope waits for the next check.
        clear_origin(&mut cfg,"Saved:LOCAL CHAT");
        assert_eq!(cfg[SCOPE],json!({"Custom":"other",(new):SCOPE}));
        for key in [EXPLICIT, RETAINED, HELD] { assert_eq!(cfg[key],json!({"Custom":"other"}),"{key}"); }
        clear_origin(&mut cfg,"Custom");
        for key in [EXPLICIT, RETAINED, HELD] { assert!(cfg.get(key).is_none(),"{key}"); }
    }
    #[test]
    fn parity_first_automatic_refresh_keeps_the_explicit_display_order_and_replaces_facts() {
        let route = at("A");
        let name = "Custom";
        let mut cfg = json!({"catalog":{"Custom":{
            "alpha":{"context":12000},"removed":{"context":13000},"beta":{"context":14000},"typed":{}
        }}});
        cfg[EXPLICIT]=json!({"Custom":{"route":route.signature(),"ids":["alpha","beta","removed"]}});
        // In Python, updating an existing unmarked model keeps its position,
        // even when the selected ID is later in the list or the server reorders it.
        let reply=rows(json!({"beta":{"context":32000},"alpha":{"efforts":["high"]},"added":{}}));
        assert!(accept(&mut cfg,name,&route,Some(&route),&reply,Some("beta")));
        let catalog=cfg["catalog"][name].as_object().unwrap();
        assert_eq!(catalog.keys().map(String::as_str).collect::<Vec<_>>(),["alpha","beta","typed","added"]);
        assert_eq!(catalog["alpha"],json!({"efforts":["high"],"auto_listed":true}));
        assert_eq!(catalog["beta"],json!({"context":32000,"auto_listed":true}));
        assert_eq!(catalog["typed"],json!({}));
        assert!(cfg.get(EXPLICIT).is_none() && cfg.get(RETAINED).is_none());
        assert!(forget_mismatched(&mut cfg,&[(name.into(),at("B"))],Some(&(name.into(),"beta".into()))));
        assert_eq!(cfg["catalog"][name],json!({"typed":{},"beta":{}}));
        assert_eq!(held(&cfg,name),Some("beta"));
    }
    #[test]
    fn parity_later_refreshes_order_rows_as_python_does() {
        let route = at("A");
        let name = "Custom";
        let order = |cfg: &V| cfg["catalog"][name].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        // A selected default that no list has held yet is kept selectable, ahead of what arrives. Python would lose it.
        let mut cfg = json!({});
        assert!(accept(&mut cfg,name,&route,Some(&route),&rows(json!({"a":{},"b":{}})),Some("mine")));
        assert_eq!(order(&cfg),["mine","a","b"]);
        assert_eq!(held(&cfg,name),Some("mine"));
        // One that the first list offers takes its place in the reply, behind what was typed.
        let mut cfg = json!({"catalog":{"Custom":{"typed":{}}}});
        assert!(accept(&mut cfg,name,&route,Some(&route),&rows(json!({"a":{},"b":{},"c":{}})),Some("b")));
        assert_eq!(order(&cfg),["typed","a","b","c"]);
        // Marked rows leave and return in the reply's order. The selected row and a typed one stay where they are.
        assert!(accept(&mut cfg,name,&route,Some(&route),&rows(json!({"c":{},"new":{},"a":{},"b":{"context":9000}})),Some("b")));
        assert_eq!(order(&cfg),["typed","b","c","new","a"]);
        assert_eq!(cfg["catalog"][name]["b"],json!({"context":9000,"auto_listed":true}));
        // A selected row that is no longer offered stays in place without its mark, and returns to the list in place.
        assert!(accept(&mut cfg,name,&route,Some(&route),&rows(json!({"a":{},"c":{}})),Some("b")));
        assert_eq!(order(&cfg),["typed","b","a","c"]);
        assert_eq!((cfg["catalog"][name]["b"].clone(),cfg[RETAINED][name].clone()),(json!({"context":9000}),json!("b")));
        assert!(accept(&mut cfg,name,&route,Some(&route),&rows(json!({"a":{},"b":{},"c":{}})),Some("a")));
        assert_eq!(order(&cfg),["typed","b","a","c"]);
        assert_eq!(cfg["catalog"][name]["b"],json!({"auto_listed":true}));
        // None of these rows was ever only held: each was in a list of this route.
        assert!(cfg.get(RETAINED).is_none() && cfg.get(HELD).is_none());
    }
    #[test]
    fn parity_delisted_selection_does_not_become_a_manual_model() {
        let (a,b) = (at("A"),at("B"));
        let name = "Saved:Studio";
        let mut cfg = json!({"catalog":{"Saved:Studio":{"typed":{"api":"messages"}}}});
        let old = rows(json!({"chosen":{"context":41234,"efforts":["low"],"name":"A only"},"other":{}}));
        assert!(accept(&mut cfg,name,&a,Some(&a),&old,Some("chosen")));
        // A successful refresh omits the selected model, twice, across a cold open.
        for replacement in ["next", "last"] {
            let incoming = rows(json!({(replacement):{}}));
            assert!(accept(&mut cfg,name,&a,Some(&a),&incoming,Some("chosen")));
            cfg = serde_json::from_str(&crate::dumps(&cfg)).unwrap();
            assert_eq!(cfg["catalog"][name]["chosen"],old["chosen"]);
            assert!(!forget_mismatched(&mut cfg,&[(name.into(),a.clone())],None));
        }
        let mut switched = cfg.clone();
        assert!(forget_mismatched(&mut cfg,&[(name.into(),b.clone())],Some(&(name.into(),"chosen".into()))));
        assert_eq!(cfg["catalog"][name],json!({"typed":{"api":"messages"},"chosen":{}}));
        assert_eq!((held(&cfg,name),cfg.get(RETAINED)),(Some("chosen"),None));
        assert!(forget_mismatched(&mut switched,&[(name.into(),b)],Some(&(name.into(),"typed".into()))));
        assert_eq!(switched["catalog"][name],json!({"typed":{"api":"messages"}}));
        assert!(switched.get(HELD).is_none() && switched.get(RETAINED).is_none());
    }
    #[test]
    fn parity_delisted_model_relisted_or_deselected_expires_normally() {
        let r = at("A");
        let mut cfg = json!({});
        let mut refresh = |v: V, chosen: &str| {
            assert!(accept(&mut cfg,"Custom",&r,Some(&r),&rows(v),Some(chosen)));
            cfg["catalog"]["Custom"].clone()
        };
        refresh(json!({"a":{"context":10000},"b":{}}),"a");
        refresh(json!({"b":{}}),"a");
        assert_eq!(refresh(json!({"b":{},"a":{"context":26000}}),"a")["a"],
                   json!({"auto_listed":true,"context":26000}));
        refresh(json!({"b":{}}),"a");
        assert_eq!(refresh(json!({"b":{}}),"b"),json!({"b":{"auto_listed":true}}));
    }
    #[test]
    fn parity_account_change_during_listing_never_inherits_a_codex_context() {
        let (a,b) = (at("A"),at("B"));
        let mut cfg = json!({});
        let name = "Codex";
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"chosen":{"context":41234},"other":{}})),Some("chosen")));
        let before = cfg.clone();
        assert!(!accept(&mut cfg,name,&a,Some(&b),&rows(json!({"late":{}})),Some("chosen")));
        assert_eq!(cfg,before);
        assert!(accept(&mut cfg,name,&b,Some(&b),&rows(json!({"chosen":{"efforts":["high"]}})),Some("chosen")));
        assert_eq!(cfg["catalog"][name],json!({"chosen":{"auto_listed":true,"efforts":["high"]}}));
    }
    #[test]
    fn parity_codex_manual_refresh_preserves_selection_and_scopes_reported_context() {
        let (a,b) = (at("A"),at("B"));
        let mut cfg = json!({"selected":"chosen (ChatGPT)"});
        let list = rows(json!({"chosen":{"efforts":["high"]},"old":{}}));
        manual_codex(&mut cfg,Some(&a),list.clone(),Some("chosen"));
        cfg["catalog"]["Codex"]["chosen"]["context"] = json!(64000);
        manual_codex(&mut cfg,Some(&a),list,Some("chosen"));
        assert_eq!(cfg["catalog"]["Codex"]["chosen"]["context"],64000);
        assert!(cfg.get(HELD).is_none());
        manual_codex(&mut cfg,Some(&a),rows(json!({"new":{}})),Some("chosen"));
        assert_eq!(cfg["catalog"]["Codex"],json!({"chosen":{"efforts":["high"],"context":64000},"new":{}}));
        assert_eq!(held(&cfg,"Codex"),Some("chosen"));
        let before = cfg.clone();
        manual_codex(&mut cfg,Some(&a),Rows::new(),Some("chosen"));
        assert_eq!(cfg,before);
        manual_codex(&mut cfg,Some(&b),rows(json!({"chosen":{"efforts":["low"]},"only-b":{}})),Some("chosen"));
        assert_eq!(cfg["catalog"]["Codex"],json!({"chosen":{"efforts":["low"]},"only-b":{}}));
        assert!(cfg.get(HELD).is_none());
        assert_eq!(cfg["selected"],"chosen (ChatGPT)");
        assert!(forget_mismatched(&mut cfg,&[],Some(&("Codex".to_string(),"chosen".to_string()))));
        assert_eq!(cfg["catalog"]["Codex"],json!({"chosen":{}}));
        assert_eq!(held(&cfg,"Codex"),Some("chosen"));
    }
    /// app.py's /codex handler replaces the Codex catalog with what the program lists, and Python's selection becomes
    /// "Choose model". Here the model in use stays selectable, as a row that is only held.
    #[test]
    fn parity_codex_selection_that_the_manual_list_leaves_out_is_only_held() {
        let a = at("A");
        let mut cfg = json!({});
        manual_codex(&mut cfg,Some(&a),rows(json!({"old":{"efforts":["high"]},"x":{}})),Some("old"));
        assert!(cfg.get(HELD).is_none());
        cfg["catalog"]["Codex"]["old"]["context"] = json!(64000);
        manual_codex(&mut cfg,Some(&a),rows(json!({"x":{}})),Some("old"));
        assert_eq!(order(&cfg,"Codex"),["x","old"]);
        assert_eq!(cfg["catalog"]["Codex"]["old"],json!({"efforts":["high"],"context":64000}));
        assert_eq!((held(&cfg,"Codex"),cfg.get(RETAINED)),(Some("old"),None));
        // An automatic list that does not offer it either leaves it held, where it is.
        assert!(accept(&mut cfg,"Codex",&a,Some(&a),&rows(json!({"x":{}})),Some("old")));
        assert_eq!(order(&cfg,"Codex"),["x","old"]);
        assert_eq!(cfg["catalog"]["Codex"],json!({"x":{"auto_listed":true},"old":{"efforts":["high"],"context":64000}}));
        assert_eq!((held(&cfg,"Codex"),cfg.get(RETAINED)),(Some("old"),None));
        // With another model in use it goes with the next list. Python's catalog lost it at once.
        let mut other = cfg.clone();
        assert!(accept(&mut other,"Codex",&a,Some(&a),&rows(json!({"x":{}})),Some("x")));
        assert_eq!(other["catalog"]["Codex"],json!({"x":{"auto_listed":true}}));
        assert!(other.get(HELD).is_none());
        // Listed again, by /codex or by itself, it is a row of that list like any other, with nothing of what was held.
        let mut manual = cfg.clone();
        manual_codex(&mut manual,Some(&a),rows(json!({"old":{"efforts":["low"]},"x":{}})),Some("old"));
        assert_eq!(manual["catalog"]["Codex"],json!({"old":{"efforts":["low"]},"x":{}}));
        assert!(manual.get(HELD).is_none());
        assert!(accept(&mut cfg,"Codex",&a,Some(&a),&rows(json!({"new":{},"old":{"efforts":["low"]},"x":{}})),Some("old")));
        assert_eq!(order(&cfg,"Codex"),["new","old","x"]);
        assert_eq!(cfg["catalog"]["Codex"]["old"],json!({"efforts":["low"],"auto_listed":true}));
        assert!(cfg.get(HELD).is_none());
    }
    /// app.py ended() writes a context size into whatever row the catalog has for the model. The row held here takes none
    /// (App::ended). One that reached it all the same, written by a build that does not know the record, is no fact of the
    /// next account's and is not passed on.
    #[test]
    fn parity_held_codex_row_passes_no_context_size_on() {
        let (a, b, c) = (at("A"), at("B"), at("C"));
        let mut cfg = json!({});
        assert!(accept(&mut cfg,"Codex",&a,Some(&a),&rows(json!({"s":{"efforts":["high"]},"t":{}})),Some("s")));
        assert!(forget_mismatched(&mut cfg,&[("Codex".into(),b)],Some(&pick("Codex","s"))));
        assert_eq!((cfg["catalog"]["Codex"].clone(),held(&cfg,"Codex")),(json!({"s":{}}),Some("s")));
        cfg["catalog"]["Codex"]["s"]["context"] = json!(272000);
        let mut manual = cfg.clone();
        assert!(accept(&mut cfg,"Codex",&c,Some(&c),&rows(json!({"s":{"efforts":["low"]}})),Some("s")));
        assert_eq!(cfg["catalog"]["Codex"],json!({"s":{"efforts":["low"],"auto_listed":true}}));
        manual_codex(&mut manual,Some(&c),rows(json!({"s":{"efforts":["low"]}})),Some("s"));
        assert_eq!(manual["catalog"]["Codex"],json!({"s":{"efforts":["low"]}}));
        assert!(cfg.get(HELD).is_none() && manual.get(HELD).is_none());
        // A size the same account's thread reported stays with a row that was in its list all along.
        cfg["catalog"]["Codex"]["s"]["context"] = json!(258400);
        assert!(accept(&mut cfg,"Codex",&c,Some(&c),&rows(json!({"s":{"efforts":["low"]}})),Some("s")));
        assert_eq!(cfg["catalog"]["Codex"]["s"]["context"],258400);
    }
    /// model_discovery.py accept: the selected row that a list leaves out stays, without its mark, and a later list that has
    /// it again updates it where it is. A row with nothing in it is no different: it is not one that was only held.
    #[test]
    fn parity_retained_row_with_nothing_in_it_keeps_its_place_when_listed_again() {
        let a = at("A");
        let name = "Claude Code";
        let mut cfg = json!({});
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"m":{},"a":{}})),Some("m")));
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"a":{}})),Some("m")));
        assert_eq!(cfg["catalog"][name],json!({"m":{},"a":{"auto_listed":true}}));
        assert_eq!((order(&cfg,name),cfg[RETAINED][name].as_str(),held(&cfg,name)),(vec!["m".to_string(),"a".to_string()],Some("m"),None));
        assert!(accept(&mut cfg,name,&a,Some(&a),&rows(json!({"a":{},"m":{}})),Some("m")));
        assert_eq!(order(&cfg,name),["m","a"]);
        assert_eq!(cfg["catalog"][name],json!({"m":{"auto_listed":true},"a":{"auto_listed":true}}));
        assert!(cfg.get(RETAINED).is_none() && cfg.get(HELD).is_none());
    }
    /// A list that the owner asked for replaces the catalog. What was written down of the rows before it ends with them: the
    /// model that was only held, and the one that the last automatic list had left out. Other connections keep theirs.
    #[test]
    fn list_the_owner_asked_for_ends_what_was_held_or_retained() {
        let data = std::env::temp_dir().join(format!("bf-bind-{}", std::process::id()));
        let mut cfg = json!({"CustomBase":"http://127.0.0.1:9/v1","catalog":{"Custom":{"x":{}}},
            (HELD):{"Custom":"h","Bedrock":"other"},(RETAINED):{"Custom":"r"}});
        bind_explicit(&mut cfg,&data,"Custom");
        assert_eq!(cfg[EXPLICIT]["Custom"]["ids"],json!(["x"]));
        assert!(cfg[EXPLICIT]["Custom"]["route"].is_string());
        assert_eq!((cfg[HELD].clone(),cfg.get(RETAINED)),(json!({"Bedrock":"other"}),None));
    }
    /// The model in use that /codex leaves out is held as it was, without the mark of the automatic list that brought it. If
    /// an automatic list had left it out before, it is no longer written down as that list's.
    #[test]
    fn codex_selection_that_the_manual_list_leaves_out_loses_its_mark_and_its_retained_record() {
        let a = at("A");
        let mut cfg = json!({});
        assert!(accept(&mut cfg,"Codex",&a,Some(&a),&rows(json!({"old":{"efforts":["high"]},"x":{}})),Some("old")));
        assert_eq!(cfg["catalog"]["Codex"]["old"],json!({"efforts":["high"],"auto_listed":true}));
        let mut marked = cfg.clone();
        manual_codex(&mut marked,Some(&a),rows(json!({"x":{}})),Some("old"));
        assert_eq!(marked["catalog"]["Codex"],json!({"x":{},"old":{"efforts":["high"]}}));
        assert_eq!((held(&marked,"Codex"),marked.get(RETAINED)),(Some("old"),None));
        // Left out by an automatic list first: it was retained then, and is held from now on.
        assert!(accept(&mut cfg,"Codex",&a,Some(&a),&rows(json!({"x":{}})),Some("old")));
        assert_eq!((cfg[RETAINED]["Codex"].as_str(),held(&cfg,"Codex")),(Some("old"),None));
        manual_codex(&mut cfg,Some(&a),rows(json!({"x":{}})),Some("old"));
        assert_eq!(cfg["catalog"]["Codex"],json!({"x":{},"old":{"efforts":["high"]}}));
        assert_eq!((held(&cfg,"Codex"),cfg.get(RETAINED)),(Some("old"),None));
    }
}
