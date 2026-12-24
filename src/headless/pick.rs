//! Which project, session and model a command means. Nothing here writes, and nothing is guessed: a word that fits more than
//! one is refused with the ones it fits.
use super::{local::{self, Own}, state, Ctx, No};
use crate::{features::present, ledger::{quiet, Session}, postbox, pystr, prefs, profile, provider, s, store, truthy, V};
use serde_json::json;
use std::{fs, path::{Path, PathBuf}};

/// A project as its record says it is.
#[derive(Clone, Debug)]
pub struct Place { pub folder: PathBuf, pub id: String, pub name: String, pub archived: bool,
    /// The folder of this computer that its commands run in. None: they run in a VM of its own.
    pub local: Option<Own> }
impl Place {
    pub fn read(folder: &Path) -> Option<Place> {
        if !folder.join("project.json").is_file() { return None }
        Some(Place { id: stem(folder), name: profile::project_name(folder), archived: profile::archived(folder), local: local::own(folder), folder: folder.into() })
    }
    pub fn mode(&self) -> &'static str { if self.local.is_some() { "local" } else { "vm" } }
    /// The fields that name it in an event or a result.
    pub fn fields(&self) -> V {
        let mut v = json!({"project": self.id, "project_name": self.name, "execution": self.mode()});
        if let Some(own) = &self.local { v["workdir"] = json!(own.dir.to_string_lossy()) }
        v
    }
    /// The folder it lies in. That is the data folder for a project with a VM, and the engine takes no other for one.
    pub fn root(&self) -> &Path { self.folder.parent().unwrap_or(&self.folder) }
}
/// The ID in a project's folder name, or in a session's file name.
pub fn stem(p: &Path) -> String { p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
/// Every project, newest first: those with a VM, and then those that work in a folder of this computer.
pub fn places(data: &Path) -> Vec<Place> { [profile::projects(data), profile::projects(&local::shelf(data))].concat().iter().filter_map(|p| Place::read(p)).collect() }

/// Whether a word may be the start of an ID. Fewer letters fit a project only by accident.
fn start_of_id(word: &str) -> bool { word.len() >= 4 && word.bytes().all(|b| b.is_ascii_hexdigit()) }
/// The project a word means: its ID, its name, or the start of its ID. None if there is no such project.
pub fn named(all: &[Place], word: &str) -> Result<Option<Place>, No> {
    let word = word.trim();
    let low = word.to_lowercase();
    if let Some(one) = all.iter().find(|p| p.id == low) { return Ok(Some(one.clone())) }
    let tries: [Vec<&Place>; 3] = [all.iter().filter(|p| p.name == word).collect(), all.iter().filter(|p| p.name.to_lowercase() == low).collect(),
        all.iter().filter(|p| start_of_id(&low) && p.id.starts_with(&low)).collect()];
    for found in tries {
        // An archived project does not stand in the way of an open one with the same name.
        let open: Vec<&Place> = found.iter().filter(|p| !p.archived).copied().collect();
        match if open.is_empty() { &found } else { &open }[..] {
            [] => {}
            [one] => return Ok(Some(one.clone())),
            ref many => return Err(No::usage(format!("{} projects fit {word}. Use the ID of one.", many.len())).hint(many.iter().map(|p| format!("{}  {}", p.id, p.name)).collect::<Vec<_>>().join("\n"))),
        }
    }
    Ok(None)
}
pub fn no_project(all: &[Place], word: &str) -> No {
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    No::usage(format!("There is no project {word}.{}", prefs::close_match(word, &names).map_or(String::new(), |n| format!(" Did you mean {n}?")))).hint("baryframe-cli project list lists the projects.")
}
/// The project a command works on: the one named, else the one chosen before, else the only one there is with a VM. One that works in
/// a folder of this computer is never taken without a word of its owner.
pub fn place(ctx: &Ctx) -> Result<Place, No> { used(&ctx.world.data, ctx.p.get("project").or(ctx.world.var("BARYFRAME_PROJECT"))) }
pub fn used(data: &Path, word: Option<&str>) -> Result<Place, No> {
    let all = places(data);
    let chosen = state::state(data)["project"].as_str().map(String::from);
    let one = match word {
        Some(word) => named(&all, word)?.ok_or_else(|| no_project(&all, word))?,
        None => {
            let open: Vec<&Place> = all.iter().filter(|p| !p.archived).collect();
            let own: Vec<&Place> = open.iter().filter(|p| p.local.is_none()).copied().collect();
            match (chosen.and_then(|id| open.iter().find(|p| p.id == id).copied()), &own[..]) {
                (Some(p), _) | (None, &[p]) => p.clone(),
                _ if open.is_empty() => return Err(No::not_ready("There is no project yet.").hint("baryframe-cli project create NAME makes one.")),
                _ => return Err(No::usage(match open.len() { 1 => format!("The only project, {}, works in a folder of this computer. Name it with --project, or choose it with baryframe-cli project select.", open[0].name),
                    n => format!("There are {n} projects. Name one with --project, or choose one with baryframe-cli project select.") }).hint(open.iter().take(12).map(|p| format!("{}  {}", p.id, p.name)).collect::<Vec<_>>().join("\n"))),
            }
        }
    };
    if one.archived { return Err(archived(&one)) }
    Ok(one)
}
/// The same for a command that has to do with a VM.
pub fn with_vm(ctx: &Ctx) -> Result<Place, No> { let one = place(ctx)?; if one.local.is_none() { Ok(one) } else { Err(no_vm(ctx, &one)) } }
pub fn no_vm(ctx: &Ctx, one: &Place) -> No {
    No::usage(format!("Project {} works in {}, so it has no VM, and this is for one.", one.name, one.local.as_ref().map_or(String::new(), |o| o.dir.display().to_string())))
        .hint(format!("Its files are in that folder. baryframe-cli project import copies a folder into a new project with a VM, for which baryframe-cli {} is.", ctx.command))
}
pub fn archived(place: &Place) -> No { No::usage(format!("Project {} is archived.", place.name)).hint(format!("baryframe-cli project restore {} opens it again.", place.id)) }
/// The names the owner gave to sessions of a project, each with its session's ID.
pub fn names(cfg: &V, place: &Place) -> Vec<(String, String)> { postbox::Mail::new(cfg, &place.folder.join("-.jsonl"), &profile::chats(&place.folder)).names }
/// The session a word means, among those of one project: its ID, its name, or the start of its ID.
fn session_in(cfg: &V, place: &Place, word: &str) -> Result<Option<PathBuf>, No> {
    let low = word.trim().to_lowercase();
    let low = low.strip_suffix(".jsonl").unwrap_or(&low).to_string();
    let all = profile::chats(&place.folder);
    if let Some(one) = all.iter().find(|p| stem(p) == low) { return Ok(Some(one.clone())) }
    if let Some(one) = names(cfg, place).iter().find(|n| n.1.to_lowercase() == low).and_then(|n| all.iter().find(|p| stem(p) == n.0)) { return Ok(Some(one.clone())) }
    let found: Vec<&PathBuf> = all.iter().filter(|p| start_of_id(&low) && stem(p).starts_with(&low)).collect();
    match found[..] { [] => Ok(None), [one] => Ok(Some(one.clone())), ref many => Err(No::usage(format!("{} sessions of {} start with {word}. Use a longer ID.", many.len(), place.name))) }
}
/// The project and the session a command works on. A session's ID or name is enough to find its project.
pub fn session(ctx: &Ctx, word: Option<&str>) -> Result<(Place, Option<PathBuf>), No> {
    let Some(word) = word else { let one = place(ctx)?; return Ok((one, None)) };
    let none = || No::usage(format!("There is no session {word}.")).hint("baryframe-cli session list lists a project's sessions.");
    let cfg = profile::settings(&ctx.world.data).map_err(No::failed)?;
    if ctx.p.has("project") {
        let one = place(ctx)?;
        let chat = session_in(&cfg, &one, word)?.ok_or_else(none)?;
        return Ok((one, Some(chat)))
    }
    let mut found = vec![];
    for one in places(&ctx.world.data) { if let Some(chat) = session_in(&cfg, &one, word)? { found.push((one, chat)) } }
    if found.len() > 1 { return Err(No::usage(format!("{word} fits sessions of {} projects. Use a longer ID, or name the project.", found.len())).hint(found.iter().map(|(p, c)| format!("{}  {}", stem(c), p.name)).collect::<Vec<_>>().join("\n"))) }
    let (one, chat) = found.pop().ok_or_else(none)?;
    if one.archived { return Err(archived(&one)) }
    Ok((one, Some(chat)))
}
/// The newest session of a project that has been used.
pub fn newest(place: &Place) -> Option<PathBuf> { profile::chats(&place.folder).into_iter().next() }
/// The session a command looks at: the one named, else the project's newest.
pub fn session_or_newest(ctx: &Ctx, word: Option<&str>) -> Result<(Place, PathBuf), No> {
    let (place, chat) = session(ctx, word)?;
    match chat.or_else(|| newest(&place)) {
        Some(chat) => Ok((place, chat)),
        None => Err(No::usage(format!("Project {} has no session yet.", place.name)).hint("baryframe-cli run starts one.")),
    }
}
/// The ways out of a project's VM that its owner has opened. A new project has none.
pub fn openings(cfg: &V, project: &str) -> Vec<String> {
    let is = |module: &str, key: &str| if present(module) { pystr(&prefs::get(cfg, key, project)) } else { String::new() };
    let mut open: Vec<String> = vec![];
    if is("egress", "vm_egress") == "web" { open.push("web".into()) }
    if !is("gitrelay", "git_remote").is_empty() { open.push("git".into()) }
    open.extend(prefs::pairs(&pystr(&prefs::get(cfg, "vm_ingress", project))).unwrap_or_default().iter().map(|p| format!("port {}", p.0)));
    if is("mcplink", "mcp") == "on" { open.push("mcp".into()) }
    open
}
/// A session as its ledger says it is. Unlike opening it, this changes nothing: a last line that was cut off is left alone,
/// and calls that a crash left without an answer stay so.
pub fn peek(path: &Path) -> Result<Session, No> {
    let raw = fs::read(path).map_err(|e| No::failed(format!("The session could not be read. {e}")))?;
    let mut all = Session::blank(path, quiet());
    let whole = raw.ends_with(b"\n");
    let lines: Vec<&[u8]> = raw.split(|b| *b == b'\n').collect();
    let damaged = |n: usize| No::failed(format!("Line {n} of the session's ledger is damaged. Nothing in it was changed: {}", path.display()));
    for (i, l) in lines.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
        match serde_json::from_slice::<V>(l) {
            Ok(e) if e.get("kind").is_some() => all.apply(e).map_err(|_| damaged(i + 1))?,
            _ if !whole && i + 1 == lines.len() => break,
            _ => return Err(damaged(i + 1)),
        }
    }
    Ok(all)
}

