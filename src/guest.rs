//! guest.py: the private VM and the one way into it, an SSH session that runs shell_guest.py.

/// SHA-256 (FIPS 180-4). No crate for it is vendored.
const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2];
/// hashlib.sha256 that takes its input in pieces, for files too large to hold.
#[derive(Clone)]
pub struct Sha256 { h: [u32; 8], buf: Vec<u8>, len: u64 }
impl Default for Sha256 { fn default() -> Self { Sha256 { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buf: Vec::with_capacity(64), len: 0 } } }
impl Sha256 {
    pub fn new() -> Sha256 { Sha256::default() }
    fn block(h: &mut [u32; 8], chunk: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 { w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]) }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let t1 = hh.wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25)).wrapping_add((e & f) ^ (!e & g)).wrapping_add(K256[i]).wrapping_add(w[i]);
            let t2 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22)).wrapping_add((a & b) ^ (a & c) ^ (b & c));
            hh = g; g = f; f = e; e = d.wrapping_add(t1); d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) { *x = x.wrapping_add(y) }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.buf.is_empty() {
            let take = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() < 64 { return }
            let b = std::mem::take(&mut self.buf);
            Self::block(&mut self.h, &b);
        }
        let whole = data.len() / 64 * 64;
        for c in data[..whole].chunks(64) { Self::block(&mut self.h, c) }
        self.buf.extend_from_slice(&data[whole..]);
    }
    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len.wrapping_mul(8);
        let mut tail = std::mem::take(&mut self.buf);
        tail.push(0x80);
        while tail.len() % 64 != 56 { tail.push(0) }
        tail.extend_from_slice(&bits.to_be_bytes());
        for c in tail.chunks(64) { Self::block(&mut self.h, c) }
        let mut out = [0u8; 32];
        for i in 0..8 { out[4 * i..4 * i + 4].copy_from_slice(&self.h[i].to_be_bytes()) }
        out
    }
    pub fn hex(self) -> String { self.finish().iter().map(|b| format!("{b:02x}")).collect() }
}
pub fn sha256(data: &[u8]) -> [u8; 32] { let mut h = Sha256::new(); h.update(data); h.finish() }
/// hashlib.file_digest(f, 'sha256').hexdigest()
pub fn sha256_file(p: &Path) -> io::Result<String> {
    let mut f = fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop { let n = f.read(&mut buf)?; if n == 0 { break } h.update(&buf[..n]) }
    Ok(h.hex())
}
pub fn sha256_hex(data: &[u8]) -> String { sha256(data).iter().map(|b| format!("{b:02x}")).collect() }

// ---- guest.py ----
use crate::{prompt::*, *};
use std::{ffi::OsString, fs, io::{self, Read, Write}, net::TcpListener, path::{Path, PathBuf}, process::{Child, Command, ExitStatus, Stdio},
          sync::mpsc, thread, time::{Duration, Instant}};

/// Where the Windows tools live: %SystemRoot%\System32\OpenSSH and the app's runtime folder. The tests point both at fakes.
#[derive(Clone)]
pub struct Paths { pub ssh: PathBuf, pub runtime: PathBuf }
impl Paths {
    pub fn installed(root: &Path) -> Paths {
        let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        Paths { ssh: sys.join("System32").join("OpenSSH"), runtime: root.join("runtime") }
    }
}
pub fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); }
    cmd
}
/// Only these variables reach QEMU and SSH, and PATH is the System32 folder.
pub fn environment(ssh: &Path) -> Vec<(OsString, OsString)> {
    const KEEP: [&str; 10] = ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "SYSTEMDRIVE", "COMSPEC", "PROGRAMDATA"];
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(k, _)| KEEP.contains(&k.to_string_lossy().to_uppercase().as_str())).collect();
    env.push(("PATH".into(), ssh.parent().unwrap_or(ssh).as_os_str().to_owned()));
    env
}
fn command(exe: impl AsRef<std::ffi::OsStr>, env: &[(OsString, OsString)]) -> Command {
    let mut c = Command::new(exe);
    c.env_clear().envs(env.iter().cloned());
    hidden(&mut c);
    c
}
pub fn free_port() -> io::Result<u16> { Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port()) }
/// HOST_KEY: the key the guest prints on its serial log. The log can end halfway through a key, so whitespace must follow it.
pub fn host_key(log: &[u8]) -> Option<String> {
    let tag = b"FREEHAND_HOST ssh-ed25519 ";
    let b64 = |c: u8| c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'=';
    let mut from = 0;
    while let Some(at) = log[from..].windows(tag.len()).position(|w| w == tag) {
        let start = from + at + tag.len();
        let end = start + log[start..].iter().take_while(|c| b64(**c)).count();
        if end > start && end < log.len() && b" \t\n\r\x0b\x0c".contains(&log[end]) { return Some(String::from_utf8_lossy(&log[start..end]).into()) }
        from = from + at + 1;
    }
    None
}
/// QEMU for Windows keeps its arguments as UTF-8 but opens files with the ANSI calls, so a letter outside ASCII in a path fails.
/// It runs in runtime\, beside data\, so a path relative to there leaves out the folders above both. Other paths stay as they are.
fn for_qemu(path: &Path, runtime: &Path) -> PathBuf {
    if path.to_string_lossy().is_ascii() { return path.into() }
    let (to, from): (Vec<_>, Vec<_>) = (path.components().collect(), runtime.components().collect());
    let same = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    if same == 0 { return path.into() }
    from[same..].iter().map(|_| std::path::Component::ParentDir).chain(to[same..].iter().copied()).collect()
}
/// Where QEMU runs: in runtime\, or, if data\ is elsewhere and a path from there still has such a letter, beside one of its other files.
/// None if one has it from each of these folders, and then QEMU cannot open it.
pub(crate) fn qemu_folder(runtime: &Path, files: &[&Path]) -> Option<PathBuf> {
    let fits = |from: &Path| files.iter().copied().chain([runtime]).all(|p| for_qemu(p, from).to_string_lossy().is_ascii());
    [Some(runtime)].into_iter().chain(files.iter().map(|p| p.parent())).flatten().find(|from| fits(from)).map(PathBuf::from)
}
/// A new folder for one VM's key, logs and archives: in TEMP, or in the project when TEMP has a letter QEMU cannot open.
pub fn scratch(project: &Path) -> io::Result<PathBuf> { scratch_in(&std::env::temp_dir(), project) }
fn scratch_in(temp: &Path, project: &Path) -> io::Result<PathBuf> {
    let p = if temp.to_string_lossy().is_ascii() { temp } else { project }.join(format!("FreeHand-{}", token_hex(6)));
    fs::create_dir(&p)?;
    Ok(p)
}
/// One virtio disk the guest identifies by serial, never by its position.
pub fn drive(path: &str, serial: &str, readonly: bool) -> Vec<String> {
    vec!["-drive".into(), format!("file={},format=raw,if=none,id={serial}{}", path.replace(',', ",,"), if readonly { ",readonly=on" } else { "" }),
         "-device".into(), format!("virtio-blk-pci,drive={serial},serial={serial}")]
}
pub fn qemu_args(ram: i64, cpus: i64, port: u16, ports: &[(i64, i64)], log: &Path, key: &str, fresh: bool, disk: Option<&Path>, inodes: Option<u64>) -> Vec<String> {
    let mut a: Vec<String> = ["-L", "share", "-nodefaults", "-no-user-config", "-machine", "q35", "-accel", "whpx", "-cpu", "Nehalem"].map(String::from).into();
    a.extend(["-m".into(), ram.to_string(), "-smp".into(), cpus.to_string()]);
    a.extend(["-display", "none", "-monitor", "none", "-no-reboot"].map(String::from));
    // Ingress is loopback only: each pair maps a Windows 127.0.0.1 port to one guest port.
    let fwd: String = ports.iter().map(|(h, g)| format!(",hostfwd=tcp:127.0.0.1:{h}-10.0.2.15:{g}")).collect();
    a.extend(["-netdev".into(), format!("user,id=n,restrict=on,ipv6=off,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22{fwd}"),
              "-device".into(), "virtio-net-pci,netdev=n,romfile=".into(), "-device".into(), "virtio-rng-pci".into(),
              "-serial".into(), format!("file:{}", log.display().to_string().replace(',', ",,")), "-kernel".into(), "vmlinuz-virt".into(),
              "-initrd".into(), "init.gz".into(), "-append".into(), format!("console=ttyS0 quiet panic=1 freehand_key={key}{}{}", if fresh { " freehand_new" } else { "" },
                  inodes.map_or(String::new(), |n| format!(" freehand_inodes={n}")))]);
    if let Some(d) = disk { a.extend(drive(&d.display().to_string(), "fh-project", false)) }
    a
}
/// read_text(errors='replace'): lossy text with universal newlines.
pub fn read_text(p: &Path) -> String { String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).replace("\r\n", "\n").replace('\r', "\n") }
fn tail(t: &str, n: usize) -> String { let c: Vec<char> = t.chars().collect(); c[c.len().saturating_sub(n)..].iter().collect() }
pub(crate) fn wait_for(child: &mut Child, d: Duration) -> Option<ExitStatus> {
    let until = Instant::now() + d;
    loop {
        if let Ok(Some(s)) = child.try_wait() { return Some(s) }
        if Instant::now() >= until { return None }
        thread::sleep(Duration::from_millis(20));
    }
}
/// Popen.returncode: the exit code, or minus the signal on Unix.
pub fn code(s: ExitStatus) -> i32 {
    #[cfg(unix)]
    { use std::os::unix::process::ExitStatusExt; if let Some(sig) = s.signal() { return -sig } }
    s.code().unwrap_or(-1)
}
/// An exit code as Windows and Python show it: 3221225477 for an access violation, not a negative number. On Unix a negative
/// number is the signal that ended the process.
pub fn shown(rc: i32) -> i64 { if cfg!(windows) { i64::from(rc as u32) } else { i64::from(rc) } }
fn collect(mut r: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> { thread::spawn(move || { let mut b = vec![]; let _ = r.read_to_end(&mut b); b }) }

#[cfg(windows)]
pub fn reparse(p: &Path) -> bool { use std::os::windows::fs::MetadataExt; fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & 1024 != 0) }
#[cfg(not(windows))]
pub fn reparse(p: &Path) -> bool { fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) }
/// A new sparse file of exactly size bytes. Never reuses an existing file.
pub fn sparse(path: &Path, size: u64) -> Result<()> {
    let f = fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| Fail::Error(e.to_string()))?;
    #[cfg(windows)]
    crate::windows::set_sparse(&f)?;
    f.set_len(size).map_err(|e| Fail::Error(e.to_string()))
}
/// guest.DISK, 4 GiB. Only tests lower it: the machine that runs them may cap file sizes.
pub static DISK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(4 * 1024 * 1024 * 1024);

