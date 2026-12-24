//! What has to be there before a turn: the providers and their keys, their lists of models, the settings, and this computer.
//! Nothing here asks a model anything. Only provider login and model refresh reach a provider, and doctor asks Claude Code
//! whether it is signed in.
use super::{console, engine::{kept, settings_app}, life::more, manage::{columns, count, fits, settings}, out::Look, pick::{self, Choice, Place}, run, state, system::{self, size}, vm, Answer, Ctx, No, VERSION};
use crate::{app::Form, aws, catalog, claude_native, codex_native, controls::{self, Settings}, cut, model_discovery::{self, Route}, prefs::{self, Kind}, profile, provider, pystr, s, store, truthy, Stop, V};
use serde_json::json;
use std::{collections::HashSet, sync::mpsc::{self, RecvTimeoutError}, thread, time::Duration};

/// Does what can take a while on a thread of its own, and gives it a Stop that Ctrl-C sets. Work that does not hear of it is
/// left behind, and what it brings is not used.
pub fn patiently<T: Send + 'static>(ctx: &Ctx, work: impl FnOnce(Stop) -> T + Send + 'static) -> Result<T, No> {
    let (tx, rx) = mpsc::channel();
    let stop = Stop::new();
    let heard = stop.clone();
    thread::spawn(move || { let _ = tx.send(work(heard)); });
    while !ctx.halted() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(No::failed("It ended unexpectedly.")),
        }
    }
    stop.set();
    let _ = rx.recv_timeout(Duration::from_secs(5));
    Err(No::new("stopped", "Stopped. Nothing was changed."))
}

// ---- providers ----
pub fn plan(id: &str) -> bool { matches!(id, "Claude Code" | "Codex") }
/// A provider's name for a person, and the word that means it on the command line.
pub fn title(id: &str) -> String { store::conn_name(id).unwrap_or_else(|_| provider::name_of(id).unwrap_or(id).into()) }
fn word(id: &str) -> String { let w = pick::spelled(id); if w.contains(' ') { format!("\"{w}\"") } else { w } }
fn meant(cfg: &V, word: &str) -> Result<String, No> { pick::provider_named(cfg, word).ok_or_else(|| No::usage(format!("There is no provider {word}.")).hint("baryframe-cli provider list lists them.")) }
fn has_key(ctx: &Ctx, id: &str) -> bool { profile::keyfile(&ctx.world.data, id).is_ok_and(|p| p.exists()) }
/// What is known here about a provider, without asking it. It is set up when what it needs is installed or saved.
fn facts(ctx: &Ctx, cfg: &V, id: &str) -> V {
    let (entry, base, kept) = (provider::saved_entry(cfg, id).unwrap_or(V::Null), provider::base_of(cfg, id), has_key(ctx, id));
    let auth = (id == "Bedrock").then(|| provider::bedrock_auth(cfg));
    let account = (auth == Some("profile")).then(|| cfg["profile"].as_str().unwrap_or("default").to_string());
    let no_key = || Some("No key is saved.".to_string()).filter(|_| !kept);
    let mut program = V::Null;
    let missing = match id {
        "Claude Code" | "Codex" if !ctx.world.installed => None,
        "Claude Code" | "Codex" => match if id == "Codex" { codex_native::executable(cfg) } else { claude_native::executable(cfg) } { Ok(exe) => { program = json!(exe.display().to_string()); None } Err(e) => Some(e.msg()) },
        "Custom" => base.is_empty().then(|| "It has no address yet.".into()),
        "Bedrock" => match &account { Some(name) if aws::profile_exists(name) => None, Some(name) => Some(format!("There is no AWS profile {name} on this computer.")), None => no_key() },
        // Its free models need none.
        "Zen" if cfg["catalog"][id].as_object().is_some_and(|all| all.values().any(|m| truthy(&m["free"]))) => None,
        _ if store::is_saved(id) => None,
        _ => no_key(),
    };
    json!({"provider": pick::spelled(id), "name": title(id), "billing": Choice { label: String::new(), provider: id.into(), id: String::new() }.billing(cfg), "set_up": missing.is_none(), "missing": missing,
        "key_saved": if plan(id) { V::Null } else { json!(kept) }, "program": program, "base_url": Some(base).filter(|b| !b.is_empty()), "format": entry["format"], "auth": auth, "profile": account,
        "region": auth.and_then(|_| cfg["region"].as_str()).filter(|r| !r.is_empty()), "models": pick::models(cfg, true).iter().filter(|c| c.provider == id).count()})
}
pub fn providers(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let used = pick::saved(&cfg).map(|c| pick::spelled(&c.provider));
    let own = store::list_connections(&cfg).into_iter().filter_map(|(n, _)| store::provider_id(&n).ok());
    let all: Vec<V> = ["Claude Code", "Codex"].into_iter().chain(provider::names().into_iter().map(|n| n.0)).map(String::from).chain(own).map(|id| facts(ctx, &cfg, &id)).collect();
    let rows: Vec<Vec<String>> = all.iter().map(|v| {
        let mut state = vec![match v["missing"].as_str() { Some(no) => no.trim_end_matches('.').to_string(), None if v["billing"] == "subscription" => "installed".into(), None => "set up".into() }];
        if v["key_saved"] == true { state.push("key saved".into()) }
        for (k, before) in [("base_url", ""), ("format", ""), ("profile", "AWS profile "), ("region", "")] { if let Some(x) = v[k].as_str().filter(|x| !state[0].contains(x)) { state.push(format!("{before}{x}")) } }
        let n = v["models"].as_u64().unwrap_or(0) as usize;
        vec![if used.as_deref() == v["provider"].as_str() { "*" } else { " " }.into(), s(&v["provider"]).into(), s(&v["name"]).into(), s(&v["billing"]).into(), if n == 0 { "-".into() } else { count(n, "model", "models") }, state.join(", ")]
    }).collect();
    Ok(Answer::new(json!({"providers": all}), columns(&rows)))
}

