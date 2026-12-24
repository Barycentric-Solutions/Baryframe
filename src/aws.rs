//! AWS for Bedrock with an AWS profile. Python asks boto3; this build reads the same profile files, or asks the Windows
//! AWS CLI v2 to export the profile's credentials (SSO, `aws login`, roles and processes), then signs with SigV4 itself.
use crate::*;
use std::{collections::HashMap, path::PathBuf, sync::Mutex};

pub fn sha256_hex(b: &[u8]) -> String { crate::guest::sha256_hex(b) }
pub fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 { k[..32].copy_from_slice(&crate::guest::sha256(key)) } else { k[..key.len()].copy_from_slice(key) }
    let mut inner: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(msg);
    let mut outer: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&crate::guest::sha256(&inner));
    crate::guest::sha256(&outer)
}
fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }
/// RFC 3986 encoding, as SigV4 wants it.
pub fn enc(t: &str, keep_slash: bool) -> String {
    t.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (keep_slash && b == b'/') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}
pub fn canonical_query(q: &[(&str, &str)]) -> String {
    let mut v: Vec<(String, String)> = q.iter().map(|(k, x)| (enc(k, false), enc(x, false))).collect();
    v.sort();
    v.into_iter().map(|(k, x)| format!("{k}={x}")).collect::<Vec<_>>().join("&")
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Creds { pub key: String, pub secret: String, pub token: String, pub expires: Option<f64> }
/// SigV4 headers for one request. `path` is the request path as sent; it is encoded once more for the canonical request,
/// as botocore does for every service but S3.
pub fn sign(c: &Creds, method: &str, host: &str, path: &str, query: &str, body: &[u8], region: &str, service: &str, at: f64) -> Vec<(String, String)> {
    sign_with(c, method, host, path, query, &[], body, region, service, at)
}
/// The same for a request that carries headers of its own. botocore binds each of them into the signature beside the
/// host and the date, apart from the few a proxy may rewrite.
pub fn sign_with(c: &Creds, method: &str, host: &str, path: &str, query: &str, own: &[(&str, &str)], body: &[u8], region: &str, service: &str, at: f64) -> Vec<(String, String)> {
    let amz = stamp(at as i64, 'T', "Z").replace(['-', ':'], "");
    let date = &amz[..8];
    let mut names = vec![("host".to_string(), host.to_string()), ("x-amz-date".to_string(), amz.clone())];
    if !c.token.is_empty() { names.push(("x-amz-security-token".into(), c.token.clone())) }
    for (k, v) in own {
        let k = k.to_ascii_lowercase();
        if ["expect", "transfer-encoding", "user-agent", "x-amzn-trace-id"].contains(&k.as_str()) || names.iter().any(|n| n.0 == k) { continue }
        names.push((k, v.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")));
    }
    names.sort();
    let canon_headers: String = names.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let signed = names.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let request = format!("{method}\n{}\n{query}\n{canon_headers}\n{signed}\n{}", enc(path, true), sha256_hex(body));
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}", sha256_hex(request.as_bytes()));
    let k = hmac(&hmac(&hmac(&hmac(format!("AWS4{}", c.secret).as_bytes(), date.as_bytes()), region.as_bytes()), service.as_bytes()), b"aws4_request");
    let mut out = vec![("X-Amz-Date".to_string(), amz.clone()),
        ("Authorization".to_string(), format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}", c.key, hex(&hmac(&k, to_sign.as_bytes()))))];
    if !c.token.is_empty() { out.push(("X-Amz-Security-Token".into(), c.token.clone())) }
    out
}

/// configparser.RawConfigParser(strict=False) as far as the AWS files need: sections of lowercased keys. Err as configparser.Error.
pub fn ini(text: &str) -> std::result::Result<Vec<(String, HashMap<String, String>)>, ()> {
    let mut out: Vec<(String, HashMap<String, String>)> = vec![];
    let mut key: Option<String> = None;
    let mut indent = 0;
    let mut bad = false;
    for line in text.lines() {
        let t = py_strip(line);
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') { if t.is_empty() { key = None } continue }
        let lead = line.len() - py_lstrip(line).len();
        if let (Some(k), Some(sec)) = (&key, out.last_mut()) {
            if lead > indent { let v = sec.1.entry(k.clone()).or_default(); v.push('\n'); v.push_str(t); continue }
        }
        indent = lead;
        if t.starts_with('[') && t.len() > 2 {
            if let Some(end) = t.rfind(']').filter(|e| *e > 1) {
                let name = t[1..end].to_string();
                if !out.iter().any(|s| s.0 == name) { out.push((name.clone(), HashMap::new())) }
                let i = out.iter().position(|s| s.0 == name).unwrap();
                let sec = out.remove(i);
                out.push(sec);
                key = None;
                continue;
            }
        }
        if out.is_empty() { return Err(()) }
        match t.find(['=', ':']) {
            Some(i) => {
                let k = py_rstrip(&t[..i]).to_lowercase();
                out.last_mut().unwrap().1.insert(k.clone(), py_strip(&t[i + 1..]).to_string());
                key = Some(k);
            }
            None => bad = true,
        }
    }
    if bad { Err(()) } else { Ok(out) }
}
pub(crate) fn home() -> PathBuf { std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default() }
pub(crate) fn file(name: &str, env: &str) -> PathBuf { std::env::var_os(env).map(PathBuf::from).unwrap_or_else(|| home().join(".aws").join(name)) }
fn read_ini(p: &std::path::Path) -> Vec<(String, HashMap<String, String>)> { std::fs::read_to_string(p).ok().and_then(|t| ini(&t).ok()).unwrap_or_default() }
/// connections.profiles: 'default', then each [profile X] in ~/.aws/config, or in the file the AWS tools were pointed at instead.
pub fn profiles() -> Vec<String> {
    let mut out = vec!["default".to_string()];
    let Ok(raw) = std::fs::read(file("config", "AWS_CONFIG_FILE")) else { return out };
    let Ok(text) = String::from_utf8(raw) else { return out };
    match ini(&text) { Ok(secs) => out.extend(secs.into_iter().filter_map(|s| s.0.strip_prefix("profile ").map(str::to_string))), Err(()) => {} }
    out
}
fn section<'a>(secs: &'a [(String, HashMap<String, String>)], name: &str) -> Option<&'a HashMap<String, String>> { secs.iter().find(|s| s.0 == name).map(|s| &s.1) }
fn config_section(profile: &str) -> Option<HashMap<String, String>> {
    let secs = read_ini(&file("config", "AWS_CONFIG_FILE"));
    let name = if profile == "default" { "default".to_string() } else { format!("profile {profile}") };
    section(&secs, &name).or_else(|| if profile == "default" { section(&secs, "profile default") } else { None }).cloned()
}
/// The profile's region: AWS_DEFAULT_REGION, then the config file.
pub fn region(profile: &str) -> String {
    if let Ok(r) = std::env::var("AWS_DEFAULT_REGION") { if !r.is_empty() { return r } }
    config_section(profile).and_then(|s| s.get("region").cloned()).unwrap_or_default()
}
pub fn aws_exe() -> PathBuf { PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())).join("Amazon").join("AWSCLIV2").join("aws.exe") }
/// What the two AWS files were when a profile's credentials were read from them.
type Files = Vec<Option<crate::model_discovery::Stamp>>;
/// The longest a profile's credentials are used before they are asked for again, in seconds.
const KEEP: f64 = 300.0;
/// A profile's credentials, until when, and the files they came from. boto3 resolves them for every request. This build keeps
/// them for a few minutes, and asks again at once when either file is another one: a profile that was given another account
/// there never signs with the old one. A sign-out or another sign-in outside the app changes neither file. When those minutes
/// are over the credentials are asked for again, and what the AWS CLI answers then is used: it can keep some of its own.
static CACHE: Mutex<Vec<(String, Creds, f64, Files)>> = Mutex::new(vec![]);
fn cached(cache: &[(String, Creds, f64, Files)], profile: &str, files: &Files, now: f64) -> Option<Creds> {
    cache.iter().find(|e| e.0 == profile && e.3 == *files && now < e.2).map(|e| e.1.clone())
}
/// Until when credentials that were read now are kept: for the few minutes, and never into the last five of a sign-in that ends.
fn keep_until(expires: Option<f64>, now: f64) -> f64 { expires.map_or(now + KEEP, |end| (end - 300.0).min(now + KEEP)) }
/// Connections.login: the AWS CLI's own browser sign-in for one profile, then a check that it works. None of its output is read.
pub fn login(profile: &str) -> Result<()> {
    if cfg!(test) { return Err(Fail::Error("A unit test never signs in to AWS.".into())) }
    let exe = aws_exe();
    login_with(profile, &mut |args| {
        use std::process::{Command, Stdio};
        let mut c = Command::new(&exe);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
        c.status().is_ok_and(|s| s.success())
    })
}
fn login_with(profile: &str, run: &mut dyn FnMut(&[&str]) -> bool) -> Result<()> {
    if !run(&["login", "--profile", profile]) || !run(&["sts", "get-caller-identity", "--profile", profile, "--no-cli-pager"]) {
        return Err(Fail::Error("AWS sign-in did not finish. Try again when the browser is available.".into()))
    }
    // The next request asks for this profile's credentials again, not those of the sign-in before.
    CACHE.lock().unwrap().retain(|e| e.0 != profile);
    Ok(())
}
#[cfg(test)]
mod login_tests {
    use super::*;
    /// connections.py login(): sign in, then check. Either one failing gives the one message, and there is no check without a sign-in.
    #[test]
    fn aws_sign_in_is_checked_and_drops_the_old_credentials() {
        let held = |p: &str| CACHE.lock().unwrap().iter().any(|e| e.0 == p);
        for p in ["bf-login-a", "bf-login-b"] { CACHE.lock().unwrap().push((p.into(), Creds::default(), unix() + 300.0, vec![])); }
        let go = |answers: [bool; 2]| {
            let mut asked: Vec<String> = vec![];
            let r = login_with("bf-login-a", &mut |args| { asked.push(args.join(" ")); answers[asked.len() - 1] });
            (r.map_err(|e| e.msg()), asked)
        };
        let refused = Err("AWS sign-in did not finish. Try again when the browser is available.".to_string());
        let (sign, check) = ("login --profile bf-login-a".to_string(), "sts get-caller-identity --profile bf-login-a --no-cli-pager".to_string());
        assert_eq!(go([false, true]), (refused.clone(), vec![sign.clone()]));
        assert_eq!(go([true, false]), (refused, vec![sign.clone(), check.clone()]));
        assert!(held("bf-login-a"));
        assert_eq!(go([true, true]), (Ok(()), vec![sign, check]));
        assert!(!held("bf-login-a") && held("bf-login-b"));
        CACHE.lock().unwrap().retain(|e| e.0 != "bf-login-b");
        assert!(login("bf-login-a").is_err());
    }
    /// catalog.py bedrock_models and alternate.py converse open a new boto3 session for each request, which reads the AWS files then.
    /// Here the credentials are kept for a while, but only for the files they were read from.
    #[test]
    fn parity_kept_aws_credentials_are_not_used_once_either_aws_file_is_another() {
        let key = |k: &str| Creds { key: k.into(), secret: "made-up".into(), ..Default::default() };
        let (config, shared, replaced) = (Some((1, 2, 3, 4)), Some((5, 6, 7, 8)), Some((5, 6, 7, 9)));
        let cache = vec![("work".to_string(), key("AKIA-A"), 1000.0, vec![config, shared]), ("other".to_string(), key("AKIA-O"), 1000.0, vec![config, None])];
        assert_eq!(cached(&cache, "work", &vec![config, shared], 999.0), Some(key("AKIA-A")));
        assert_eq!(cached(&cache, "other", &vec![config, None], 999.0), Some(key("AKIA-O")));
        // The credentials file was replaced by one of the same size and time, the config file was, a file is gone, or one appeared.
        for files in [vec![config, replaced], vec![replaced, shared], vec![config, None], vec![None, shared]] { assert_eq!(cached(&cache, "work", &files, 999.0), None, "{files:?}"); }
        assert_eq!(cached(&cache, "other", &vec![config, shared], 999.0), None);
        // As before: not after their time, and not for another profile.
        assert_eq!(cached(&cache, "work", &vec![config, shared], 1000.0), None);
        assert_eq!(cached(&cache, "team", &vec![config, shared], 999.0), None);
    }
    /// A new boto3 session resolves the sign-in for every request, and a sign-out or another sign-in in the AWS CLI changes
    /// neither of the two AWS files. Here a sign-in is kept for five minutes at most, however long it would last, and is then
    /// asked for again.
    #[test]
    fn kept_aws_sign_in_is_asked_for_again_within_five_minutes() {
        // Keys from the files, which do not end.
        assert_eq!(keep_until(None, 1000.0), 1300.0);
        // A sign-in that lasts an hour, or twelve.
        assert_eq!(keep_until(Some(1000.0 + 3600.0), 1000.0), 1300.0);
        assert_eq!(keep_until(Some(1000.0 + 12.0 * 3600.0), 1000.0), 1300.0);
        // As before: never into its last five minutes, and one that is about to end is not kept at all.
        assert_eq!(keep_until(Some(1000.0 + 400.0), 1000.0), 1100.0);
        let soon = keep_until(Some(1000.0 + 100.0), 1000.0);
        assert_eq!(cached(&[("work".to_string(), Creds::default(), soon, vec![])], "work", &vec![], 1000.0), None);
    }
}
// A unit test never reads this computer's AWS files or signs with its sign-in. One that needs a profile puts it here, for its own thread.
#[cfg(test)]
thread_local! { pub(crate) static OWN: std::cell::RefCell<Option<(String, std::result::Result<Creds, String>)>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn own(profile: &str) -> Option<std::result::Result<Creds, String>> { OWN.with(|o| o.borrow().as_ref().filter(|x| x.0 == profile).map(|x| x.1.clone())) }
#[cfg(not(test))]
fn own(_: &str) -> Option<std::result::Result<Creds, String>> { None }
/// The profile's credentials, or the name of what boto3 would have raised.
pub fn credentials(profile: &str) -> std::result::Result<Creds, String> {
    if cfg!(test) { return own(profile).unwrap_or_else(|| Err("NoCredentialsError".into())) }
    // Taken before the files are read. If one is replaced during the reading, what is kept carries the older stamp and the
    // next request reads again.
    let files = crate::model_discovery::aws_stamps();
    if let Some(c) = cached(&CACHE.lock().unwrap(), profile, &files, unix()) { return Ok(c) }
    let cfg = config_section(profile);
    let creds = read_ini(&file("credentials", "AWS_SHARED_CREDENTIALS_FILE"));
    let shared = section(&creds, profile).cloned();
    if cfg.is_none() && shared.is_none() && profile != "default" { return Err("ProfileNotFound".into()) }
    let indirect = cfg.as_ref().is_some_and(|c| ["role_arn", "sso_session", "sso_start_url", "credential_process", "web_identity_token_file", "login_session"].iter().any(|k| c.contains_key(*k)));
    let fixed = |s: &HashMap<String, String>| match (s.get("aws_access_key_id"), s.get("aws_secret_access_key")) {
        (Some(k), Some(x)) if !k.is_empty() && !x.is_empty() => Some(Creds { key: k.clone(), secret: x.clone(), token: s.get("aws_session_token").cloned().unwrap_or_default(), expires: None }),
        _ => None };
    let found = if indirect { None } else { shared.as_ref().and_then(fixed).or_else(|| cfg.as_ref().and_then(fixed)) };
    let c = match found { Some(c) => c, None => exported(profile)? };
    let until = keep_until(c.expires, unix());
    let mut cache = CACHE.lock().unwrap();
    cache.retain(|e| e.0 != profile);
    cache.push((profile.into(), c.clone(), until, files));
    Ok(c)
}
/// `aws configure export-credentials`, which resolves every kind of login the CLI knows.
fn exported(profile: &str) -> std::result::Result<Creds, String> {
    let exe = aws_exe();
    if !cfg!(windows) || !exe.is_file() { return Err("NoCredentialsError".into()) }
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["configure", "export-credentials", "--profile", profile, "--format", "process"]).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); }
    let out = cmd.output().map_err(|_| "NoCredentialsError".to_string())?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).to_lowercase();
        return Err(if said.contains("unable to locate credentials") { "NoCredentialsError" } else if said.contains("profile") && said.contains("could not be found") { "ProfileNotFound" }
                   else if ["token", "expired", "sso", "login", "refresh"].iter().any(|w| said.contains(w)) { "TokenRetrievalError" } else { "CredentialRetrievalError" }.into());
    }
    let v: V = serde_json::from_slice(&out.stdout).map_err(|_| "CredentialRetrievalError".to_string())?;
    let (key, secret) = (s(&v["AccessKeyId"]).to_string(), s(&v["SecretAccessKey"]).to_string());
    if key.is_empty() || secret.is_empty() { return Err("CredentialRetrievalError".into()) }
    Ok(Creds { key, secret, token: s(&v["SessionToken"]).to_string(), expires: v["Expiration"].as_str().and_then(iso_time) })
}
/// An ISO 8601 UTC time such as 2026-12-20T10:00:00Z or +00:00, as seconds since the epoch.
pub fn iso_time(t: &str) -> Option<f64> {
    let b = t.as_bytes();
    if b.len() < 19 { return None }
    let n = |i: usize, w: usize| t.get(i..i + w)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 2)?, n(8, 2)?, n(11, 2)?, n(14, 2)?, n(17, 2)?);
    let days = crate::provider::days_from_civil(y, mo, d);
    Some((days * 86400 + h * 3600 + mi * 60 + se) as f64)
}
/// The exception boto3 raises for an AWS error reply: the modeled exception's own name, else ClientError.
pub fn error_name(r: &crate::catalog::Got) -> String {
    let code = code_of(r);
    const MODELED: [&str; 9] = ["AccessDeniedException", "ValidationException", "ThrottlingException", "InternalServerException", "ResourceNotFoundException",
        "ServiceQuotaExceededException", "ServiceUnavailableException", "ModelTimeoutException", "ModelErrorException"];
    if MODELED.contains(&code.as_str()) { code } else { "ClientError".into() }
}
/// The AWS error code of a reply: x-amzn-errortype, or __type / code in the body.
pub fn code_of(r: &crate::catalog::Got) -> String {
    let head = r.header("x-amzn-errortype").unwrap_or_default();
    let mut code = head.split(':').next().unwrap_or("").trim().to_string();
    if code.is_empty() {
        let v: V = serde_json::from_slice(&r.body).unwrap_or(V::Null);
        code = py_or(&[&v["__type"], &v["code"], &v["Code"]]).as_str().unwrap_or("").to_string();
    }
    code.rsplit('#').next().unwrap_or("").to_string()
}
/// Whether boto3.Session(profile_name=profile) finds the profile: a [profile X] (or [default]) in ~/.aws/config, or a [X] in ~/.aws/credentials.
pub fn profile_exists(profile: &str) -> bool {
    if cfg!(test) { return own(profile).is_some() }
    config_section(profile).is_some() || section(&read_ini(&file("credentials", "AWS_SHARED_CREDENTIALS_FILE")), profile).is_some()
}