pub struct Guest {
    pub disk: Option<PathBuf>, pub tmp: PathBuf, pub ram: i64, pub cpus: i64, pub ports: Vec<(i64, i64)>,
    /// Seconds to wait for a clean guest shutdown.
    pub grace: u64,
    pub paths: Paths, pub env: Vec<(OsString, OsString)>, pub client: Vec<OsString>,
    pub proc: Option<Child>, pub ready: bool, pub keep: Option<Child>, pub log: PathBuf, pub err: PathBuf,
    /// The read-only tool image. Machine sets ram to tools_ram with it, as Guest(tools=True) does.
    pub tools: bool,
    /// Read-only evidence images as (name, path). QEMU opens them read-only and the guest sees read-only disks.
    pub evidence: Vec<(String, PathBuf)>,
    /// A new, empty evidence image that this boot formats and fills. Only evidence::build sets it.
    pub build: Option<PathBuf>, pub inodes: u64,
    /// Isolation the user chose for this project. Defaults are fully isolated.
    pub egress: bool, pub git: String,
    pub proxy: Option<crate::egress::Server>, pub relay: Option<crate::egress::Server>,
}
/// Guest.boot's tool pack check. The pack is opened and read before the digest it must match, so a missing pack is the
/// fault that is named. Either file that cannot be read is named with its path, as Python's open() and read_text() do.
fn tool_pack(runtime: &Path) -> Result<()> {
    let named = |path: &Path| { let path = path.to_path_buf(); move |x: io::Error| Fail::Error(format!("{x}: '{}'", path.display())) };
    let pack = runtime.join("cli.sqfs");
    let have = sha256_file(&pack).map_err(named(&pack))?;
    let digest = runtime.parent().unwrap_or(Path::new(".")).join("source").join("cli.sha256");
    if have != fs::read_to_string(&digest).map_err(named(&digest))?.trim() { return err("Tool image integrity check failed.") }
    Ok(())
}
impl Guest {
    pub fn new(disk: Option<PathBuf>, tmp: PathBuf, ram: i64, cpus: i64, ports: Vec<(i64, i64)>, paths: Paths) -> Guest {
        let env = environment(&paths.ssh);
        Guest { disk, log: tmp.join("boot.log"), err: tmp.join("error.log"), tmp, ram, cpus, ports, grace: 14, paths, env, client: vec![], proc: None, ready: false, keep: None,
                tools: false, evidence: vec![], build: None, inodes: 0, egress: false, git: String::new(), proxy: None, relay: None }
    }
    pub fn boot(&mut self) -> Result<()> {
        let e = |x: io::Error| Fail::Error(x.to_string());
        let key = self.tmp.join("id");
        let st = command(self.paths.ssh.join("ssh-keygen.exe"), &self.env).args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(&key)
            .stdin(Stdio::null()).status().map_err(e)?;
        if !st.success() { return err(format!("ssh-keygen returned non-zero exit status {}.", shown(code(st)))) }
        let public = fs::read_to_string(key.with_extension("pub")).map_err(e)?.split_whitespace().nth(1).unwrap_or("").to_string();
        let p = free_port().map_err(e)?;
        let known = self.tmp.join("known_hosts");
        let posix = known.display().to_string().replace('\\', "/");
        let mut client: Vec<OsString> = vec![self.paths.ssh.join("ssh.exe").into(), "-F".into(), "none".into(), "-i".into(), key.clone().into(), "-p".into(), p.to_string().into()];
        for o in ["BatchMode=yes", "IdentitiesOnly=yes", "StrictHostKeyChecking=yes", "GlobalKnownHostsFile=none", &format!("UserKnownHostsFile=\"{posix}\""),
                  "ConnectTimeout=5", "ExitOnForwardFailure=yes", "ForwardAgent=no", "EscapeChar=none"] { client.push("-o".into()); client.push(o.into()) }
        self.client = client;
        let mut fresh = false;
        if let Some(disk) = &self.disk {
            let parent = disk.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(parent).map_err(e)?;
            if reparse(parent) { return err("Expected a private project directory.") }
            fresh = !disk.exists();
            let size = DISK.load(std::sync::atomic::Ordering::Relaxed);
            if fresh { sparse(disk, size)? }
            if reparse(disk) || fs::metadata(disk).map(|m| m.len()).unwrap_or(0) != size { return err("Invalid project disk") }
        }
        let files: Vec<&Path> = [&self.disk, &self.build].into_iter().flatten().chain(self.evidence.iter().map(|e| &e.1)).chain([&self.log]).map(PathBuf::as_path).collect();
        let from = qemu_folder(&self.paths.runtime, &files).unwrap_or_else(|| self.paths.runtime.clone());
        let at = |p: &Path| for_qemu(p, &from);
        // What it finds by its name alone in runtime\.
        let own = |name: &str| if from == self.paths.runtime { name.to_string() } else { at(&self.paths.runtime.join(name)).display().to_string() };
        let mut args = qemu_args(self.ram, self.cpus, p, &self.ports, &at(&self.log), &public, fresh, self.disk.as_deref().map(at).as_deref(), self.build.as_ref().map(|_| self.inodes));
        for a in args.iter_mut().filter(|a| ["share", "vmlinuz-virt", "init.gz"].contains(&a.as_str())) { *a = own(a) }
        if self.tools {
            tool_pack(&self.paths.runtime)?;
            args.extend(drive(&own("cli.sqfs"), "fh-cli", true));
        }
        for (name, image) in &self.evidence {
            if !crate::evidence::name_ok(name) { return err("Invalid evidence set name.") }
            args.extend(drive(&at(image).display().to_string(), &format!("ev-{name}"), true));
        }
        if let Some(b) = &self.build { args.extend(drive(&at(b).display().to_string(), "fh-evbuild", false)) }
        let errf = fs::File::create(&self.err).map_err(e)?;
        self.proc = Some(command(self.paths.runtime.join("qemu-system-x86_64.exe"), &self.env).args(&args).current_dir(&from)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(errf).spawn().map_err(e)?);
        for _ in 0..240 {
            thread::sleep(Duration::from_millis(150));
            if self.exit_code().is_some() { break }
            if !self.log.exists() { continue }
            if let Some(k) = host_key(&fs::read(&self.log).unwrap_or_default()) {
                fs::write(&known, format!("[127.0.0.1]:{p} ssh-ed25519 {k}\n")).map_err(e)?;
                self.ready = true;
                let mut tunnel: Vec<String> = vec![];
                if self.egress {
                    let proxy = crate::egress::start().map_err(e)?;
                    tunnel.extend(["-R".into(), format!("127.0.0.1:{}:127.0.0.1:{}", crate::egress::GUEST_PORT, proxy.port)]);
                    self.proxy = Some(proxy);
                }
                if !self.git.is_empty() {
                    let relay = crate::gitrelay::start(&self.git).map_err(Fail::Error)?;
                    tunnel.extend(["-R".into(), format!("127.0.0.1:{}:127.0.0.1:{}", crate::gitrelay::GUEST_PORT, relay.port)]);
                    self.relay = Some(relay);
                }
                self.keep = Some(command(&self.client[0], &self.env).args(&self.client[1..]).args(&tunnel).args(["worker@127.0.0.1", "cat >/dev/null"])
                    .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(e)?);
                // The tunnels open a moment after that connection starts. Wait, so the first command can use them.
                for spec in tunnel.iter().skip(1).step_by(2) {
                    let inside = spec.split(':').nth(1).unwrap_or("").to_string();
                    let mut open = false;
                    for _ in 0..40 {
                        if let Some(rc) = self.tunnel_exit() { return err(format!("VM tunnel exited {}.", shown(rc))) }
                        if matches!(self.run(&format!("bash -c 'exec 3<>/dev/tcp/127.0.0.1/{inside}'"), Duration::from_secs(8)), Ok((0, _, _))) { open = true; break }
                        thread::sleep(Duration::from_millis(250));
                    }
                    if !open { return err("A network tunnel into the VM did not open.") }
                }
                return Ok(());
            }
        }
        let why = self.exit_code().map_or("QEMU boot timed out. ".to_string(), |rc| format!("QEMU exited {}. ", shown(rc)));
        err(why + &tail(&read_text(&self.err), 800) + &if self.log.exists() { tail(&read_text(&self.log), 1100) } else { String::new() })
    }
    pub fn exit_code(&mut self) -> Option<i32> { self.proc.as_mut().and_then(|p| p.try_wait().ok().flatten()).map(code) }
    pub fn tunnel_exit(&mut self) -> Option<i32> { self.keep.as_mut().and_then(|p| p.try_wait().ok().flatten()).map(code) }
    pub fn alive(&mut self) -> bool { self.ready && self.proc.is_some() && self.exit_code().is_none() }
    /// The client's argv for one guest command, with the scrubbed environment. The caller wires its streams.
    pub fn ssh(&self, cmd: &str) -> Command { self.ssh_with(&[], cmd) }
    /// ssh() with more client options ahead of the destination, as cli.run_cli adds its one tunnel.
    pub fn ssh_with(&self, options: &[String], cmd: &str) -> Command {
        let mut c = command(&self.client[0], &self.env);
        c.args(&self.client[1..]).args(options).args(["worker@127.0.0.1", cmd]);
        c
    }
    pub fn spawn(&self, cmd: &str) -> io::Result<Child> { self.ssh(cmd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() }
    /// subprocess.run(..., capture_output=True, timeout=...): (exit code, stdout, stderr), or a timeout after killing it.
    pub fn run(&self, cmd: &str, timeout: Duration) -> Result<(i32, Vec<u8>, Vec<u8>)> { self.run_input(cmd, Stdio::null(), timeout) }
    /// run() with stdin from a file, as Machine.seed passes the archive.
    pub fn run_input(&self, cmd: &str, input: impl Into<Stdio>, timeout: Duration) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut p = self.ssh(cmd).stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| Fail::Error(e.to_string()))?;
        let (out, er) = (collect(p.stdout.take().unwrap()), collect(p.stderr.take().unwrap()));
        let Some(st) = wait_for(&mut p, timeout) else {
            let _ = p.kill(); let _ = p.wait();
            return err(format!("Command timed out after {} seconds", timeout.as_secs()));
        };
        Ok((code(st), out.join().unwrap_or_default(), er.join().unwrap_or_default()))
    }
    pub fn close(&mut self) -> Result<()> {
        if let Some(mut s) = self.proxy.take() { s.stop() }
        if let Some(mut s) = self.relay.take() { s.stop() }
        if let Some(mut k) = self.keep.take() {
            drop(k.stdin.take());
            if wait_for(&mut k, Duration::from_secs(2)).is_none() { let _ = k.kill(); let _ = k.wait(); }
        }
        if self.proc.is_none() || self.exit_code().is_some() { return Ok(()) }
        if self.ready { let _ = self.run("touch /tmp/freehand-stop", Duration::from_secs(8)); }
        let proc = self.proc.as_mut().unwrap();
        if wait_for(proc, Duration::from_secs(self.grace)).is_none() {
            let _ = proc.kill(); let _ = proc.wait();
            eprintln!("Guest did not shut down cleanly. Filesystem check required.");
        }
        if self.log.exists() && !fs::read(&self.log).unwrap_or_default().windows(16).any(|w| w == b"FREEHAND_STOPPED") {
            return err("Guest stopped before confirming a clean unmount. Disk will be checked next boot.");
        }
        Ok(())
    }
}