/// A key from whoever has it: a person at the console, who does not see it, or a program, through standard input. It is never
/// taken from the command line, where other programs and the history of the shell can see it.
fn key(ctx: &Ctx, name: &str, or: &str) -> Result<String, No> {
    if let Some(said) = ctx.ask(&format!("Paste the key for {name}. It is not shown.{or}"), true)? { return Ok(said.trim().into()) }
    if ctx.world.typed {
        return Err(No::usage(if ctx.p.has("json") { "With --json nobody is asked for a key, and standard input is a console here." } else { "The question for the key would not be seen, because standard error goes elsewhere." })
            .hint("Pipe the key in, or give --no-key where none is needed."))
    }
    Ok(run::decode(ctx.read(20_000)?, "Standard input")?.trim().into())
}
pub fn provider_set(ctx: &Ctx) -> Result<Answer, No> {
    let (p, cfg, name) = (&ctx.p, settings(ctx)?, ctx.p.word(0).unwrap_or_default().trim());
    let given = |k: &str| p.get(k).map(|v| v.trim().to_string());
    let id = match pick::provider_named(&cfg, name) {
        Some(id) => id,
        None if p.has("url") || p.has("format") => store::provider_id(if name.to_lowercase().starts_with("saved:") { &name[6..] } else { name }).map_err(No::usage)?,
        None => return Err(No::usage(format!("There is no provider {name}.")).hint("baryframe-cli provider list lists them. A new name with --url makes a connection of your own.")),
    };
    if plan(&id) { return Err(No::usage(format!("{id} takes no key here. It has a sign-in of its own.")).hint(format!("baryframe-cli provider login {} opens it.", word(&id)))) }
    let own = store::is_saved(&id);
    let fits: &[&str] = if own { &["url", "format", "model-id"] } else { match id.as_str() { "Custom" => &["url", "model-id"], "Bedrock" => &["region", "aws-profile"], _ => &[] } };
    if let Some(no) = ["url", "format", "model-id", "region", "aws-profile"].into_iter().find(|o| p.has(o) && !fits.contains(o)) {
        return Err(No::usage(format!("{} takes no --{no}.", title(&id))).hint(if fits.is_empty() { "It needs only a key.".into() } else { format!("It takes --{}.", fits.join(", --")) }))
    }
    let (old, text) = (provider::saved_entry(&cfg, &id).unwrap_or(V::Null), |k: &str| cfg[k].as_str().unwrap_or("").to_string());
    let by_profile = id == "Bedrock" && (p.has("aws-profile") || p.has("no-key") && provider::bedrock_auth(&cfg) == "profile");
    let was = if own { s(&old["base_url"]).to_string() } else { text("CustomBase") };
    let mut form = Form { name: if own { store::PREFIX.into() } else { id.clone() }, label: title(&id), url: given("url").unwrap_or_else(|| was.clone()),
        format: given("format").or(old["format"].as_str().map(String::from)).unwrap_or_else(|| store::FORMATS[0].into()), auth: if by_profile { "profile" } else { "api_key" }.into(),
        profile: given("aws-profile").unwrap_or_else(|| Some(text("profile")).filter(|x| !x.is_empty()).unwrap_or_else(|| "default".into())),
        // A profile has a region of its own.
        region: given("region").unwrap_or_else(|| if p.has("aws-profile") { String::new() } else { text("region") }), key: String::new() };
    if fits.contains(&"url") && form.url.is_empty() { return Err(No::usage(format!("{} needs --url, the address of its API.", title(&id))).hint("It usually ends in /v1.")) }
    if by_profile && !aws::profile_exists(&form.profile) { return Err(No::usage(format!("There is no AWS profile {} on this computer.", form.profile)).hint(format!("Named in the AWS configuration: {}.", aws::profiles().join(", ")))) }
    if id == "Bedrock" && !by_profile && form.region.is_empty() { return Err(No::usage("Bedrock needs --aws-profile, or --region and a key.")) }
    let mid = given("model-id").unwrap_or_else(|| s(&old["model"]).into());
    if !mid.is_empty() && !catalog::model_ok(&mid) { return Err(No::usage("--model-id needs the ID of a model.")) }
    // A key belongs to the address it was saved for.
    let moved = fits.contains(&"url") && !was.is_empty() && was != form.url.trim_end_matches('/');
    let (kept_one, needed) = (has_key(ctx, &id) && !moved, ["Anthropic", "OpenAI", "Gemini", "Bedrock"].contains(&id.as_str()));
    if !by_profile && !p.has("no-key") { form.key = key(ctx, &title(&id), if kept_one { " Enter alone keeps the one that is saved." } else if needed { "" } else { " Enter alone if it needs none." })? }
    let typed = !form.key.is_empty();
    if needed && !by_profile && !typed && !kept_one {
        return Err(No::usage(format!("No key was given for {}.", title(&id))).hint(format!("It is asked for at a console. A program writes it to standard input: Get-Content key.txt | baryframe-cli provider set {}", word(&id))))
    }
    let dropped = moved && !typed && has_key(ctx, &id);
    let mut app = settings_app(ctx)?;
    let now = app.connection(&form).map_err(No::usage)?;
    app.keep_connection(&now, typed, &mid).map_err(No::failed)?;
    kept(ctx)?;
    let mut text = format!("{} is set up.", title(&now.name));
    if typed { text += " Its key is saved, sealed to this Windows account." } else if dropped { text += " The key that was saved for its old address is gone." }
    text += &format!(" Nothing was sent to it: baryframe-cli model refresh {} asks it for its models.", word(&now.name));
    Ok(Answer::new(facts(ctx, &app.config, &now.name), text))
}
pub fn provider_remove(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let id = meant(&cfg, ctx.p.word(0).unwrap_or_default())?;
    if plan(&id) { return Err(No::usage(format!("{id} keeps its own sign-in, and this program does not touch it.")).hint(format!("Sign out in {id} itself."))) }
    let own = store::is_saved(&id);
    if !own && !has_key(ctx, &id) && provider::base_of(&cfg, &id).is_empty() { return Err(No::usage(format!("Nothing is saved for {}.", title(&id)))) }
    let mut app = settings_app(ctx)?;
    app.forget(&id).map_err(No::failed)?;
    kept(ctx)?;
    let left = pick::saved(&app.config);
    let mut text = if own { format!("The connection {} is gone, and its key with it.", title(&id)) } else { format!("What was saved for {} is gone.", title(&id)) };
    match &left {
        None if pick::saved(&cfg).is_some() => text += " The chosen model was one of its models. Choose another with baryframe-cli model select.",
        Some(c) if c.provider == id && pick::ready(ctx, &app.config, c).is_err() => text += &format!(" The chosen model, {}, does not run without it.", c.label),
        _ => {}
    }
    Ok(Answer::new(json!({"provider": pick::spelled(&id), "name": title(&id), "selected_model": left.map(|c| c.fields(&app.config))}), text))
}
pub fn provider_login(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let id = meant(&cfg, ctx.p.word(0).unwrap_or_default())?;
    if ctx.p.has("aws-profile") && id != "Bedrock" { return Err(No::usage(format!("{} takes no --aws-profile.", title(&id)))) }
    let told = |signed: V, text: String| Ok(Answer::new(json!({"provider": pick::spelled(&id), "name": title(&id), "signed_in": signed}), text));
    match id.as_str() {
        "Claude Code" | "Codex" => {
            if id == "Codex" { codex_native::login(&cfg) } else { claude_native::login(&cfg) }.map_err(|e| No::not_ready(e.msg()))?;
            told(V::Null, format!("{id} opened a window of its own for the sign-in. Finish it there. baryframe-cli {} shows whether it worked.", if id == "Codex" { "model refresh codex" } else { "doctor" }))
        }
        "Bedrock" => {
            let name = ctx.p.get("aws-profile").or(cfg["profile"].as_str()).filter(|n| !n.is_empty()).unwrap_or("default").to_string();
            if !aws::aws_exe().is_file() { return Err(No::not_ready("The AWS CLI is not installed.").hint("Its sign-in is the AWS CLI's own. A Bedrock key works without it: baryframe-cli provider set bedrock --region REGION")) }
            ctx.say("The AWS CLI opens your browser. This waits until the sign-in there is finished.");
            // Not in a job of this program's: the browser it opens must stay when this ends.
            let profile = name.clone();
            patiently(ctx, move |_| aws::login(&profile))?.map_err(|e| No::failed(e.msg()))?;
            told(json!(true), format!("AWS profile {name} is signed in."))
        }
        _ => Err(No::usage(format!("{} has no sign-in. It takes a key.", title(&id))).hint(format!("baryframe-cli provider set {} asks for it.", word(&id)))),
    }
}