/// A model on one way to reach it.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice { pub label: String, pub provider: String, pub id: String }
/// The providers by the names a command line uses, the first of each being the one that is shown.
const NAMES: [(&str, &str); 15] = [("claude", "Claude Code"), ("claude-code", "Claude Code"), ("claude code", "Claude Code"), ("codex", "Codex"), ("chatgpt", "Codex"), ("anthropic", "Anthropic"), ("openai", "OpenAI"),
    ("gemini", "Gemini"), ("google", "Gemini"), ("zen", "Zen"), ("opencode", "Zen"), ("bedrock", "Bedrock"), ("aws", "Bedrock"), ("custom", "Custom"), ("compatible", "Custom")];
/// A provider's name on the command line.
pub fn spelled(provider: &str) -> String { NAMES.iter().find(|n| n.1 == provider).map_or_else(|| provider.to_lowercase(), |n| n.0.into()) }
/// Every word that means a provider, and the provider: the names above, and the connections of the owner's own. Those have
/// "saved:" in front, which may be left out where no other provider has the name.
fn known(cfg: &V) -> Vec<(String, String)> {
    let own: Vec<(String, String)> = store::list_connections(cfg).into_iter().filter_map(|(n, _)| Some((n.to_lowercase(), store::provider_id(&n).ok()?))).collect();
    NAMES.iter().map(|n| (n.0.to_string(), n.1.to_string())).chain(own.iter().map(|(n, id)| (format!("saved:{n}"), id.clone()))).chain(own.iter().cloned()).collect()
}
/// Every provider once, by the word that means nothing else, and the connections of the owner's own.
pub fn providers(cfg: &V) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = vec![];
    for one in known(cfg) { if all.iter().all(|a| a.1 != one.1) { all.push(one) } }
    all
}
/// The provider a word means, if it means one.
pub fn provider_named(cfg: &V, word: &str) -> Option<String> {
    let low = word.trim().to_lowercase();
    known(cfg).into_iter().find(|n| n.0 == low).map(|n| n.1)
}
impl Choice {
    fn new((label, (provider, id)): (String, (String, String))) -> Choice { Choice { label, provider, id } }
    pub fn full(&self) -> String { format!("{}/{}", spelled(&self.provider), self.id) }
    /// Who pays for a turn: a plan the owner is signed in with, nobody, the owner per use, or whatever a connection the owner
    /// added costs.
    pub fn billing(&self, cfg: &V) -> &'static str {
        match self.provider.as_str() {
            "Claude Code" | "Codex" => "subscription", "Custom" => "custom", p if p.starts_with("Saved:") => "custom",
            "Zen" if truthy(&provider::metadata(cfg, "Zen", &self.id)["free"]) => "free", _ => "metered",
        }
    }
    pub fn fields(&self, cfg: &V) -> V { json!({"model": self.id, "provider": spelled(&self.provider), "label": self.label, "billing": self.billing(cfg)}) }
}
pub fn models(cfg: &V, all: bool) -> Vec<Choice> { provider::options(cfg, all).into_iter().map(Choice::new).collect() }
/// A label without the way to reach the model: "Opus 5.5" for "Opus 5.5 (Claude Code)" and for the API's "Opus 5.5".
fn plain(label: &str) -> &str { label.rsplit_once(" (").or_else(|| label.rsplit_once(" · ")).map_or(label, |(name, _)| name) }
/// The model a word means. A name that fits models on several providers, or on a plan and per use, is never settled here.
pub fn model(cfg: &V, word: &str, only: impl Fn(&Choice) -> bool) -> Result<Choice, No> {
    let word = word.trim();
    if word.is_empty() { return Err(No::usage("--model needs a model.").hint("baryframe-cli model list lists them.")) }
    let low = word.to_lowercase();
    let every = models(cfg, true);
    let all: Vec<&Choice> = every.iter().filter(|c| only(c)).collect();
    // A model of one provider, whatever others offer under the same name.
    let (from, part) = match known(cfg).into_iter().find(|(n, _)| low.strip_prefix(n.as_str()).is_some_and(|rest| rest.starts_with('/'))) { Some((n, p)) => (Some(p), low[n.len() + 1..].to_string()), None => (None, low.clone()) };
    let pool: Vec<&Choice> = all.iter().filter(|c| from.as_ref().is_none_or(|p| c.provider == *p)).copied().collect();
    // "Opus 5.5" is the whole label of the API's model, and the plan's is "Opus 5.5 (Claude Code)". So a label settles it only
    // when it says which way is meant. The last one is for an ID that begins with another provider's name, as resold models have.
    let tries: [(&[&Choice], &dyn Fn(&Choice) -> bool); 5] = [(&pool, &|c| c.label.to_lowercase() == part && plain(&c.label) != c.label), (&pool, &|c| plain(&c.label).to_lowercase() == part),
        (&pool, &|c| c.id.to_lowercase() == part), (&pool, &|c| c.id.to_lowercase().contains(&part) || c.label.to_lowercase().contains(&part)), (&all, &|c| c.id.to_lowercase() == low)];
    for (among, fits) in tries {
        match among.iter().filter(|c| fits(c)).copied().collect::<Vec<_>>()[..] {
            [] => {}
            [one] => return Ok(one.clone()),
            ref many => {
                let more = if many.len() > 12 { format!("\nand {} more", many.len() - 12) } else { String::new() };
                return Err(No::usage(format!("{} models fit {word}. Name one of them.", many.len()))
                    .hint(many.iter().take(12).map(|c| format!("{}  {} · {}", c.full(), c.label, c.billing(cfg))).collect::<Vec<_>>().join("\n") + &more)
                    .with(json!({"candidates": many.iter().map(|c| c.fields(cfg)).collect::<Vec<_>>()})))
            }
        }
    }
    if every.iter().any(|c| c.label.to_lowercase() == low || plain(&c.label).to_lowercase() == part || c.full().to_lowercase() == low || c.id.to_lowercase() == part) {
        return Err(No::not_ready(format!("{word} is billed per use, and only models of a subscription are allowed.")).hint("Leave out --subscription and BARYFRAME_SUBSCRIPTION to allow it."))
    }
    let full: Vec<String> = pool.iter().map(|c| if from.is_some() { c.id.clone() } else { c.full() }).collect();
    let near = prefs::close_match(&part, &full.iter().map(String::as_str).collect::<Vec<_>>()).map_or(String::new(), |n| format!(" Did you mean {n}?"));
    Err(No::usage(format!("There is no model {word}.{near}")).hint(if from.as_deref() == Some("Codex") { "baryframe-cli model refresh codex asks Codex for the models of your plan." } else { "baryframe-cli model list lists them. model refresh asks a provider for its list." }))
}
/// The model a saved choice stands for, if it is still offered.
pub fn saved(cfg: &V) -> Option<Choice> { cfg["selected"].as_str().and_then(|l| provider::resolve(cfg, l)).map(|(p, id)| Choice { label: provider::label_for(&p, &id), provider: p, id }) }
/// The model that wrote a session's last reply, by its ID.
pub fn last_model(session: &Session) -> Option<String> {
    session.events.iter().rev().find(|e| e["kind"] == "message" && e["value"]["role"] == "assistant").and_then(|e| e["model"].as_str()).map(String::from)
}
/// What this program last wrote down about how a session runs.
pub fn noted(session: &Session) -> V { session.events.iter().rev().find(|e| e["kind"] == "headless").map(|e| e["value"].clone()).unwrap_or(V::Null) }
/// The model for a turn when none is named. A session keeps the model that wrote its last reply, on the same way to it. If
/// that cannot be told, the owner is asked: another model, or the same one at another price, is never taken silently.
pub fn usual(cfg: &V, session: &Session) -> Result<Choice, No> {
    let (was, every) = (noted(session), models(cfg, true));
    let noted = every.iter().find(|c| was["id"] == c.id.as_str() && was["provider"] == c.provider.as_str());
    let gone = |id: &str| No::not_ready(format!("This session was on {id}, which is not offered now.")).hint("Name the model to go on with: --model MODEL. baryframe-cli model list lists them.");
    let Some(last) = last_model(session) else {
        // It was made for a model, or asked one that has not answered yet.
        if let Some(id) = was["id"].as_str() { return noted.cloned().ok_or_else(|| gone(id)) }
        return saved(cfg).ok_or_else(|| No::not_ready("No model is chosen.").hint("baryframe-cli model list lists them. Name one with --model, or keep one with baryframe-cli model select."))
    };
    if let Some(one) = noted.filter(|c| c.id == last) { return Ok(one.clone()) }
    // The session went on in the window. Its native conversation names the way it took.
    let native = match s(&session.claude_cursor["kind"]) { "rust-claude-1" => Some("Claude Code"), "rust-codex-1" => Some("Codex"), _ => None };
    let same: Vec<&Choice> = every.iter().filter(|c| c.id == last && native.is_none_or(|n| c.provider == n)).collect();
    match (&same[..], saved(cfg).filter(|c| same.contains(&c))) {
        ([one], _) => Ok((*one).clone()),
        (_, Some(one)) => Ok(one),
        ([], _) => Err(gone(&last)),
        (many, _) => Err(No::usage(format!("This session was on {last}, which can be reached in {} ways. Name one with --model.", many.len()))
            .hint(many.iter().map(|c| format!("{}  {}", c.full(), c.billing(cfg))).collect::<Vec<_>>().join("\n"))),
    }
}
/// The signed-in client's own conversation that a session goes on in, or null. Its ID is the client's.
pub fn thread(x: &Session) -> V {
    let client = match s(&x.claude_cursor["kind"]) { "rust-claude-1" => "claude", "rust-codex-1" => "codex", _ => return V::Null };
    json!({"client": client, "id": x.claude_cursor["id"]})
}
/// The context a session may fill on a model before it is handed off, as App::working_limit has it for the open one.
pub fn limit(cfg: &V, project: &str, x: &Session, c: &Choice) -> u64 {
    let limit = provider::context_limit(&crate::controls::Settings::new(project).effective(cfg), &c.provider, &c.id, None, None);
    limit.min(x.ceilings.get(&c.id).copied().unwrap_or(limit))
}
/// Whether a turn on this model could start: what it needs is installed or saved. Nothing is asked of a provider.
pub fn ready(ctx: &Ctx, cfg: &V, c: &Choice) -> Result<(), No> {
    if ctx.world.installed && ctx.world.endpoint.is_none() {
        let found = match c.provider.as_str() { "Claude Code" => crate::claude_native::executable(cfg), "Codex" => crate::codex_native::executable(cfg), _ => Ok(PathBuf::new()) };
        found.map_err(|e| No::not_ready(e.msg()).hint(format!("{} is needed for {}.", c.provider, c.label)))?;
    }
    if provider::needs_key(cfg, &c.provider, &c.id, &|n| profile::keyfile(&ctx.world.data, n).is_ok_and(|p| p.exists())) {
        return Err(No::not_ready(format!("No API key is saved for {}.", provider::name_of(&c.provider).unwrap_or(&c.provider))).hint(format!("baryframe-cli provider set {} asks for one.", spelled(&c.provider))))
    }
    Ok(())
}
/// An effort the model has. The engine would quietly use the default for one it does not have.
pub fn effort(cfg: &V, c: &Choice, level: &str) -> Result<String, No> {
    let level = level.trim().to_lowercase();
    let has = provider::efforts(&c.provider, &provider::metadata(cfg, &c.provider, &c.id));
    if has.contains(&level.as_str()) { return Ok(level) }
    Err(No::usage(format!("{} has no effort {level}. It has {}.", c.label, has.join(", "))))
}
pub fn steps(n: &str) -> Result<i64, No> {
    prefs::check("max_steps", &json!(n)).ok().and_then(|v| v.as_i64()).ok_or_else(|| {
        let crate::prefs::Kind::Num(lo, hi) = prefs::spec("max_steps").expect("a setting").kind else { unreachable!() };
        No::usage(format!("--max-steps needs a whole number from {lo} to {hi}."))
    })
}
/// The step limit when the command line has none: the one the owner set for the app or the project, else 256.
pub const STEPS: i64 = 256;
pub fn usual_steps(cfg: &V, project: &str) -> i64 {
    let tuned = crate::controls::Settings::new(project);
    if prefs::stored(cfg, "max_steps", "").contains_key("max_steps") || tuned.layer(cfg, "tuning").contains_key("max_steps") { tuned.resolve(cfg, "max_steps", "project").0.as_i64().unwrap_or(STEPS) } else { STEPS }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::Rig;
    fn place(id: &str, name: &str, archived: bool) -> Place { Place { folder: PathBuf::from(id), id: id.into(), name: name.into(), archived, local: None } }
    #[test]
    fn a_project_is_named_by_id_name_or_the_start_of_its_id() {
        let all = [place("aaaa1111aaaa1111aaaa", "Demo", false), place("aaaa2222aaaa2222aaaa", "demo", false), place("bbbb1111aaaa1111aaaa", "Old", true), place("cccc1111aaaa1111aaaa", "Old", false), place("dddd1111aaaa1111aaaa", "aaaa", false)];
        let id = |w: &str| named(&all, w).unwrap().map(|p| p.id[..5].to_string());
        assert_eq!((id("Demo"), id("demo"), id("aaaa1"), id("AAAA2222aaaa2222aaaa")), (Some("aaaa1".into()), Some("aaaa2".into()), Some("aaaa1".into()), Some("aaaa2".into())));
        // An open project before an archived one of the same name, and a name before the start of an ID.
        assert_eq!((id("Old"), id("bbbb"), id("aaaa")), (Some("cccc1".into()), Some("bbbb1".into()), Some("dddd1".into())));
        assert_eq!((id("aaa"), id("nothing")), (None, None));
        let two = named(&all, "DEMO").unwrap_err();
        assert!(two.status == "usage" && two.hint.contains("aaaa1111aaaa1111aaaa  Demo\naaaa2222"), "{two:?}");
        assert_eq!(no_project(&all, "Dmo").error, "There is no project Dmo. Did you mean Demo?");
    }
    #[test]
    fn a_model_is_never_guessed_across_prices() {
        let cfg = json!({"catalog": {"Codex": {"gpt-5.4": {}, "gpt-5.4-mini": {}}, "OpenAI": {"gpt-5.4": {}}, "Zen": {"big-pickle": {"free": true}, "kimi-k3": {}}}});
        let any = |_: &Choice| true;
        let full = |w: &str| model(&cfg, w, any).map(|c| c.full()).map_err(|n| n.error);
        assert_eq!(full("claude/claude-opus-5-6").as_deref(), Ok("claude/claude-opus-5-6"));
        assert_eq!(full("Opus 5.6 (Claude Code)").as_deref(), Ok("claude/claude-opus-5-6"));
        assert_eq!(full("opus 5.6").as_deref(), Ok("claude/claude-opus-5-6"));
        assert_eq!((full("codex/gpt-5.4").as_deref(), full("ChatGPT/mini").as_deref(), full("openai/gpt-5.4").as_deref()), (Ok("codex/gpt-5.4"), Ok("codex/gpt-5.4-mini"), Ok("openai/gpt-5.4")));
        assert_eq!((full("pickle").as_deref(), full("kimi").as_deref()), (Ok("zen/big-pickle"), Ok("zen/kimi-k3")));
        // The whole label of the API's model, and the name of the plan's: money is never spent on that guess.
        for word in ["Opus 5.5", "opus 5.5", "claude-opus-5-5"] {
            let two = model(&cfg, word, any).unwrap_err();
            assert!(two.status == "usage" && two.hint.contains("claude/claude-opus-5-5  Opus 5.5 (Claude Code) · subscription") && two.hint.contains("anthropic/claude-opus-5-5  Opus 5.5 · metered"), "{word}: {two:?}");
            assert_eq!(model(&cfg, word, |c: &Choice| c.billing(&cfg) == "subscription").unwrap().full(), "claude/claude-opus-5-5");
        }
        assert_eq!((full("opus 5.5 (claude code)").as_deref(), full("claude/opus 5.5").as_deref(), full("anthropic/Opus 5.5").as_deref()), (Ok("claude/claude-opus-5-5"), Ok("claude/claude-opus-5-5"), Ok("anthropic/claude-opus-5-5")));
        // The same ID on the plan and per use.
        let two = model(&cfg, "gpt-5.4", any).unwrap_err();
        assert_eq!((two.status, two.error.as_str()), ("usage", "2 models fit gpt-5.4. Name one of them."));
        assert!(two.hint.contains("codex/gpt-5.4  gpt-5.4 (ChatGPT) · subscription") && two.hint.contains("openai/gpt-5.4") && two.hint.contains("metered"), "{}", two.hint);
        assert_eq!(two.data["candidates"].as_array().unwrap().len(), 2);
        // On a plan only, it is not ambiguous, and what is billed per use is refused by name.
        let plan = |c: &Choice| c.billing(&cfg) == "subscription";
        assert_eq!(model(&cfg, "gpt-5.4", plan).unwrap().full(), "codex/gpt-5.4");
        let no = model(&cfg, "openai/gpt-5.4", plan).unwrap_err();
        assert_eq!((no.status, no.error.as_str()), ("not_ready", "openai/gpt-5.4 is billed per use, and only models of a subscription are allowed."));
        assert_eq!(full("codex/gpt-5.5"), Err("There is no model codex/gpt-5.5. Did you mean gpt-5.4?".into()));
        assert!(full("nothing-like-it").unwrap_err().starts_with("There is no model nothing-like-it."));
        assert!(full(" ").is_err());
        let billing = |w: &str| model(&cfg, w, any).unwrap().billing(&cfg);
        assert_eq!((billing("zen/big-pickle"), billing("zen/kimi-k3"), billing("claude/claude-opus-5-6"), billing("anthropic/sonnet")), ("free", "metered", "subscription", "metered"));
        // A resold model's ID may begin with another provider's name.
        let resold = json!({"catalog": {"Zen": {"openai/gpt-oss-120b": {}}, "OpenAI": {"gpt-5.4": {}}}});
        assert_eq!(model(&resold, "openai/gpt-oss-120b", any).unwrap().full(), "zen/openai/gpt-oss-120b");
        assert_eq!(model(&resold, "zen/openai/gpt-oss-120b", any).unwrap().full(), "zen/openai/gpt-oss-120b");
        // A connection of the owner's goes by its name. Where a provider has the same one, "saved:" tells them apart.
        let own = json!({"saved_connections": {"Work Box": {"base_url": "https://a.example/v1", "format": "responses", "model": "m1"}, "Google": {"base_url": "https://b.example/v1", "format": "responses", "model": "m2"}}});
        for (word, want) in [("work box/m1", "saved:work box/m1"), ("saved:Work Box/m1", "saved:work box/m1"), ("saved:google/m2", "saved:google/m2"), ("m2", "saved:google/m2")] { assert_eq!(model(&own, word, any).unwrap().full(), want) }
        assert!(model(&own, "google/m2", any).is_err());
        assert_eq!((provider_named(&own, "Google").as_deref(), provider_named(&own, "saved:google").as_deref(), provider_named(&own, "WORK BOX").as_deref(), provider_named(&own, "home")), (Some("Gemini"), Some("Saved:Google"), Some("Saved:Work Box"), None));
    }
    #[test]
    fn a_session_keeps_its_model_and_its_way_to_it() {
        let cfg = json!({"selected": "gpt-5.4 · OpenAI", "catalog": {"Codex": {"gpt-5.4": {}}, "OpenAI": {"gpt-5.4": {}, "gpt-5.4-mini": {}}}});
        let made = |events: &[V]| { let mut x = Session::blank(Path::new("x"), quiet()); for e in events { x.apply(e.clone()).unwrap() } x };
        let reply = |model: &str| json!({"kind": "message", "value": {"role": "assistant", "content": []}, "model": model});
        let note = |provider: &str, id: &str| json!({"kind": "headless", "value": {"provider": provider, "id": id}});
        // Nothing said yet: the owner's choice.
        assert_eq!(usual(&cfg, &made(&[])).unwrap().full(), "openai/gpt-5.4");
        assert_eq!(usual(&json!({}), &made(&[])).unwrap_err().status, "not_ready");
        // The last run was on the plan, whatever is chosen now.
        assert_eq!(usual(&cfg, &made(&[note("Codex", "gpt-5.4"), reply("gpt-5.4")])).unwrap().full(), "codex/gpt-5.4");
        // The window went on with another model since.
        assert_eq!(usual(&cfg, &made(&[note("Codex", "gpt-5.4"), reply("gpt-5.4"), reply("gpt-5.4-mini")])).unwrap().full(), "openai/gpt-5.4-mini");
        // Only the window used it: its native conversation tells which way, else the owner's present choice does.
        let native = json!({"kind": "message", "value": {"role": "assistant", "content": []}, "model": "gpt-5.4", "claude": {"kind": "rust-codex-1", "id": "t"}});
        assert_eq!(usual(&cfg, &made(&[native])).unwrap().full(), "codex/gpt-5.4");
        assert_eq!(usual(&cfg, &made(&[reply("gpt-5.4")])).unwrap().full(), "openai/gpt-5.4");
        let mut other = cfg.clone();
        other["selected"] = json!("gpt-5.4-mini · OpenAI");
        let asked = usual(&other, &made(&[reply("gpt-5.4")])).unwrap_err();
        assert!(asked.status == "usage" && asked.hint.contains("codex/gpt-5.4  subscription\nopenai/gpt-5.4  metered"), "{asked:?}");
        assert_eq!(usual(&cfg, &made(&[reply("retired")])).unwrap_err().error, "This session was on retired, which is not offered now.");
        // Made for a model, or stopped before its first reply: that model, and never the present choice at another price.
        assert_eq!(usual(&cfg, &made(&[note("Codex", "gpt-5.4")])).unwrap().full(), "codex/gpt-5.4");
        assert_eq!(usual(&cfg, &made(&[note("Codex", "retired")])).unwrap_err().error, "This session was on retired, which is not offered now.");
    }
    #[test]
    fn a_vm_has_no_way_out_until_its_owner_opens_one() {
        assert!(openings(&json!({}), "p").is_empty());
        let cfg = json!({"project_prefs": {"p": {"vm_egress": "web", "vm_ingress": "8080", "git_remote": "https://github.com/a/b", "mcp": "on"}}});
        assert_eq!((openings(&cfg, "p"), openings(&cfg, "q")), (vec!["web".to_string(), "git".into(), "port 8080".into(), "mcp".into()], vec![]));
    }
    #[test]
    fn reading_a_session_changes_nothing() {
        let rig = Rig::new();
        let p = rig.home.join("x.jsonl");
        let call = r#"{"kind": "message", "value": {"role": "assistant", "content": [{"type": "tool_use", "id": "a", "name": "shell", "input": {"script": "ls"}}]}, "model": "m"}"#;
        let raw = format!("{call}\n{{\"kind\": \"mess");
        fs::write(&p, &raw).unwrap();
        let x = peek(&p).unwrap();
        assert_eq!((x.events.len(), x.messages.len(), last_model(&x).as_deref()), (1, 1, Some("m")));
        assert_eq!(fs::read_to_string(&p).unwrap(), raw);
        fs::write(&p, format!("broken\n{call}\n")).unwrap();
        assert!(peek(&p).err().unwrap().error.starts_with("Line 1 of the session's ledger is damaged."));
    }
    #[test]
    fn steps_come_from_the_owner_before_the_default() {
        assert_eq!((steps("12").unwrap(), steps("0").unwrap_err().status, steps("many").unwrap_err().status), (12, "usage", "usage"));
        assert_eq!(usual_steps(&json!({}), "p"), 256);
        assert_eq!(usual_steps(&json!({"prefs": {"max_steps": 30}}), "p"), 30);
        assert_eq!(usual_steps(&json!({"prefs": {"max_steps": 30}, "project_prefs": {"p": {"tuning": {"max_steps": 7}}}}), "p"), 7);
        assert_eq!(usual_steps(&json!({"project_prefs": {"q": {"tuning": {"max_steps": 7}}}}), "p"), 256);
    }
}