// ---- workspace.py: the VM's lifetime and the one shell tool ----
pub fn shlex_quote(t: &str) -> String {
    if t.is_empty() { return "''".into() }
    if t.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) { return t.into() }
    format!("'{}'", t.replace('\'', "'\"'\"'"))
}
pub const RUNNER_PY: &str = include_str!("assets/shell_guest.py");
/// The guest image has no compiled modules. Without a place to keep them, every call spends 200 ms compiling the runner's imports.
pub(crate) const PYTHON: &str = "/usr/bin/python3 -X pycache_prefix=/tmp/.fh-py -ISc";
pub fn runner() -> String { format!("cd /data/project || exit 1; exec {PYTHON} {}", shlex_quote(RUNNER_PY)) }
pub fn preview(raw: &[u8]) -> String {
    let mut raw = raw.to_vec();
    if raw.len() > 20000 { let mut c = raw[..10000].to_vec(); c.extend_from_slice(b"\n[Host output cut at 20000 bytes.]\n"); c.extend_from_slice(&raw[raw.len() - 10000..]); raw = c }
    if raw.contains(&0) { raw.retain(|b| *b != 0); raw.extend_from_slice(b"\n[NUL bytes removed.]\n") }
    String::from_utf8_lossy(&raw).into_owned()
}
/// GUEST_RC.findall(err)[-1]: the runner's own exit line, read with the regex's consuming newlines.
pub fn guest_rc(err: &[u8]) -> Option<i64> {
    let key = b"FH_GUEST_RC=";
    let (mut pos, mut last) = (0, None);
    while pos <= err.len() {
        let mut found = None;
        for s in pos..=err.len() {
            let body = if s == 0 && err.starts_with(key) { Some(key.len()) } else if s < err.len() && err[s] == b'\n' && err[s + 1..].starts_with(key) { Some(s + 1 + key.len()) } else { None };
            let Some(b) = body else { continue };
            let d = err[b..].iter().take_while(|c| c.is_ascii_digit()).count();
            if d == 0 { continue }
            let mut e = b + d;
            if e < err.len() && err[e] == b'\r' { e += 1 }
            let end = if e < err.len() && err[e] == b'\n' { Some(e + 1) } else if e == err.len() || (e + 1 == err.len() && err[e] == b'\n') { Some(e) } else { None };
            if let Some(end) = end { found = Some((b, b + d, end)); break }
        }
        let Some((a, z, end)) = found else { break };
        last = Some(std::str::from_utf8(&err[a..z]).ok().and_then(|t| t.parse().ok()).unwrap_or(i64::MAX));
        pos = if end > pos { end } else { pos + 1 };
    }
    last
}
/// The project's evidence records. Never silently detach existing evidence or boot against a partial set.
pub fn inventory(folder: &Path) -> Result<Vec<V>> {
    if crate::features::present("evidence") { return crate::evidence::records(folder) }
    if fs::symlink_metadata(folder.join("evidence")).is_ok() { return err("This project requires the evidence capability.") }
    Ok(vec![])
}
pub const GPU_BACKEND: &str = "cpu-only: QEMU+WHPX does not support Windows GPU passthrough";
fn which(name: &str) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(found) = ported_guest_shell::found() { return found }
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".bat", ".cmd", ""] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?).flat_map(|d| exts.iter().map(move |x| d.join(format!("{name}{x}")))).find(|p| p.is_file())
}
/// Host-only GPU note via nvidia-smi. Never shown to a model.
pub fn probe_gpu() -> String {
    let Some(exe) = which("nvidia-smi") else { return "none detected (nvidia-smi not found)".into() };
    let mut c = Command::new(exe);
    hidden(&mut c).args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped());
    let Ok(mut p) = c.spawn() else { return "none detected (nvidia-smi unavailable)".into() };
    let out = collect(p.stdout.take().unwrap());
    match wait_for(&mut p, Duration::from_secs(5)) {
        None => { let _ = p.kill(); let _ = p.wait(); "none detected (nvidia-smi unavailable)".into() }
        Some(s) if !s.success() => "none detected".into(),
        Some(_) => {
            let text = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
            let gpus: Vec<String> = text.lines().filter_map(|l| {
                let (n, m) = l.split_once(',')?;
                let (n, m) = (n.trim(), m.trim());
                if n.is_empty() { return None }
                let vram = m.parse::<f64>().map(|v| v as i64).unwrap_or(0);
                Some(if vram != 0 { format!("{n} ({vram} MiB)") } else { n.to_string() })
            }).collect();
            if gpus.is_empty() { "none detected".into() } else { gpus.join(", ") }
        }
    }
}
pub fn format_gpu(required: bool) -> String { format!("Host GPU: {}\nGuest backend: {GPU_BACKEND}\nrequire_gpu: {}", probe_gpu(), if required { "on" } else { "off" }) }