// ---- lists of models ----
/// Asks the providers that are set up for their lists, all at once. That is no turn: no model gets a prompt. A list goes in as
/// one does that the window asked for, and a provider that fails keeps the list it had.
pub fn model_refresh(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    let only = ctx.p.word(0).map(|w| meant(&cfg, w)).transpose()?;
    let mut app = settings_app(ctx)?;
    let current = app.list_routes();
    let picked = pick::saved(&app.config).map(|c| (c.provider, c.id));
    model_discovery::forget_mismatched(&mut app.config, &current, picked.as_ref());
    // The files of the AWS tools can be there for another reason, and then Bedrock is not set up. One that is named is asked all the same.
    let mut jobs: Vec<(String, Option<Route>)> = current.into_iter().filter(|(name, _)| match &only { Some(o) => o == name, None => (ctx.world.installed || !plan(name)) && facts(ctx, &app.config, name)["set_up"] == true }).map(|(name, route)| (name, Some(route))).collect();
    // OpenCode's list is public. It is asked for without a key only when it is named.
    if jobs.is_empty() && only.as_deref() == Some("Zen") { jobs.push(("Zen".into(), None)) }
    if jobs.is_empty() {
        let Some(id) = only else { return Err(No::not_ready("No provider is set up.").hint("baryframe-cli provider list shows what each of them needs.")) };
        let why = facts(ctx, &app.config, &id)["missing"].as_str().map_or(String::new(), |m| format!(" {m}"));
        return Err(No::not_ready(format!("{} is not set up.{why}", title(&id))).hint(format!("baryframe-cli provider {} {}", if plan(&id) { "login" } else { "set" }, word(&id))))
    }
    if jobs.iter().any(|j| plan(&j.0)) { let _ = console::bind_children(); }
    ctx.say(&format!("Asking {} for {} models.", jobs.iter().map(|j| title(&j.0)).collect::<Vec<_>>().join(", "), if jobs.len() == 1 { "its" } else { "their" }));
    let (net, seal, data, asked, cfg) = (app.net(), ctx.world.seal.clone(), ctx.world.data.clone(), jobs.clone(), app.config.clone());
    let found = patiently(ctx, move |stop| {
        let all: Vec<_> = asked.into_iter().map(|(name, route)| {
            let (net, seal, data, cfg, stop) = (net.clone(), seal.clone(), data.clone(), cfg.clone(), stop.clone());
            thread::spawn(move || match route {
                Some(route) => model_discovery::discover(&net, &cfg, &data, &*seal, &name, &route, &stop),
                None => catalog::discover(&net, &catalog::Params { name, ..Default::default() }),
            })
        }).collect();
        all.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("The model list could not be read.".into()))).collect::<Vec<_>>()
    })?;
    let now = app.list_routes();
    // A model that is kept only because it is the chosen one was on no list.
    let ids = |cfg: &V, name: &str| -> Vec<String> { let held = model_discovery::held(cfg, name); cfg["catalog"][name].as_object().map(|all| all.keys().filter(|i| held != Some(i.as_str())).cloned().collect()).unwrap_or_default() };
    let (mut good, mut bad, mut rows) = (vec![], vec![], vec![]);
    for ((name, route), found) in jobs.into_iter().zip(found) {
        let before = ids(&app.config, &name);
        let chosen = picked.as_ref().filter(|p| p.0 == name).map(|p| p.1.clone());
        let done = found.and_then(|list| {
            let has: Vec<String> = list.keys().cloned().collect();
            match &route {
                None => app.save_list(&catalog::Params { name: name.clone(), ..Default::default() }, false, "", list)?,
                Some(route) => {
                    let current = now.iter().find(|c| c.0 == name).map(|c| &c.1);
                    if !model_discovery::accept(&mut app.config, &name, route, current, &list, chosen.as_deref()) { return Err("Its connection changed while it was asked. Ask again.".into()) }
                }
            }
            Ok(has)
        });
        match done {
            Ok(has) => {
                let after = ids(&app.config, &name);
                let (was, is): (HashSet<&String>, HashSet<&String>) = (before.iter().collect(), after.iter().collect());
                let (new, gone): (Vec<&String>, Vec<&String>) = (has.iter().filter(|i| !was.contains(i)).collect(), before.iter().filter(|i| !is.contains(i)).collect());
                let unlisted = chosen.filter(|c| !has.contains(c));
                let some = |all: &[&String]| all.iter().take(5).map(|i| i.as_str()).collect::<Vec<_>>().join(", ") + &if all.len() > 5 { format!(" and {} more", all.len() - 5) } else { String::new() };
                let mut change: Vec<String> = if before.is_empty() { vec!["its first list".into()] } else { [("new", &new), ("gone", &gone)].iter().filter(|x| !x.1.is_empty()).map(|(k, all)| format!("{k}: {}", some(all))).collect() };
                if change.is_empty() { change.push("as before".into()) }
                if let Some(c) = &unlisted { change.push(format!("the chosen model, {c}, is not on it")) }
                rows.push(vec![pick::spelled(&name), count(has.len(), "model", "models"), change.join("; ")]);
                good.push(json!({"provider": pick::spelled(&name), "models": has.len(), "added": new, "removed": gone, "unlisted": unlisted}));
            }
            Err(e) => { rows.push(vec![pick::spelled(&name), "failed".into(), e.clone()]); bad.push(json!({"provider": pick::spelled(&name), "error": e})) }
        }
    }
    app.save();
    kept(ctx)?;
    let v = json!({"refreshed": good, "failed": bad});
    if good.is_empty() { return Err(No::failed(if let [one] = &bad[..] { format!("{} gave no list. {}", s(&one["provider"]), s(&one["error"])) } else { format!("No provider gave its list.\n{}", columns(&rows)) }).with(v)) }
    Ok(Answer::new(v, columns(&rows)))
}

// ---- settings ----
/// Two choices that the window keeps beside its table of settings: whether each belongs to a project, and what it is for.
const BESIDE: [(&str, bool, &str); 2] = [
    ("subagent", true, "The model that the lead model may put questions to in this project, or off. Each question is paid for as that model is. helper_calls limits them."),
    ("writer", false, "Whose Sonnet writes a handoff where handoff_writer is sonnet: anthropic or zen."),
];
/// What only the window goes by.
const WINDOW: [&str; 4] = ["remote_port", "font_size", "result_chars", "bash_collapsed"];
pub fn keys() -> Vec<&'static str> { let gone = prefs::missing(); prefs::SPEC.iter().map(|x| x.key).filter(|k| !gone.contains(k)).chain(BESIDE.iter().map(|b| b.0)).collect() }
/// What a setting is for.
pub fn explained(key: &str) -> &'static str { prefs::spec(key).map_or_else(|| BESIDE.iter().find(|b| b.0 == key).map_or("", |b| b.2), |x| x.help) }
fn of_project(key: &str) -> bool { prefs::spec(key).map_or_else(|| BESIDE.iter().any(|b| b.0 == key && b.1), |x| x.project) }

/// A setting as it is now: its value, where that comes from, and what it may be. `own`: as the project has it, where a project
/// may have its own value of a setting that all of them share.
fn look(cfg: &V, key: &str, project: &str, own: bool) -> V {
    let (value, default, from) = match (key, prefs::spec(key)) {
        (_, Some(x)) => {
            let from = if !prefs::stored(cfg, key, project).contains_key(key) { "default" } else if x.project { "project" } else { "app" };
            let (value, from) = match own.then(|| Settings::new(project).resolve(cfg, key, "project")) { Some((v, "project")) => (v, "project"), _ => (prefs::get(cfg, key, project), from) };
            (value, x.default.v(), from)
        }
        ("subagent", _) => {
            let (row, off) = (&cfg["helpers"][project], json!("off"));
            match (row[1].as_str(), row[2].as_str()) { (Some(p), Some(id)) => (json!(format!("{}/{id}", pick::spelled(p))), off, "project"), _ => (off.clone(), off, "default") }
        }
        _ => if cfg["writer"] == "Zen" { (json!("zen"), json!("anthropic"), "app") } else { (json!("anthropic"), json!("anthropic"), "default") },
    };
    let mut help = explained(key).to_string();
    if key == "max_steps" { help += " baryframe-cli run allows 256 unless this was changed." }
    let mut v = json!({"key": key, "value": value, "default": default, "from": from, "scope": if of_project(key) { "project" } else { "app" }, "help": help});
    match prefs::spec(key).map(|x| &x.kind) {
        Some(Kind::Choices(all)) => v["choices"] = json!(all),
        Some(Kind::Num(lo, hi)) => (v["min"], v["max"]) = (json!(lo), json!(hi)),
        Some(Kind::Text(n)) => v["max_chars"] = json!(n),
        Some(Kind::Ports(_)) => {}
        None => if key == "writer" { v["choices"] = json!(["anthropic", "zen"]) },
    }
    if WINDOW.contains(&key) { v["window_only"] = json!(true) }
    v
}
fn shown(v: &V) -> String { let t = pystr(v).split_whitespace().collect::<Vec<_>>().join(" "); if t.is_empty() { "(empty)".into() } else if crate::clen(&t) > 40 { cut(&t, 40) + "…" } else { t } }
pub fn config_list(ctx: &Ctx) -> Result<Answer, No> {
    let cfg = settings(ctx)?;
    // Without a project there are only the settings that all of them share.
    let place = if ctx.p.has("project") { Some(pick::place(ctx)?) } else { pick::place(ctx).ok() };
    let id = place.as_ref().map_or("", |p| &p.id);
    let (own, shared): (Vec<&str>, Vec<&str>) = keys().into_iter().filter(|k| fits(ctx, &[k, explained(k)])).partition(|k| of_project(k));
    let all: Vec<V> = shared.iter().chain(own.iter().filter(|_| place.is_some())).map(|k| look(&cfg, k, id, place.is_some() && controls::KEYS.contains(k))).collect();
    let rows: Vec<Vec<String>> = all.iter().map(|v| vec![if v["from"] == "default" { " " } else { "*" }.into(), s(&v["key"]).into(), shown(&v["value"]), s(&v["help"]).split(". ").next().unwrap_or("").trim_end_matches('.').into()]).collect();
    let text = columns(&rows);
    let lines: Vec<&str> = text.lines().collect();
    let (first, second) = lines.split_at(shared.len());
    let mut parts = vec![];
    if !first.is_empty() { parts.push(format!("For all projects:\n{}", first.join("\n"))) }
    if let Some(p) = place.as_ref().filter(|_| !second.is_empty()) { parts.push(format!("For project {}:\n{}", p.name, second.join("\n"))) }
    let v = json!({"settings": all});
    parts.push(if rows.is_empty() { "No setting has that in its name or its explanation." } else { "* was changed. baryframe-cli config get KEY explains a setting." }.into());
    Ok(Answer::new(match &place { Some(p) => more(p.fields(), v), None => v }, parts.join("\n\n")))
}