pub fn gpu_check(require_gpu: bool) -> Result<()> {
    if !require_gpu { return Ok(()) }
    err(format!("Project requires GPU (require_gpu=on), but guest backend is {GPU_BACKEND}. Host GPU: {}. Disable with /set require_gpu off to run on CPU.", probe_gpu()))
}
pub fn note_for(folder: &Path, egress: bool, ports: &[(i64, i64)], git: &str) -> Result<String> {
    let mut parts = vec![];
    if egress { parts.push("The VM has web access through an HTTP proxy on ports 80 and 443 only. Proxy variables are already set.".to_string()) }
    if !ports.is_empty() { parts.push(format!("Windows can reach guest ports {}. Servers must listen on 0.0.0.0.", ports.iter().map(|p| p.1.to_string()).collect::<Vec<_>>().join(", "))) }
    if !git.is_empty() { parts.push(format!("git fetch and git pull from {git} work through a fetch-only relay. Pushing is not available.")) }
    // Validate evidence integrity fail-closed without naming the sets in the system prompt, so its digest and cache stay put.
    inventory(folder)?;
    Ok(parts.join(" "))
}
/// workspace.manifest_check: both interpolated values are validated by evidence::read_record.
pub fn manifest_check(r: &V) -> String { crate::evidence::manifest_check(r) }
pub type StatusFn = Box<dyn Fn(&str) + Send>;
pub struct Machine {
    pub folder: PathBuf, pub status: StatusFn, pub tmp: Option<PathBuf>, pub vm: Option<Guest>, pub paths: Paths,
    /// The app fills these from Settings. They are read at each VM start.
    pub ram: i64, pub tools_ram: i64, pub cpus: i64, pub egress: bool, pub ports: Vec<(i64, i64)>, pub git: String, pub file_mb: i64, pub require_gpu: bool,
    pub resting: bool,
    /// Whether vm is set, for a window that must not wait on the lock a running command holds.
    pub awake: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The evidence records this boot mounted.
    pub mounted: Vec<V>,
}
impl Machine {
    pub fn new(folder: PathBuf, status: StatusFn, paths: Paths) -> Machine {
        Machine { folder, status, tmp: None, vm: None, paths, ram: 384, tools_ram: 896, cpus: 2, egress: false, ports: vec![], git: String::new(), file_mb: 16, require_gpu: false,
                  resting: false, awake: Default::default(), mounted: vec![] }
    }
    pub fn check_gpu(&self) -> Result<()> { gpu_check(self.require_gpu) }
    /// What the model should know about this project's network. Empty when fully isolated.
    pub fn note(&self) -> Result<String> { note_for(&self.folder, self.egress, &self.ports, &self.git) }
    /// Human/session summary of mounted read-only evidence sets, kept outside the system prompt.
    pub fn evidence_note(&self) -> Result<String> {
        let sets: Vec<String> = inventory(&self.folder)?.iter().map(|r| format!("/evidence/{}", s(&r["name"]))).collect();
        Ok(if sets.is_empty() { String::new() } else { format!("Read-only evidence: {}. Each holds files/ and MANIFEST.sha256.", sets.join(", ")) })
    }
    pub fn running(&mut self) -> bool { self.vm.as_mut().is_some_and(|vm| vm.alive() && vm.tunnel_exit().is_none()) }
    pub fn start(&mut self) -> Result<()> { self.start_with(false, None).map(|_| ()) }
    /// Boot, or reuse the running VM when it has the same tool image and evidence sets. With verify, the host also checks that set's image first.
    pub fn start_with(&mut self, tools: bool, verify: Option<&str>) -> Result<Option<V>> {
        self.check_gpu()?;
        let sets = inventory(&self.folder)?;
        let mut target = None;
        if let Some(v) = verify {
            target = sets.iter().find(|r| s(&r["name"]) == v).cloned();
            if target.is_none() { return err(format!("No evidence set named {v}.")) }
        }
        let names: Vec<&str> = sets.iter().map(|r| s(&r["name"])).collect();
        if self.running() && self.vm.as_ref().is_some_and(|vm| vm.tools == tools && vm.evidence.iter().map(|(n, _)| n.as_str()).eq(names.iter().copied())) {
            if let Some(t) = &target { crate::evidence::verify_host(&self.folder, t)?; }
            if sets != self.mounted { return err("Evidence records changed while the VM was running. Check the files and restart the VM.") }
            return Ok(target);
        }
        self.close()?;
        (self.status)("Booting private VM");
        let attached = if sets.is_empty() { vec![] } else { crate::evidence::attach(&self.folder, &sets)? };
        let tmp = scratch(&self.folder).map_err(|e| Fail::Error(e.to_string()))?;
        self.tmp = Some(tmp.clone());
        let mut vm = Guest::new(Some(self.folder.join("project.raw")), tmp, if tools { self.tools_ram } else { self.ram }, self.cpus, self.ports.clone(), self.paths.clone());
        vm.tools = tools; vm.egress = self.egress; vm.git = self.git.clone(); vm.evidence = attached.clone();
        self.vm = Some(vm);
        self.awake.store(true, std::sync::atomic::Ordering::SeqCst);
        // Each evidence set must be mounted read-only and be unwritable for the worker.
        let mut checks = String::new();
        for r in &sets {
            let n = s(&r["name"]);
            checks += &format!(" && test ! -w /evidence/{n} && grep -q \" /evidence/{n} ext4 ro,\" /proc/mounts && ( {} )", manifest_check(r));
        }
        let vm = self.vm.as_mut().unwrap();
        let checked = vm.boot().and_then(|_| {
            let probe = format!("cd /data/project && test \"$(id -u)\" != 0 && test -w . && test ! -w /etc && test -z \"$(/sbin/ip route | grep ^default)\"{}{checks}",
                                if attached.is_empty() { "" } else { " && test ! -w /evidence" });
            let (rc, _, stderr) = vm.run(&probe, Duration::from_secs(12))?;
            if rc == 0 { return Ok(()) }
            let why = vm.exit_code().map_or(String::new(), |rc| format!("QEMU VM exited {}. ", shown(rc)));
            err(format!("Guest integrity checks failed. {why}{}", cut(&String::from_utf8_lossy(&stderr), 200)))
        });
        if let Err(e) = checked { return Err(self.close().err().unwrap_or(e)) }
        self.mounted = sets;
        (self.status)("VM ready");
        Ok(target)
    }
    /// Build a new read-only evidence set in its own VM. The project disk stays closed meanwhile.
    pub fn add_evidence(&mut self, name: &str, source: &Path, status: Option<&dyn Fn(&str)>, protected: &[PathBuf]) -> Result<V> {
        self.close()?;
        let own = |m: &str| (self.status)(m);
        crate::evidence::build(&self.folder, name, source, status.unwrap_or(&own), self.ram, self.cpus, &self.paths, protected)
    }
    /// Host check of the sealed image, then the guest re-hashes every file against the manifest.
    pub fn check_evidence(&mut self, name: &str) -> Result<String> {
        crate::evidence::check_name(name).map_err(Fail::Error)?;
        let tools = self.vm.as_ref().is_some_and(|vm| vm.tools);
        let record = self.start_with(tools, Some(name))?.unwrap_or_default();
        let script = format!("cd /evidence/{name} || exit 1; {}; out=$(mktemp) || exit 1; sha256sum -c MANIFEST.sha256 >\"$out\" 2>&1; rc=$?; \
                              grep -v \": OK$\" \"$out\" | head -n 40; rm -f \"$out\"; exit $rc", manifest_check(&record));
        let (rc, out, er) = self.vm.as_ref().unwrap().run(&script, Duration::from_secs(900))?;
        if rc != 0 {
            let mut both = er; both.extend(out);
            return Ok(format!("Evidence set {name} FAILED its manifest check.\n{}", cut(&String::from_utf8_lossy(&both), 1500)));
        }
        Ok(format!("Evidence set {name} verified. The image and both manifests match their recorded SHA-256 digests. Every listed file matches MANIFEST.sha256."))
    }
    pub fn liveness(&mut self) -> &'static str {
        let Some(vm) = self.vm.as_mut() else { return "stopped" };
        let rc = vm.exit_code();
        if vm.ready && rc.is_none() { "running" } else if rc.is_some() { "exited" } else { "starting" }
    }
    pub fn close(&mut self) -> Result<()> {
        let r = self.vm.as_mut().map_or(Ok(()), |vm| vm.close());
        self.vm = None; self.mounted = vec![];
        self.awake.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(t) = self.tmp.take() { let _ = fs::remove_dir_all(t); }
        r
    }
    /// The one shell tool: the script goes to a fixed guest command on stdin. No host shell or model-supplied argv.
    pub fn execute(&mut self, script: &str, limit: u64, stop: &Stop) -> Result<(String, i32)> {
        if script.strip_prefix(STRICT).unwrap_or(script).len() > SCRIPT_BYTES || script.contains('\0') { return Ok(("Invalid script or script exceeds 256 KiB.".into(), 2)) }
        self.start()?;
        if stop.is_set() { return Err(Fail::Stopped) }
        (self.status)("Running Bash");
        let limit = limit.clamp(1, MAX_TIMEOUT);
        let vmref = self.vm.as_ref().unwrap();
        let mut command = String::new();
        if crate::features::present("egress") && vmref.egress { command += crate::egress::ENV }
        if crate::features::present("gitrelay") && !vmref.git.is_empty() { command += &crate::gitrelay::environment(&vmref.git) }
        command += &format!("{} {limit} {}", runner(), self.file_mb);
        let vm = self.vm.as_mut().unwrap();
        let mut p = vm.spawn(&command).map_err(|e| Fail::Error(e.to_string()))?;
        let mut stdin = p.stdin.take().unwrap();
        let body = script.as_bytes().to_vec();
        thread::spawn(move || { let _ = stdin.write_all(&body); });
        let (tx, rx) = mpsc::channel::<()>();
        let reader = |r: Box<dyn Read + Send>, tx: mpsc::Sender<()>| thread::spawn(move || { let mut r = r; let mut b = vec![]; let _ = r.read_to_end(&mut b); let _ = tx.send(()); b });
        let out = reader(Box::new(p.stdout.take().unwrap()), tx.clone());
        let er = reader(Box::new(p.stderr.take().unwrap()), tx);
        let until = Instant::now() + Duration::from_secs(limit + 12);
        #[cfg(test)]
        let until = until - ported_guest_shell::head_start();
        let mut closed = 0;
        let outcome: Result<()> = loop {
            if stop.is_set() { break Err(Fail::Stopped) }
            if Instant::now() > until { break Err(Fail::Timeout("Shell deadline exceeded.".into())) }
            match rx.recv_timeout(Duration::from_millis(250)) { Ok(()) => closed += 1, Err(mpsc::RecvTimeoutError::Disconnected) => closed = 2, Err(_) => {} }
            if closed >= 2 { if let Some(_) = wait_for(&mut p, Duration::from_millis(250)) { break Ok(()) } }
            let vm = self.vm.as_mut().unwrap();
            if vm.exit_code().is_some() && p.try_wait().ok().flatten().is_none() {
                if wait_for(&mut p, Duration::from_secs(1)).is_none() { let _ = p.kill(); }
                break Ok(());
            }
        };
        if let Err(e) = outcome {
            let _ = p.kill(); let _ = p.wait();
            return Err(match (self.close(), e) {
                (Err(dirty), Fail::Timeout(late)) => Fail::Timeout(format!("{late} {}", dirty.msg())),
                (Err(dirty), _) => dirty,
                (Ok(()), e) => e,
            });
        }
        let rc = p.wait().map(code).unwrap_or(-1);
        let (out, er) = (out.join().unwrap_or_default(), er.join().unwrap_or_default());
        let vm_rc = self.vm.as_mut().unwrap().exit_code();
        let guest = guest_rc(&er);
        let body = preview(&out);
        let sep = if !body.is_empty() && !body.ends_with('\n') { "\n" } else { "" };
        if let Some(vm_rc) = vm_rc {
            self.close()?;
            return Ok((format!("{body}{sep}[VM exited {}; Alpine Linux guest stopped (ssh exit {}). Command state unconfirmed; verify state before retrying.]\n", shown(vm_rc), shown(rc)), if rc != 0 { rc } else { 255 }));
        }
        if rc == 255 && guest != Some(255) {
            return Ok((format!("{body}{sep}[SSH transport failed (exit 255; Alpine Linux guest VM still running). Command state unconfirmed; verify state before retrying.]\n"), 255));
        }
        Ok((body, rc))
    }
}