/// A setting that a command line names, and the project it is meant for.
struct Spot { key: &'static str, place: Option<Place>, own: bool }
impl Spot {
    fn take(ctx: &Ctx) -> Result<Spot, No> {
        let (all, given) = (keys(), ctx.p.word(0).unwrap_or_default().trim());
        let low = given.to_lowercase();
        let key = all.iter().find(|k| **k == low).copied().ok_or_else(|| No::usage(format!("There is no setting {given}.{}", prefs::close_match(&low, &all).map_or(String::new(), |n| format!(" Did you mean {n}?")))).hint("baryframe-cli config list lists them."))?;
        let own = !of_project(key) && ctx.p.has("project");
        if own && !controls::KEYS.contains(&key) { return Err(No::usage(format!("{key} is the same for all projects. Leave out --project.")).hint(format!("A project can have its own {}.", controls::KEYS.join(", ")))) }
        Ok(Spot { key, place: if own || of_project(key) { Some(pick::place(ctx)?) } else { None }, own })
    }
    fn id(&self) -> &str { self.place.as_ref().map_or("", |p| &p.id) }
    fn look(&self, cfg: &V) -> V { look(cfg, self.key, self.id(), self.own) }
    fn with(&self, v: V) -> V { match &self.place { Some(p) => more(p.fields(), v), None => v } }
}
pub fn config_get(ctx: &Ctx) -> Result<Answer, No> {
    let (cfg, at) = (settings(ctx)?, Spot::take(ctx)?);
    let v = at.look(&cfg);
    let range = match (v["choices"].as_array(), v["min"].as_i64(), v["max"].as_i64()) { (Some(all), ..) => format!(" One of {}.", all.iter().map(s).collect::<Vec<_>>().join(", ")), (_, Some(lo), Some(hi)) => format!(" From {lo} to {hi}."), _ => String::new() };
    let text = if ctx.p.has("quiet") { pystr(&v["value"]) } else {
        format!("{} = {}\n{}{range} The default is {}.{}", at.key, prefs::show(&v["value"]), s(&v["help"]), prefs::show(&v["default"]), at.place.as_ref().map_or(String::new(), |p| format!("\nThis is for project {}{}.", p.name, if at.own && v["from"] != "project" { ", which has no value of its own" } else { "" })))
    };
    Ok(Answer::new(at.with(v), text))
}
pub fn config_set(ctx: &Ctx) -> Result<Answer, No> { change(ctx, Some(ctx.p.word(1).unwrap_or_default())) }
pub fn config_reset(ctx: &Ctx) -> Result<Answer, No> { change(ctx, None) }
/// What the settings keep of a subagent: the model, and the connection it was chosen on. None is off.
fn subagent(ctx: &Ctx, cfg: &V, name: &str) -> Result<Option<V>, No> {
    if name.trim().eq_ignore_ascii_case("off") { return Ok(None) }
    let c = pick::model(cfg, name, |_: &Choice| true)?;
    if !pick::models(cfg, false).contains(&c) { return Err(No::usage(format!("{} is not a model for text.", c.label))) }
    pick::ready(ctx, cfg, &c)?;
    let mut row = vec![c.label, c.provider.clone(), c.id.clone()];
    row.extend(provider::binding(cfg, &c.provider, &c.id));
    Ok(Some(json!(row)))
}
fn change(ctx: &Ctx, value: Option<&str>) -> Result<Answer, No> {
    let (at, cfg) = (Spot::take(ctx)?, settings(ctx)?);
    let (key, id) = (at.key, at.id());
    let piped = value.filter(|v| *v == "-").map(|_| run::decode(ctx.read(1 << 16)?, "Standard input")).transpose()?;
    let value = piped.as_deref().map(str::trim).or(value);
    // What was given is checked before anything is waited for.
    let helper = if key == "subagent" { value.map(|name| subagent(ctx, &cfg, name)).transpose()?.flatten() } else { None };
    let writer = value.unwrap_or("anthropic").trim().to_lowercase();
    if key == "writer" && !["anthropic", "zen"].contains(&writer.as_str()) { return Err(No::usage("writer must be one of: anthropic, zen")) }
    if let (Some(v), Some(_)) = (value, prefs::spec(key)) { prefs::check(key, &json!(v)).map_err(No::usage)?; }
    let mut app = settings_app(ctx)?;
    let before = at.look(&app.config);
    match (key, prefs::spec(key)) {
        (_, Some(_)) if at.own => { Settings::new(id).admin(&mut app.config, &value.map_or_else(|| format!("project reset {key}"), |v| format!("project set {key} {v}")), None).map_err(No::usage)?; }
        (_, Some(x)) => { prefs::put(&mut app.config, key, &value.map_or_else(|| x.default.v(), |v| json!(v)), id).map_err(No::usage)?; }
        ("subagent", _) => match helper {
            Some(row) => { if !app.config["helpers"].is_object() { app.config["helpers"] = json!({}) } app.config["helpers"][id] = row }
            None => if let Some(all) = app.config["helpers"].as_object_mut() { all.shift_remove(id); },
        },
        _ => app.config["writer"] = json!(if writer == "zen" { "Zen" } else { "Anthropic" }),
    }
    app.save();
    kept(ctx)?;
    let after = at.look(&app.config);
    let changed = before["value"] != after["value"];
    let cautions = cautions(ctx, &app.config, &at, changed);
    let mut text = format!("{key} = {}{}{}", prefs::show(&after["value"]), at.place.as_ref().map_or(String::new(), |p| format!(" for project {}", p.name)), if changed { format!(". It was {}.", prefs::show(&before["value"])) } else { ". It was that already.".into() });
    for c in &cautions { text += &format!("\n{c}") }
    Ok(Answer::new(at.with(json!({"key": key, "value": after["value"], "previous": before["value"], "from": after["from"], "scope": after["scope"], "cautions": cautions})), text))
}
/// What the owner should know about a change that was just made. The window says the same about what opens a project's VM.
fn cautions(ctx: &Ctx, cfg: &V, at: &Spot, changed: bool) -> Vec<String> {
    let (key, id, data) = (at.key, at.id(), &ctx.world.data);
    let now = pystr(&at.look(cfg)["value"]);
    if key == "max_steps" && !at.own && !prefs::stored(cfg, key, "").contains_key(key) {
        return vec![format!("The settings hold no value that is the default, so this one counts as not set, and baryframe-cli run then allows {}. --max-steps {now}, or this setting with --project, holds a run to {now}.", pick::STEPS)]
    }
    if !changed { return vec![] }
    if let Some(c) = pick::saved(cfg).filter(|c| key == "effort" && pick::effort(cfg, c, &now).is_err()) { return vec![format!("The chosen model, {}, does not have it, and goes by its own default.", c.label)] }
    let (web, mcp) = (!id.is_empty() && prefs::get(cfg, "vm_egress", id) == "web", !id.is_empty() && prefs::get(cfg, "mcp", id) == "on");
    let metered = provider::resolve(cfg, s(&cfg["helpers"][id][0])).is_some_and(|(provider, id)| Choice { label: String::new(), provider, id }.billing(cfg) == "metered");
    let running = if id.is_empty() { pick::places(data).iter().any(|p| state::holder(data, &p.id).is_some()) } else { state::holder(data, id).is_some() };
    [(key == "vm_egress" && web, "Anything in this project's VM, and so the model, can now send project files to public websites."),
        (key == "git_remote" && prefs::get(cfg, "git_remote", id) != "", "The model can now read every branch of that repository through your Windows Git sign-in. It cannot push."),
        (key == "mcp" && mcp, "What the model retrieves through MCP is sent to the model's provider and saved in the session."),
        (matches!(key, "vm_egress" | "mcp") && web && mcp, "This project has both MCP and web access, so the model could send what it retrieved to public websites."),
        (key == "subagent" && metered, "Each question to it is billed per use."), (WINDOW.contains(&key), "Only the window goes by this setting."),
        (running, "A run that is going on keeps what it began with.")].iter().filter(|c| c.0).map(|c| c.1.to_string()).collect()
}

// ---- this computer ----
/// What a turn and its VM need, looked at one by one. No model is asked, no VM is started and nothing is written.
pub fn doctor(ctx: &Ctx) -> Result<Answer, No> {
    let (w, data) = (&ctx.world, &ctx.world.data);
    let read = profile::settings(data);
    let cfg = read.clone().unwrap_or_else(|_| json!({}));
    let model = match ctx.p.get("model") { Some(name) => Some(pick::model(&cfg, name, |_: &Choice| true)?), None => pick::saved(&cfg) };
    let on = |id: &str| model.as_ref().is_some_and(|c| c.provider == id);
    // A problem keeps a turn or a VM from starting. A note does not.
    let mut checks: Vec<(&str, &str, String, String)> = vec![];
    let mut add = |what, state, detail: String, hint: &str| checks.push((what, state, detail, hint.into()));
    let (mut turn, mut boot) = (true, true);
    add("program", "ok", format!("baryframe-cli {VERSION} in {}", w.home.display()), "");
    match &read {
        Err(e) => { turn = false; add("data", "problem", format!("{}: {e}", data.display()), "") }
        Ok(_) if data.is_dir() => add("data", "ok", data.display().to_string(), ""),
        Ok(_) => add("data", "note", format!("{} is not there yet. The first project makes it.", data.display()), ""),
    }
    if state::window_open(data) { turn = false; add("window", "problem", "The Baryframe window is open, and it has the data folder to itself.".into(), "Close it before a run, or add --wait to the run.") }

    let gone = vm::missing(w);
    if !gone.is_empty() { boot = false; add("vm files", "problem", format!("Not there: {}", gone.join(", ")), vm::RUNTIME) }
    else if let Some(why) = vm::unreachable(w) { boot = false; add("vm files", "problem", why, vm::REACH) } else { add("vm files", "ok", w.paths.runtime.display().to_string(), "") }
    let pc = system::computer(data);
    match pc.hypervisor {
        Some(Err(e)) => { boot = false; add("hypervisor", "problem", e, "Turn on Windows Hypervisor Platform in Windows Features, then restart Windows.") }
        Some(Ok(())) => add("hypervisor", "ok", "Windows lets programs run a VM.".into(), ""),
        None => {}
    }
    if let Some((all, free)) = pc.memory {
        let need = (prefs::get_n(&cfg, "vm_ram", "") as u64) << 20;
        let low = free < need + (256 << 20);
        add("memory", if low { "note" } else { "ok" }, format!("{} of {} are free. A VM takes {}.", size(free), size(all), size(need)), if low { "A VM may start slowly or not at all. Close something first." } else { "" });
    }
    if let Some(room) = pc.room { let low = room < 5 << 30; add("disk", if low { "note" } else { "ok" }, format!("{} are free where the data folder is.", size(room)), if low { "A project's disk can grow to 4 GB." } else { "" }) }

    // Only projects that work in a folder of this computer need this.
    match w.cages.able(None, true) {
        Ok(()) => add("local commands", "ok", "Windows can hold commands to a folder of this computer.".into(), ""),
        Err(e) => add("local commands", "note", e, "Only --execution local needs this. In a VM, commands do not."),
    }

    if w.installed && w.endpoint.is_none() {
        let _ = console::bind_children();
        let signed = match claude_native::executable(&cfg) {
            Err(e) => Err(e.msg()),
            Ok(_) => { let cfg = cfg.clone(); patiently(ctx, move |stop| claude_native::status(&cfg, &stop).map_err(|e| e.msg()))? }
        };
        match signed {
            Ok(()) => add("claude", "ok", "Claude Code is signed in with a subscription.".into(), ""),
            Err(e) => { turn &= !on("Claude Code"); add("claude", if on("Claude Code") { "problem" } else { "note" }, e, "baryframe-cli provider login claude opens its sign-in.") }
        }
        // Whether Codex is signed in can be told only by asking it, which model refresh does.
        let there = aws::home().join(".codex").join("auth.json").is_file();
        match codex_native::executable(&cfg) {
            Ok(_) if there => add("codex", "ok", "Codex is installed and has a sign-in, which was not tried.".into(), ""),
            found => { turn &= !on("Codex"); add("codex", if on("Codex") { "problem" } else { "note" }, found.map_or_else(|e| e.msg(), |_| "Codex is installed and not signed in.".into()), "baryframe-cli provider login codex opens its sign-in.") }
        }
    }
    let own = store::list_connections(&cfg).into_iter().filter_map(|(n, _)| store::provider_id(&n).ok());
    let mut good = vec![];
    for id in profile::SLOTS.iter().map(|x| x.to_string()).chain(own).filter(|id| has_key(ctx, id)) {
        if profile::credential(data, &*w.seal, &id, &provider::base_of(&cfg, &id)).is_ok_and(|k| !k.is_empty()) { good.push(pick::spelled(&id)); continue }
        turn &= !on(&id);
        add("key", if on(&id) { "problem" } else { "note" }, format!("The key saved for {} cannot be used here. Another Windows account sealed it, or it is for another address.", title(&id)), &format!("baryframe-cli provider set {} replaces it.", word(&id)));
    }
    if !good.is_empty() { add("keys", "ok", format!("Saved and readable: {}. They were not tried.", good.join(", ")), "") }
    match &model {
        None => { turn = false; add("model", "problem", "No model is chosen.".into(), "baryframe-cli model select MODEL chooses one, and doctor --model MODEL checks one.") }
        Some(c) => match pick::ready(ctx, &cfg, c) {
            Err(e) => { turn = false; add("model", "problem", format!("{}: {}", c.label, e.error), &e.hint) }
            Ok(()) => { let last = state::state(data)["answered"][c.full()].as_str().map_or("has not answered from here yet".into(), |t| format!("last answered from here on {}", cut(t, 10))); add("model", "ok", format!("{} · {}, {last}", c.label, c.billing(&cfg)), "") }
        },
    }
    let v = json!({"turn_ready": turn, "vm_ready": boot, "checks": checks.iter().map(|(what, state, detail, hint)| json!({"check": what, "state": state, "detail": detail, "hint": hint})).collect::<Vec<_>>()});
    let mut rows: Vec<Vec<String>> = vec![];
    for (what, state, detail, hint) in &checks { rows.push(vec![state.to_string(), what.to_string(), detail.clone()]); if !hint.is_empty() { rows.push(vec![String::new(), String::new(), hint.clone()]) } }
    let text = columns(&rows);
    if turn && boot { return Ok(Answer::new(v, text + "\n\nWhat a turn and its VM need is here. No model was asked and no VM was started.")) }
    ctx.feed.borrow_mut().out.answer(&text, Look::Plain);
    Err(No::not_ready(match (turn, boot) { (false, false) => "Neither a turn nor a VM could start here.", (false, true) => "A turn could not start here.", _ => "A VM could not start here, so no command of a model could run." }).with(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{fixture::metered, tests::{files, Done, Rig, TestSeal, KEY}, Halt};
    use crate::arr;
    use std::{fs, time::Instant};
    fn has(r: &V, want: &[(&str, V)]) { for (k, v) in want { assert_eq!(r[k], *v, "{k} of {r}") } }
    /// What provider list says of one provider.
    fn row(rig: &Rig, name: &str) -> V { arr(&rig.json(&["provider"]).result()["providers"]).iter().find(|p| p["provider"] == name).cloned().unwrap_or(V::Null) }
    fn secret(rig: &Rig, id: &str, base: &str) -> String { profile::credential(&rig.data(), &TestSeal, id, base).unwrap() }
    fn refused(done: &Done, code: i32, why: &str) { let r = done.result(); assert!(done.code == code && s(&r["error"]).contains(why), "{why}: {r}") }

    #[test]
    fn a_key_comes_from_a_person_or_a_pipe_and_never_from_the_command_line() {
        let mut rig = Rig::new();
        has(&row(&rig, "anthropic"), &[("set_up", json!(false)), ("missing", json!("No key is saved.")), ("key_saved", json!(false)), ("billing", json!("metered")), ("models", json!(4))]);
        let done = rig.json(&["provider", "set", "anthropic"]);
        refused(&done, 2, "No key was given for Anthropic.");
        assert!(s(&done.result()["hint"]).contains("standard input") && !rig.data().exists(), "{}", done.out);
        // Windows PowerShell puts a mark in front of what it pipes, and an end of line behind it.
        let r = rig.go_with(&["provider", "set", "anthropic", "--json"], &format!("\u{feff}{KEY}\r\n")).result();
        has(&r, &[("provider", json!("anthropic")), ("name", json!("Anthropic")), ("set_up", json!(true)), ("missing", V::Null), ("key_saved", json!(true))]);
        assert_eq!(secret(&rig, "Anthropic", ""), KEY);
        assert!(!fs::read(rig.data().join("anthropic.dpapi")).unwrap().windows(KEY.len()).any(|w| w == KEY.as_bytes()), "the key is not sealed");
        // A person types it. Enter alone keeps the one that is there.
        for (typed, want) in [("", KEY), (" another-key-typed-by-hand ", "another-key-typed-by-hand")] {
            rig.says = Some(vec![typed.into()]);
            let done = rig.go(&["provider", "set", "anthropic"]);
            assert!(done.code == 0 && done.err.contains("Paste the key for Anthropic. It is not shown. Enter alone keeps the one that is saved.") && !done.err.contains("typed-by-hand"), "{}", done.err);
            assert_eq!(secret(&rig, "Anthropic", ""), want);
        }
        // On the command line others can see it. It is refused there, and not repeated.
        rig.says = None;
        // A name may begin like a key.
        assert_eq!(rig.go(&["config", "set", "instructions", "Use the project task-sk-learn-experiments-2026."]).code, 0);
        let before = files(&rig.data());
        for (name, given) in [("openai", "sk-proj-not-a-real-one"), ("openai", "sk-svcacct-not_a_real_one-not-a-real-one"), ("gemini", "AIzaNotARealOne_NotARealOne-NotARealOne")] {
            for line in [vec!["provider", "set", name, given], vec!["provider", "set", name, given, "--json"], vec!["provider", "set", given], vec![given], vec!["run", "Hello.", "-p", "New", "--create", "-m", given]] {
                let done = rig.go(&line);
                assert!(done.code == 2 && !format!("{}{}", done.out, done.err).contains(given), "{line:?}: {}{}", done.out, done.err);
            }
        }
        refused(&rig.go_with(&["provider", "set", "openai", "--json"], "sk-ant-not-a-real-one"), 2, "This key appears to belong to another provider.");
        refused(&rig.go_with(&["provider", "set", "openai", "--json"], "two words"), 2, "Enter a valid API key without spaces.");
        for (line, why) in [(vec!["claude"], "It has a sign-in of its own."), (vec!["nothing"], "There is no provider nothing."), (vec!["openai", "--url", "https://a.example/v1"], "OpenAI takes no --url."), (vec!["custom"], "needs --url")] {
            refused(&rig.json(&[&["provider", "set"][..], &line].concat()), 2, why);
        }
        assert_eq!(files(&rig.data()), before);
    }
    #[test]
    fn a_connection_of_the_owners_keeps_its_key_for_its_address_only() {
        let rig = Rig::new();
        let set = |more: &[&str], input: &str| rig.go_with(&[&["provider", "set", "Work", "--json"][..], more].concat(), input);
        refused(&set(&[], KEY), 2, "There is no provider Work.");
        refused(&set(&["--format", "messages"], KEY), 2, "Work needs --url");
        refused(&set(&["--url", "http://a.example/v1"], KEY), 2, "Plain HTTP is supported only on this computer.");
        refused(&set(&["--url", "https://a.example/v1", "--format", "smoke"], KEY), 2, "Choose a supported format");
        let r = set(&["--url", "https://a.example/v1/", "--model-id", "m1"], KEY).result();
        has(&r, &[("provider", json!("saved:work")), ("name", json!("Work")), ("billing", json!("custom")), ("set_up", json!(true)), ("key_saved", json!(true)), ("base_url", json!("https://a.example/v1")), ("format", json!("chat-completions")), ("models", json!(1))]);
        assert_eq!(secret(&rig, "Saved:Work", "https://a.example/v1"), KEY);
        // Its model can be named and chosen. It was typed in, and no list had it.
        has(&rig.json(&["model", "select", "work/m1"]).result(), &[("provider", json!("saved:work")), ("model", json!("m1")), ("billing", json!("custom"))]);
        let all = rig.json(&["model", "list"]).result();
        has(arr(&all["models"]).iter().find(|m| m["name"] == "saved:work/m1").unwrap(), &[("selected", json!(true)), ("listed", json!(false)), ("needs_key", json!(false))]);
        // What is not given stays.
        has(&set(&["--format", "responses", "--no-key"], "").result(), &[("base_url", json!("https://a.example/v1")), ("format", json!("responses")), ("key_saved", json!(true)), ("models", json!(1))]);
        assert_eq!(rig.settings()["saved_connections"]["Work"]["model"], "m1");
        // A key goes with its address, not to another one.
        let done = rig.go(&["provider", "set", "work", "--url", "https://b.example/v1", "--no-key"]);
        assert!(done.code == 0 && done.out.contains("The key that was saved for its old address is gone."), "{}{}", done.out, done.err);
        has(&row(&rig, "saved:work"), &[("key_saved", json!(false)), ("base_url", json!("https://b.example/v1"))]);
        let r = rig.json(&["provider", "remove", "work"]).result();
        has(&r, &[("provider", json!("saved:work")), ("selected_model", V::Null)]);
        assert!(row(&rig, "saved:work").is_null() && rig.settings().get("saved_connections").is_none());
        refused(&rig.json(&["provider", "remove", "work"]), 2, "There is no provider work.");
        refused(&rig.json(&["run", "Hello.", "-p", "New", "--create"]), 3, "No model is chosen.");
        // The API of a service without a name of its own.
        has(&rig.go_with(&["provider", "set", "custom", "--url", "http://127.0.0.1:9/v1", "--model-id", "local", "--json"], "").result(), &[("provider", json!("custom")), ("set_up", json!(true)), ("key_saved", json!(false)), ("base_url", json!("http://127.0.0.1:9/v1"))]);
        assert!(arr(&rig.json(&["model", "list"]).result()["models"]).iter().any(|m| m["name"] == "custom/local"));
    }
    #[test]
    fn bedrock_is_reached_with_a_profile_or_with_a_key() {
        let rig = Rig::new();
        aws::OWN.with(|o| *o.borrow_mut() = Some(("work".into(), Ok(aws::Creds::default()))));
        // What is missing is said once.
        let text = rig.go(&["provider"]).out;
        assert!(text.matches("AWS profile default").count() == 1 && !text.contains(".,"), "{text}");
        refused(&rig.json(&["provider", "set", "aws", "--aws-profile", "home"]), 2, "There is no AWS profile home on this computer.");
        refused(&rig.json(&["provider", "set", "aws"]), 2, "Bedrock needs --aws-profile, or --region and a key.");
        let r = rig.json(&["provider", "set", "aws", "--aws-profile", "work"]).result();
        has(&r, &[("provider", json!("bedrock")), ("auth", json!("profile")), ("profile", json!("work")), ("region", V::Null), ("key_saved", json!(false)), ("set_up", json!(true))]);
        // Only its region.
        has(&rig.json(&["provider", "set", "bedrock", "--region", "eu-west-1", "--no-key"]).result(), &[("auth", json!("profile")), ("profile", json!("work")), ("region", json!("eu-west-1"))]);
        refused(&rig.go_with(&["provider", "set", "bedrock", "--region", "nowhere", "--json"], KEY), 2, "Check the AWS region.");
        let r = rig.go_with(&["provider", "set", "bedrock", "--region", "us-east-1", "--json"], KEY).result();
        has(&r, &[("auth", json!("api_key")), ("profile", V::Null), ("region", json!("us-east-1")), ("key_saved", json!(true)), ("set_up", json!(true))]);
        assert_eq!(rig.json(&["provider", "remove", "bedrock"]).code, 0);
        has(&row(&rig, "bedrock"), &[("set_up", json!(false)), ("key_saved", json!(false))]);
        aws::OWN.with(|o| *o.borrow_mut() = None);
    }
    /// The engine starts out on a model of its own when none was ever chosen. That is not the owner's choice.
    #[test]
    fn looking_after_providers_chooses_no_model() {
        let (rig, model) = Rig::with_model();
        let mut cfg = rig.settings();
        cfg.as_object_mut().unwrap().shift_remove("selected");
        rig.configure(cfg);
        model.offer(Some(&["claude-next-1"]));
        for line in [vec!["config", "set", "vm_ram", "512"], vec!["model", "refresh"], vec!["model", "refresh", "zen"], vec!["provider", "remove", "anthropic"]] {
            let done = rig.json(&line);
            assert!(done.code == 0 && rig.settings().get("selected").is_none(), "{line:?}: {} {}", done.out, rig.settings());
        }
        assert_eq!(rig.json(&["status"]).result()["selected_model"], V::Null);
        refused(&rig.json(&["run", "Hello."]), 3, "No model is chosen.");
        assert!(model.asked().is_empty());
        // One that was chosen stays chosen, and it is said that it lost its key.
        let (rig, _model) = Rig::with_model();
        let done = rig.go(&["provider", "remove", "anthropic"]);
        assert!(done.out.contains("does not run without it.") && rig.settings()["selected"] == metered(), "{}", done.out);
        refused(&rig.json(&["provider", "remove", "anthropic"]), 2, "Nothing is saved for Anthropic.");
        refused(&rig.json(&["provider", "remove", "codex"]), 2, "keeps its own sign-in");
    }
    #[test]
    fn a_refresh_asks_for_lists_and_never_for_an_answer() {
        let (rig, model) = Rig::with_model();
        let refresh = |more: &[&str]| rig.json(&[&["model", "refresh"][..], more].concat());
        let names = || -> Vec<String> { arr(&rig.json(&["model", "list"]).result()["models"]).iter().filter(|m| m["provider"] == "anthropic" && m["listed"] == true).map(|m| s(&m["model"]).into()).collect() };
        let done = refresh(&[]);
        refused(&done, 1, "anthropic gave no list. Model list returned HTTP 500.");
        assert_eq!((&done.result()["refreshed"], done.result()["failed"][0]["provider"].as_str(), names().len()), (&json!([]), Some("anthropic"), 0));
        // Its first list has not the chosen model. That stays chosen, and it is said.
        let chosen = provider::MODELS[0].1;
        model.offer(Some(&["claude-next-1", "claude-next-2"]));
        assert_eq!(refresh(&[]).result()["refreshed"], json!([{"provider": "anthropic", "models": 2, "added": ["claude-next-1", "claude-next-2"], "removed": [], "unlisted": chosen}]));
        assert_eq!((names(), rig.settings()["selected"].clone()), (vec!["claude-next-1".to_string(), "claude-next-2".into()], json!(metered())));
        model.offer(Some(&["claude-next-2", "claude-next-3", chosen]));
        let done = rig.go(&["model", "refresh", "Anthropic"]);
        assert!(done.code == 0 && done.out.contains("anthropic  3 models  new: claude-next-3, ") && done.out.contains("gone: claude-next-1") && !done.out.contains("the chosen model"), "{}{}", done.out, done.err);
        // It fails, and what was known stays.
        let before = rig.settings();
        model.offer(None);
        assert_eq!((refresh(&[]).code, rig.settings()), (1, before));
        // Another key is another account, whose list is not known.
        profile::set_credential(&rig.data(), &TestSeal, "Anthropic", "another-key-that-is-wrong", "").unwrap();
        refused(&refresh(&[]), 1, "Key rejected");
        assert_eq!(names().len(), 0);
        for (line, code, why) in [(["openai"], 3, "OpenAI is not set up. No key is saved."), (["codex"], 3, "Codex is not set up."), (["nothing"], 2, "There is no provider nothing.")] { refused(&refresh(&line), code, why) }
        // OpenCode lists its models for everyone. The free ones run without a key.
        has(&row(&rig, "zen"), &[("set_up", json!(false))]);
        model.offer(Some(&["free-one", "paid-one"]));
        assert_eq!(refresh(&["opencode"]).result()["refreshed"][0]["models"], 2);
        has(&row(&rig, "zen"), &[("set_up", json!(true)), ("key_saved", json!(false)), ("models", json!(2))]);
        let all = rig.json(&["model", "list"]).result();
        let one = |name: &str| arr(&all["models"]).iter().find(|m| m["name"] == name).unwrap().clone();
        has(&one("zen/free-one"), &[("billing", json!("free")), ("needs_key", json!(false)), ("listed", json!(true))]);
        has(&one("zen/paid-one"), &[("billing", json!("metered")), ("needs_key", json!(true))]);
        assert!(model.asked().is_empty(), "a list is no reason to ask a model anything");
        refused(&Rig::new().json(&["model", "refresh"]), 3, "No provider is set up.");
    }
    #[test]
    fn a_setting_is_explained_changed_and_put_back() {
        let rig = Rig::new();
        let keys = |r: &V| -> Vec<String> { arr(&r["settings"]).iter().map(|x| s(&x["key"]).into()).collect() };
        // Without a project there are the settings of all of them.
        let r = rig.json(&["config"]).result();
        assert!(r.get("project").is_none() && keys(&r).contains(&"vm_ram".into()) && !keys(&r).contains(&"vm_egress".into()) && !rig.data().exists(), "{r}");
        refused(&rig.json(&["config", "get", "vm_egress"]), 3, "There is no project yet.");
        rig.go(&["project", "create", "Alpha"]);
        let r = rig.json(&["config"]).result();
        assert_eq!((&r["project_name"], keys(&r).len()), (&json!("Alpha"), super::keys().len()));
        assert!(arr(&r["settings"]).iter().all(|x| x["from"] == "default" && s(&x["help"]).len() > 5), "{r}");
        // A text keeps to the settings that have it. A part that is empty is left out.
        let some = rig.json(&["config", "list", "VM_RAM"]).result();
        assert!(keys(&some).contains(&"vm_ram".into()) && !keys(&some).contains(&"writer".into()), "{some}");
        let text = rig.go(&["config", "list", "vm_egress"]).out;
        assert!(text.starts_with("For project Alpha:\n") && text.contains("vm_egress") && !text.contains("For all projects"), "{text}");
        assert_eq!((keys(&rig.json(&["config", "list", "no-such-thing"]).result()).len(), rig.go(&["config", "list", "no-such-thing"]).out), (0, "No setting has that in its name or its explanation.\n".to_string()));
        has(&rig.json(&["config", "get", "VM_RAM"]).result(), &[("key", json!("vm_ram")), ("value", json!(384)), ("default", json!(384)), ("from", json!("default")), ("scope", json!("app")), ("min", json!(256)), ("max", json!(8192))]);
        assert_eq!(rig.go(&["config", "get", "vm_ram", "-q"]).out, "384\n");
        assert!(rig.go(&["config", "get", "effort"]).out.contains("One of default, none, "));
        has(&rig.json(&["config", "set", "vm_ram", "512"]).result(), &[("value", json!(512)), ("previous", json!(384)), ("from", json!("app")), ("cautions", json!([]))]);
        assert_eq!(rig.settings(), json!({"prefs": {"vm_ram": 512}}));
        for (line, why) in [(vec!["vm_ram", "64"], "vm_ram must be from 256 to 8192."), (vec!["vm_ram", "much"], "vm_ram needs a whole number"), (vec!["vm_rma", "512"], "Did you mean vm_ram?"), (vec!["vm_ram", "512", "-p", "Alpha"], "vm_ram is the same for all projects."),
            (vec!["writer", "me"], "writer must be one of"), (vec!["mcp_url", "ftp://x"], "Use HTTPS."), (vec!["git_remote", "x"], "")] { refused(&rig.json(&[&["config", "set"][..], &line].concat()), 2, why) }
        assert_eq!(rig.settings(), json!({"prefs": {"vm_ram": 512}}));
        assert!(rig.go(&["config"]).out.contains("*  vm_ram") && rig.go(&["config"]).out.contains("For project Alpha:"));
        has(&rig.json(&["config", "reset", "vm_ram"]).result(), &[("value", json!(384)), ("previous", json!(512)), ("from", json!("default"))]);
        assert_eq!(rig.settings(), json!({}));
        // Text of any length and with any characters is better piped in.
        let text = "Answer in German.\nNever push.";
        has(&rig.go_with(&["config", "set", "instructions", "-", "--json"], &format!("{text}\r\n")).result(), &[("value", json!(text))]);
        assert_eq!((rig.settings()["prefs"]["instructions"].as_str(), rig.go(&["config", "get", "instructions", "-q"]).out), (Some(text), format!("{text}\n")));
        has(&rig.json(&["config", "set", "font_size", "14"]).result(), &[("cautions", json!(["Only the window goes by this setting."]))]);
        assert_eq!(rig.json(&["config", "get", "font_size"]).result()["window_only"], true);
    }
    #[test]
    fn a_project_has_settings_of_its_own() {
        let (rig, _model) = Rig::with_model();
        rig.go(&["project", "create", "Beta"]);
        let id = s(&rig.json(&["project", "status", "Alpha"]).result()["project"]).to_string();
        let steps = |rig: &Rig, p: &str| rig.json(&["run", "Hello.", "--dry-run", "-p", p]).result()["max_steps"].clone();
        // The default is not kept, so it cannot be told from none. That is said, and a project can have it as its own.
        let r = rig.json(&["config", "set", "max_steps", "64"]).result();
        assert!(r["value"] == 64 && s(&r["cautions"][0]).contains("run then allows 256") && steps(&rig, "Alpha") == 256, "{r}");
        has(&rig.json(&["config", "set", "max_steps", "64", "-p", "Alpha"]).result(), &[("value", json!(64)), ("from", json!("project")), ("scope", json!("app")), ("project_name", json!("Alpha")), ("cautions", json!([]))]);
        rig.json(&["config", "set", "max_steps", "30"]);
        assert_eq!((steps(&rig, "Alpha"), steps(&rig, "Beta")), (json!(64), json!(30)));
        has(&rig.json(&["config", "get", "max_steps"]).result(), &[("value", json!(30)), ("from", json!("app"))]);
        has(&rig.json(&["config", "get", "max_steps", "-p", "Beta"]).result(), &[("value", json!(30)), ("from", json!("app"))]);
        has(&rig.json(&["config", "reset", "max_steps", "-p", "Alpha"]).result(), &[("value", json!(30)), ("previous", json!(64)), ("from", json!("app"))]);
        // What opens a way out of the VM is said.
        let r = rig.json(&["config", "set", "vm_egress", "web", "-p", "Alpha"]).result();
        assert!(r["scope"] == "project" && s(&r["cautions"][0]).contains("can now send project files to public websites"), "{r}");
        let r = rig.json(&["config", "set", "mcp", "on"]).result();
        assert!(r["project_name"] == "Alpha" && arr(&r["cautions"]).len() == 2 && s(&r["cautions"][1]).contains("both MCP and web access"), "{r}");
        assert_eq!((rig.json(&["project", "status", "Alpha"]).result()["network"].clone(), rig.json(&["project", "status", "Beta"]).result()["network"].clone()), (json!(["web", "mcp"]), json!([])));
        // An effort that the chosen model has not is said, because the engine would quietly go without it.
        assert!(s(&rig.json(&["config", "set", "effort", "minimal"]).result()["cautions"][0]).contains("goes by its own default"));
        assert_eq!(rig.json(&["config", "set", "effort", "low"]).result()["cautions"], json!([]));
        // A second model, and who pays for it.
        refused(&rig.json(&["config", "set", "subagent", "openai/gpt-5.4"]), 3, "No API key is saved for OpenAI.");
        let r = rig.json(&["config", "set", "subagent", &format!("anthropic/{}", provider::MODELS[1].1)]).result();
        assert!(s(&r["cautions"][0]).contains("billed per use") && r["previous"] == "off", "{r}");
        assert_eq!(rig.settings()["helpers"][&id], json!([provider::MODELS[1].0, "Anthropic", provider::MODELS[1].1]));
        has(&rig.json(&["config", "set", "subagent", "claude/claude-opus-5-6"]).result(), &[("value", json!("claude/claude-opus-5-6")), ("cautions", json!([]))]);
        has(&rig.json(&["config", "get", "subagent", "-p", "Beta"]).result(), &[("value", json!("off")), ("from", json!("default"))]);
        has(&rig.json(&["config", "set", "subagent", "Off"]).result(), &[("value", json!("off")), ("previous", json!("claude/claude-opus-5-6"))]);
        has(&rig.json(&["config", "set", "writer", "ZEN"]).result(), &[("value", json!("zen")), ("previous", json!("anthropic"))]);
        assert_eq!((rig.settings()["writer"].clone(), rig.settings()["selected"].clone()), (json!("Zen"), json!(metered())));
        // A run that is going on is told apart.
        let hold = state::Hold::take(&rig.data(), &id, "r1", json!({}), Duration::ZERO, &|| false).unwrap();
        assert!(rig.json(&["config", "set", "vm_ram", "512"]).out.contains("A run that is going on keeps what it began with."));
        drop(hold);
        let window = crate::app::lock(&rig.data().join("desktop.lock")).unwrap();
        for line in [vec!["config", "set", "vm_ram", "600"], vec!["provider", "remove", "anthropic"], vec!["model", "refresh"]] { assert_eq!(rig.json(&line).code, 4, "{line:?}") }
        drop(window);
        assert_eq!(rig.settings()["prefs"]["vm_ram"], 512);
    }
    #[test]
    fn the_doctor_says_what_is_missing_and_changes_nothing() {
        let rig = Rig::new();
        let check = |r: &V, name: &str| arr(&r["checks"]).iter().find(|c| c["check"] == name).cloned().unwrap_or(V::Null);
        let done = rig.json(&["doctor"]);
        refused(&done, 3, "Neither a turn nor a VM could start here.");
        let r = done.result();
        has(&r, &[("turn_ready", json!(false)), ("vm_ready", json!(false))]);
        assert!(check(&r, "vm files")["state"] == "problem" && s(&check(&r, "vm files")["detail"]).contains("qemu-system-x86_64.exe") && check(&r, "model")["state"] == "problem" && !rig.data().exists(), "{r}");
        // For a person, what was looked at comes before the verdict.
        let done = rig.go(&["doctor"]);
        assert!(done.code == 3 && done.out.contains("problem  model") && done.err.contains("Neither a turn"), "{} / {}", done.out, done.err);
        let (rig, model) = Rig::with_model();
        for (folder, name) in [("ssh", "ssh.exe"), ("ssh", "ssh-keygen.exe"), ("runtime", "qemu-system-x86_64.exe"), ("runtime", "vmlinuz-virt"), ("runtime", "init.gz"), ("runtime", "share")] {
            fs::create_dir_all(rig.home.join(folder)).unwrap();
            fs::write(rig.home.join(folder).join(name), "").unwrap();
        }
        let done = rig.json(&["doctor"]);
        let r = done.result();
        // What only --execution local needs is no problem for the rest.
        has(&check(&r, "local commands"), &[("state", json!("note")), ("detail", json!("Commands in a folder of this computer need Windows."))]);
        assert_eq!((done.code, &r["turn_ready"], &r["vm_ready"], arr(&r["checks"]).iter().all(|c| c["state"] == "ok" || c["check"] == "local commands")), (0, &json!(true), &json!(true), true), "{r}");
        assert!(s(&check(&r, "keys")["detail"]).starts_with("Saved and readable: anthropic.") && s(&check(&r, "model")["detail"]).ends_with("has not answered from here yet"), "{r}");
        rig.go(&["run", "Hello."]);
        assert!(s(&check(&rig.json(&["doctor"]).result(), "model")["detail"]).contains("last answered from here on 20"));
        // Another model is only looked at. A key of a model that is not used is no problem.
        fs::write(rig.data().join("openai.dpapi"), "sealed elsewhere\u{1}").unwrap();
        fs::write(rig.data().join("gemini.dpapi"), [0xffu8 ^ 0x5a, 0xfe ^ 0x5a]).unwrap();
        assert_eq!(rig.json(&["doctor", "--model", "claude/claude-opus-5-6"]).code, 0);
        let r = rig.json(&["doctor", "-m", "gemini/gemini-2.5-pro"]).result();
        assert!(r["turn_ready"] == false && check(&r, "key")["state"] == "problem" && s(&check(&r, "key")["hint"]).contains("provider set gemini"), "{r}");
        let window = crate::app::lock(&rig.data().join("desktop.lock")).unwrap();
        assert_eq!(check(&rig.json(&["doctor"]).result(), "window")["state"], "problem");
        drop(window);
        fs::write(rig.data().join("settings.json"), "{broken").unwrap();
        let r = rig.json(&["doctor"]).result();
        assert!(r["exit"] == 3 && check(&r, "data")["state"] == "problem", "{r}");
        assert_eq!(model.asked().len(), 1);
    }
    /// A pipe that nobody closes holds nothing up for good.
    #[test]
    fn a_wait_for_standard_input_ends_with_ctrl_c() {
        struct Never(Halt);
        impl std::io::Read for Never { fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> { self.0.ask(); thread::sleep(Duration::from_secs(20)); Ok(0) } }
        let rig = Rig::new();
        let began = Instant::now();
        let mut world = rig.world("");
        world.input = std::cell::RefCell::new(Some(Box::new(Never(rig.halt.clone()))));
        let done = rig.go_in(&["provider", "set", "anthropic", "--json"], world);
        assert_eq!((done.code, s(&done.result()["status"])), (130, "stopped"));
        assert!(began.elapsed() < Duration::from_secs(10) && !rig.data().exists());
    }
}