// ---- workspace.py: Import folder and Export project. Host file operations are only initiated by the user. No model-supplied host paths. ----
pub const SKIP: &[&str] = &[".git", ".aws", ".ssh", ".gnupg", ".azure", ".config", ".env", ".private", "node_modules", ".venv", "venv", "__pycache__", "target", "dist",
    ".terraform", ".kube", ".docker", ".codex", ".claude", ".opencode", "credentials", "credentials.json", ".npmrc", ".netrc", ".pypirc", "id_rsa", "id_ed25519", "freehand.exe", "baryframe.exe"];
pub const SECRET_ENDINGS: &[&str] = &[".pem", ".pfx", ".p12", ".key", ".kdbx", ".dpapi", ".raw", ".jks", ".ppk"];
pub fn ignore(name: &str) -> bool {
    let n = name.to_lowercase();
    SKIP.contains(&n.as_str()) || n.starts_with(".env.") || SECRET_ENDINGS.iter().any(|e| n.ends_with(e))
}
pub const REFUSED: &str = "Choose a project subfolder. Drive roots, your home directory and FreeHand data and runtime folders are excluded.";
/// Path.resolve(): the final path of what exists, else the absolute path.
fn resolve(p: &Path) -> PathBuf { fs::canonicalize(p).or_else(|_| std::path::absolute(p)).unwrap_or_else(|_| p.to_path_buf()) }
/// Path equality as Windows paths compare: case-insensitive there.
fn parts(p: &Path) -> Vec<String> { p.components().map(|c| { let s = c.as_os_str().to_string_lossy(); if cfg!(windows) { s.to_lowercase() } else { s.into_owned() } }).collect() }
fn same(a: &Path, b: &Path) -> bool { parts(a) == parts(b) }
pub(crate) fn within(p: &Path, dir: &Path) -> bool { let (p, d) = (parts(p), parts(dir)); p.len() >= d.len() && p[..d.len()] == d[..] }
fn home() -> Option<PathBuf> { std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from) }
/// workspace._import_paths: the canonical folder and the canonical folders an import may not reach (data and runtime).
/// The same paths serve the picker's check, the scan and its exclusions.
pub fn import_paths(directory: &Path, protected: &[PathBuf]) -> std::result::Result<(PathBuf, Vec<PathBuf>), String> {
    let root = resolve(directory);
    let protected: Vec<PathBuf> = protected.iter().map(|p| resolve(p)).collect();
    if root.parent().is_none() || home().is_some_and(|h| same(&resolve(&h), &root)) || protected.iter().any(|p| within(&root, p)) { return Err(REFUSED.into()) }
    Ok((root, protected))
}
pub fn reparse_point(p: &Path) -> io::Result<bool> {
    let m = fs::symlink_metadata(p)?;
    #[cfg(windows)]
    { use std::os::windows::fs::MetadataExt; Ok(m.file_attributes() & 1024 != 0) }
    #[cfg(not(windows))]
    Ok(m.file_type().is_symlink())
}
#[cfg(windows)]
pub fn links(p: &Path, _: &fs::Metadata) -> io::Result<u64> { crate::windows::links(p).map(u64::from) }
#[cfg(not(windows))]
pub fn links(_: &Path, m: &fs::Metadata) -> io::Result<u64> { use std::os::unix::fs::MetadataExt; Ok(m.nlink()) }
const IMPORT_LIMIT: &str = "Import exceeds 1 GiB or 80,000 files. Choose a smaller folder.";
/// workspace.walk: what an import may copy, as (path, relative POSIX name, is folder), in os.walk's top-down order.
/// Secrets, dependency folders, links, junctions, hard-linked and special files are left out; past 1 GiB or 80,000 files it fails.
/// A folder that cannot be listed is skipped, as os.walk does without onerror.
pub fn walk(directory: &Path, protected: &[PathBuf], f: &mut dyn FnMut(&Path, &str, bool) -> Result<()>) -> Result<()> {
    walk_mode(directory, protected, false, f)
}
/// workspace.walk(..., strict=True): fails closed if any directory cannot be listed or any non-regular file is encountered.
pub fn walk_strict(directory: &Path, protected: &[PathBuf], f: &mut dyn FnMut(&Path, &str, bool) -> Result<()>) -> Result<()> {
    walk_mode(directory, protected, true, f)
}
fn walk_mode(directory: &Path, protected: &[PathBuf], strict: bool, f: &mut dyn FnMut(&Path, &str, bool) -> Result<()>) -> Result<()> {
    let (root, protected) = import_paths(directory, protected).map_err(Fail::Error)?;
    let mut tally = (0u64, 0u64);
    visit(&root, "", &protected, strict, &mut tally, f)
}
fn visit(dir: &Path, rel: &str, protected: &[PathBuf], strict: bool, tally: &mut (u64, u64), f: &mut dyn FnMut(&Path, &str, bool) -> Result<()>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if strict => return err(format!("Cannot read evidence directory {}. {e}", dir.display())),
        Err(_) => return Ok(()),
    };
    let (mut dirs, mut files) = (vec![], vec![]);
    for e in entries {
        let e = match e {
            Ok(e) => e,
            Err(e) if strict => return err(format!("Cannot read evidence directory {}. {e}", dir.display())),
            Err(_) => return Ok(()),
        };
        // DirEntry.is_dir() follows links. A failed check counts as not a folder.
        let is_dir = match e.file_type() { Ok(t) if t.is_symlink() => fs::metadata(e.path()).is_ok_and(|m| m.is_dir()), Ok(t) => t.is_dir(), Err(_) => false };
        if is_dir { dirs.push(e.file_name()) } else { files.push(e.file_name()) }
    }
    let named = |n: &std::ffi::OsStr| n.to_str().map(String::from).ok_or_else(|| Fail::Error(format!("Cannot import {}: the name is not valid Unicode.", dir.join(n).display())));
    let safe = |name: &str| -> Result<bool> {
        let p = dir.join(name);
        // FreeHand's own folder can be imported, but never its keys, sessions, project disks or Windows runtime bundles.
        Ok(!ignore(name) && !protected.iter().any(|q| same(q, &p)) && !reparse_point(&p)?)
    };
    let join = |name: &str| if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
    let mut kept = vec![];
    for d in &dirs { let name = named(d)?; if safe(&name)? { kept.push(name) } }
    for name in &kept { f(&dir.join(name), &join(name), true)? }
    for n in &files {
        let name = named(n)?;
        if !safe(&name)? { continue }
        let p = dir.join(&name);
        let info = fs::metadata(&p)?;
        if links(&p, &info)? > 1 { continue }
        if !info.is_file() {
            if strict { return err(format!("Cannot read evidence file {}.", p.display())) }
            continue
        }
        tally.0 += 1; tally.1 += info.len();
        if tally.1 > 1 << 30 || tally.0 > 80000 { return err(IMPORT_LIMIT) }
        f(&p, &join(&name), false)?;
    }
    for name in &kept { visit(&dir.join(name), &join(name), protected, strict, tally, f)? }
    Ok(())
}
/// os.stat's st_mode as tarfile stores it. On Windows: read-only or not, and execute for .exe, .bat, .cmd and .com paths.
#[cfg(windows)]
fn tar_mode(p: &Path, m: &fs::Metadata) -> u32 {
    let mut mode = if m.permissions().readonly() { 0o444 } else { 0o666 };
    let s = p.as_os_str().to_string_lossy().to_lowercase();
    if let Some(i) = s.rfind('.') { if [".exe", ".bat", ".cmd", ".com"].contains(&&s[i..]) { mode |= 0o111 } }
    mode
}
#[cfg(not(windows))]
fn tar_mode(_: &Path, m: &fs::Metadata) -> u32 { use std::os::unix::fs::PermissionsExt; m.permissions().mode() & 0o7777 }
/// os.stat's float st_mtime: seconds plus nanoseconds * 1e-9.
pub fn mtime(m: &fs::Metadata) -> f64 {
    let t = m.modified().unwrap_or(std::time::UNIX_EPOCH);
    let (sec, nsec) = match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => { let d = e.duration(); if d.subsec_nanos() == 0 { (-(d.as_secs() as i64), 0) } else { (-(d.as_secs() as i64) - 1, 1_000_000_000 - d.subsec_nanos()) } }
    };
    sec as f64 + nsec as f64 * 1e-9
}
/// workspace.copy_in: the files walk() allows, as a tar for the guest's tar. Folders are not stored. Returns how many files.
pub fn copy_in(directory: &Path, protected: &[PathBuf], path: &Path) -> Result<u64> {
    let mut t = crate::archive::TarOut::new(io::BufWriter::new(fs::File::create(path)?));
    let mut count = 0;
    walk(directory, protected, &mut |p, name, folder| {
        if folder { return Ok(()) }
        count += 1;
        let m = fs::metadata(p)?;
        t.add(name, tar_mode(p, &m), m.len(), mtime(&m), &mut fs::File::open(p)?)?;
        Ok(())
    })?;
    t.finish()?;
    Ok(count)
}
/// PureWindowsPath(part).is_reserved() as Python 3.13+ has it (ntpath.isreserved).
pub fn reserved(name: &str) -> bool {
    if name.ends_with(['.', ' ']) { return name != "." && name != ".." }
    if name.chars().any(|c| (c as u32) < 32 || "\"*:<>?|/\\".contains(c)) { return true }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && { let t: Vec<char> = stem.chars().skip(3).collect(); t.len() == 1 && "123456789¹²³".contains(t[0]) })
}
/// The export's name rules for one tar member: PurePosixPath(name), then no absolute path, '..', backslash, colon or NUL,
/// and no part Windows reserves or that ends in a space or dot. None skips it. A name that is not UTF-8 stops the export,
/// as zipfile does when it cannot encode the surrogates tarfile decoded it to.
pub fn exportable(raw: &[u8]) -> Result<Option<String>> {
    if raw.starts_with(b"/") { return Ok(None) }
    let kept: Vec<&[u8]> = raw.split(|&c| c == b'/').filter(|p| !p.is_empty() && *p != b".").collect();
    let bytes = if kept.is_empty() { b".".to_vec() } else { kept.join(&b'/') };
    let name = String::from_utf8_lossy(&bytes).into_owned();
    let parts: Vec<String> = kept.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect();
    if parts.iter().any(|x| x == "..") || name.contains(['\\', ':', '\0']) { return Ok(None) }
    if parts.iter().any(|x| reserved(x) || x.ends_with([' ', '.'])) { return Ok(None) }
    if let Err(e) = std::str::from_utf8(&bytes) {
        // surrogateescape gave each undecodable byte its own surrogate; the encoder names the first run of them.
        let at = e.valid_up_to();
        let pos = std::str::from_utf8(&bytes[..at]).unwrap().chars().count();
        let mut run = 0;
        let mut i = at;
        while i < bytes.len() { match std::str::from_utf8(&bytes[i..]) { Err(e) if e.valid_up_to() == 0 => { let n = e.error_len().unwrap_or(bytes.len() - i); run += n; i += n } _ => break } }
        return err(if run == 1 { format!("'utf-8' codec can't encode character '\\udc{:02x}' in position {pos}: surrogates not allowed", bytes[at]) }
                   else { format!("'utf-8' codec can't encode characters in position {pos}-{}: surrogates not allowed", pos + run - 1) });
    }
    Ok(Some(name))
}
const EXPORT_LIMIT: &str = "Export exceeds 1 GiB or 80,000 files.";
/// The body of Machine.export: tar members from the guest into a new ZIP, then the tail of the stream and the client's exit.
fn zip_from(stdout: impl Read, path: &Path, child: &std::sync::Mutex<Child>) -> Result<u64> {
    let out = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut z = crate::archive::Zip::new(io::BufWriter::new(out));
    let mut tar = crate::archive::TarIn::new(stdout);
    let r = (|| -> Result<u64> {
        let (mut size, mut count) = (0u64, 0u64);
        let mut buf = vec![0u8; 65536];
        while let Some(m) = tar.next()? {
            if !m.isfile() { continue }
            let Some(name) = exportable(&m.name)? else { continue };
            size += m.size; count += 1;
            if size > 1 << 30 || count > 80000 { return err(EXPORT_LIMIT) }
            z.begin(&name)?;
            loop { let n = tar.read(&mut buf)?; if n == 0 { break } z.write(&buf[..n])? }
            z.end()?;
        }
        let mut rest = tar.into_inner();
        let mut got = 0;
        while got < buf.len() { let n = rest.read(&mut buf[got..])?; if n == 0 { break } got += n }
        let until = Instant::now() + Duration::from_secs(10);
        let rc = loop {
            if let Some(st) = child.lock().unwrap().try_wait()? { break code(st) }
            if Instant::now() >= until { return err("Command timed out after 10 seconds") }
            thread::sleep(Duration::from_millis(20));
        };
        drop(rest);
        if rc != 0 { return err("Export was incomplete.") }
        Ok(count)
    })();
    // Like the with-blocks: an entry being written is closed, and the archive gets its directory, whatever stopped the loop.
    let closed = z.close();
    let n = r?;
    closed?;
    Ok(n)
}
impl Machine {
    /// Machine.seed: the folder's files into the empty project disk, unpacked by the guest's tar.
    pub fn seed(&mut self, source: &Path, protected: &[PathBuf]) -> Result<u64> {
        self.start()?;
        let archive = self.tmp.clone().unwrap_or_default().join("project.tar");
        let n = copy_in(source, protected, &archive)?;
        let input = fs::File::open(&archive)?;
        let (rc, _, stderr) = self.vm.as_ref().unwrap().run_input("cd /data/project && test -z \"$(ls -A)\" && tar -xf - && sync", input, Duration::from_secs(180))?;
        let _ = fs::remove_file(&archive);
        if rc != 0 { return err(format!("Import failed. {}", cut(&String::from_utf8_lossy(&stderr), 200))) }
        Ok(n)
    }
    /// Machine.export: the guest supplies only bytes, read as a tar stream into a new ZIP. Nothing from the guest is unpacked on Windows.
    /// The client is killed after 180 seconds.
    pub fn export(&mut self, path: &Path) -> Result<u64> {
        self.start()?;
        let mut child = self.vm.as_ref().unwrap().ssh("cd /data/project && tar -cf - .").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdout = child.stdout.take().unwrap();
        let child = std::sync::Arc::new(std::sync::Mutex::new(child));
        let (cancel, timer) = mpsc::channel::<()>();
        let killer = { let child = child.clone(); thread::spawn(move || if timer.recv_timeout(Duration::from_secs(180)) == Err(mpsc::RecvTimeoutError::Timeout) { let _ = child.lock().unwrap().kill(); }) };
        let r = zip_from(stdout, path, &child);
        let _ = cancel.send(());
        let _ = killer.join();
        let mut c = child.lock().unwrap();
        if c.try_wait().ok().flatten().is_none() { let _ = c.kill(); let _ = c.wait(); }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// How long a VM start, a shell call and a stop take on this computer. A measurement: it prints times, and fails only when a
    /// command does. BF_CLI_VM_ROOT names a folder that holds runtime\.
    #[test]
    #[ignore = "boots the VM; set BF_CLI_VM_ROOT"]
    fn guest_times() {
        let root = PathBuf::from(std::env::var("BF_CLI_VM_ROOT").expect("BF_CLI_VM_ROOT"));
        let folder = std::env::temp_dir().join(format!("bf-times-{}", token_hex(6)));
        fs::create_dir_all(&folder).unwrap();
        let mut m = Machine::new(folder.clone(), Box::new(|_| {}), Paths::installed(&root));
        let stop = Stop::new();
        fn times(name: &str, n: usize, gap: u64, f: &mut dyn FnMut()) {
            let mut all: Vec<u128> = (0..n).map(|_| { thread::sleep(Duration::from_millis(gap)); let t = Instant::now(); f(); t.elapsed().as_millis() }).collect();
            all.sort();
            println!("{name}: median {} ms, {} to {}, {n} runs", all[n / 2], all[0], all[n - 1]);
        }
        for round in ["with a new disk", "again", "once more"] {
            times(&format!("VM start {round}"), 1, 0, &mut || m.start().unwrap());
            let mut call = |script: &str| assert_eq!(m.execute(script, 120, &stop).unwrap().1, 0);
            times("first call", 1, 0, &mut || call("true"));
            times("call, one after another", 20, 0, &mut || call("true"));
            times("call, a second apart", 10, 1000, &mut || call("true"));
            let vm = m.vm.as_ref().unwrap();
            let run = |cmd: &str| assert_eq!(vm.run(cmd, Duration::from_secs(20)).unwrap().0, 0);
            times("  of which a connection", 10, 200, &mut || run("true"));
            times("  and Python", 10, 200, &mut || run(&format!("{PYTHON} pass")));
            times("  with the runner's imports", 10, 200, &mut || run(&format!("{PYTHON} 'import os, resource, select, signal, subprocess, sys, tempfile, time'")));
            times("VM stop", 1, 0, &mut || m.close().unwrap());
        }
        let _ = fs::remove_dir_all(&folder);
    }
    /// guest.py Guest.boot with tools: a missing pack is named with its path before its digest is read; a missing digest
    /// is named too; a pack that does not match is refused; a matching one passes.
    #[test]
    fn the_tool_pack_is_checked_and_a_missing_file_is_named() {
        let root = std::env::temp_dir().join(format!("bf-guest-pack-{}", crate::token_hex(9)));
        let runtime = root.join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        let said = tool_pack(&runtime).unwrap_err().msg();
        assert!(said.ends_with(&format!(": '{}'", runtime.join("cli.sqfs").display())), "{said}");
        fs::write(runtime.join("cli.sqfs"), b"pack").unwrap();
        let said = tool_pack(&runtime).unwrap_err().msg();
        assert!(said.ends_with(&format!(": '{}'", root.join("source").join("cli.sha256").display())), "{said}");
        fs::create_dir_all(root.join("source")).unwrap();
        fs::write(root.join("source").join("cli.sha256"), "0".repeat(64)).unwrap();
        assert_eq!(tool_pack(&runtime).unwrap_err().msg(), "Tool image integrity check failed.");
        fs::write(root.join("source").join("cli.sha256"), format!("{}\n", sha256_file(&runtime.join("cli.sqfs")).unwrap())).unwrap();
        assert!(tool_pack(&runtime).is_ok());
        let _ = fs::remove_dir_all(&root);
    }
}
#[cfg(test)]
#[path = "ported/guest_shell.rs"]
mod ported_guest_shell;
#[cfg(test)]
#[path = "ported/guest_more.rs"]
mod ported_guest_more;
