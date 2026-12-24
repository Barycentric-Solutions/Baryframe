//! Running a command in the guest: Machine.execute, the runner it sends, and what a model is told about both. No VM:
//! the client is a Bash script that stands in for ssh, and QEMU is a shell that waits to be told how to end.
use super::*;
use std::cell::{Cell, RefCell};

thread_local! {
    static HEAD_START: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static NVIDIA_SMI: RefCell<Option<Option<PathBuf>>> = const { RefCell::new(None) };
}
/// How much of the host deadline has already passed, so that a test need not wait out limit + 12 seconds.
pub(super) fn head_start() -> Duration { HEAD_START.with(Cell::get) }
/// What the search for nvidia-smi finds: None leaves the real search alone.
pub(super) fn found() -> Option<Option<PathBuf>> { NVIDIA_SMI.with(|f| f.borrow().clone()) }

/// test_benchmark.py::test_output_cuts_nul_and_guest_worker_contract: the host's cut at 20,000 bytes and NUL removal.
/// The expected strings are what workspace.preview returns.
#[test]
fn test_output_cuts_nul_and_guest_worker_contract() {
    let cut = preview(&[vec![b'H'; 10005], vec![b'M'; 500], vec![b'T'; 10005]].concat());
    assert!(cut.contains("\n[Host output cut at 20000 bytes.]\n"));
    assert!(cut.starts_with(&"H".repeat(10000)));
    assert!(cut.ends_with(&"T".repeat(10000)));
    assert!(!cut.contains('M'));
    assert_eq!(preview(b"ab\x00cd"), "abcd\n[NUL bytes removed.]\n");
    assert_eq!(preview(&vec![b'x'; 20000]), "x".repeat(20000));
    assert_eq!(preview(&vec![b'x'; 20001]).len(), 20035);
    let nul = preview(&[vec![0u8], vec![b'y'; 20000]].concat());
    assert_eq!(nul.len(), 20056);
    assert!(nul.starts_with("yyyyy") && nul.ends_with("yy\n[NUL bytes removed.]\n"));
    assert_eq!(preview(b"ok\xff\xfe"), "ok\u{fffd}\u{fffd}");
    assert_eq!(preview(b"\xed\xa0\x80"), "\u{fffd}\u{fffd}\u{fffd}");
    assert_eq!(preview(b"\xf0\x9f\x98"), "\u{fffd}");
    assert_eq!(preview(b"a\xc3("), "a\u{fffd}(");
    assert_eq!(preview(b""), "");
    // The runner is ASCII and has its markers.
    assert!(RUNNER_PY.is_ascii());
    for marker in ["FH_GUEST_RC=", "Full output", "Saved prefix", "[Output cut at ", "[shell_file_mb ", "[timeout_s ", "KEEP=4", "PREVIEW=8192"] {
        assert!(RUNNER_PY.contains(marker), "{marker}");
    }
}

/// test_benchmark.py::test_output_cuts_nul_and_guest_worker_contract: the host reads the runner's own exit line as
/// workspace.GUEST_RC.findall(err)[-1] does. The values are what Python returns.
#[test]
fn the_guest_exit_line_is_read_as_python_reads_it() {
    let cases: [(&[u8], Option<i64>); 17] = [
        (b"", None), (b"FH_GUEST_RC=0", Some(0)), (b"FH_GUEST_RC=255\n", Some(255)), (b"FH_GUEST_RC=3\r\n", Some(3)),
        (b"x\nFH_GUEST_RC=7\nFH_GUEST_TIMED_OUT=0\n", Some(7)), (b"xFH_GUEST_RC=7\n", None), (b"FH_GUEST_RC=\n", None),
        (b"FH_GUEST_RC=1x\n", None), (b"FH_GUEST_RC=1\nFH_GUEST_RC=2\n", Some(1)), (b"a\nFH_GUEST_RC=1\n\nFH_GUEST_RC=2", Some(2)),
        (b"FH_GUEST_RC=1\n\n", Some(1)), (b"FH_GUEST_RC=4\r", Some(4)), (b"FH_GUEST_RC=4\r\r\n", None), (b" FH_GUEST_RC=4\n", None),
        (b"FH_GUEST_RC=-1\n", None), (b"\nFH_GUEST_RC=9\nFH_GUEST_RC=x\n", Some(9)), (b"FH_GUEST_RC=5\nwarning\n", Some(5)),
    ];
    for (err, rc) in cases { assert_eq!(guest_rc(err), rc, "{:?}", String::from_utf8_lossy(err)) }
}

/// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does: the numbers and words in the prompt are the ones
/// the runner and the host use.
#[test]
fn test_what_a_model_is_told_is_what_the_harness_does() {
    let number = |name: &str| RUNNER_PY.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).unwrap().trim().parse::<usize>().unwrap();
    assert!(runner().contains("cd /data/project"));
    // Python runs the runner as `python3 -ISc`. The one addition keeps its compiled imports between calls.
    assert_eq!(runner().replace(" -X pycache_prefix=/tmp/.fh-py", ""), format!("cd /data/project || exit 1; exec /usr/bin/python3 -ISc {}", shlex_quote(RUNNER_PY)));
    assert!(RUNNER_PY.contains("['/bin/bash',script.name],stdin=subprocess.DEVNULL"));
    assert!(SYSTEM.contains(&format!("Output past {} KiB is cut in the middle and saved whole to a file the result names", 2 * number("PREVIEW") / 1024)));
    assert!(SYSTEM.contains(&format!("the last {} such files are kept", ["no", "one", "two", "three", "four", "five"][number("KEEP")])));
    assert!(SYSTEM.contains("a new Bash there with no terminal: cd and variables do not carry over, files do."));
    for said in ["stdout=subprocess.PIPE,", "stderr=subprocess.STDOUT,start_new_session=True", "proc.stdout.close()", "os.killpg(proc.pid,signal.SIGTERM)"] {
        assert!(RUNNER_PY.contains(said), "{said}");
    }
    assert!(SYSTEM.contains("A background process outlives its call if the call does not time out and its output goes to a file."));
    assert!(SYSTEM.starts_with("Workspace: Alpine Linux x86_64, /data/project."));
    let tool: V = serde_json::from_str(TOOL_JSON).unwrap();
    assert_eq!(tool["input_schema"]["properties"]["timeout_s"]["maximum"], MAX_TIMEOUT);
    assert_eq!(MAX_TIMEOUT, 3600);
    assert_eq!(SCRIPT_BYTES, 256 * 1024);
}

/// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does: the network note, and the VM it describes.
#[test]
fn the_network_note_says_what_the_vm_has() {
    let folder = std::env::temp_dir().join(format!("bf-guest-note-{}", crate::token_hex(9)));
    let mut machine = Machine::new(folder.clone(), Box::new(|_| {}), Paths { ssh: folder.join("ssh"), runtime: folder.join("runtime") });
    assert_eq!(machine.note().unwrap(), "");
    let web = "The VM has web access through an HTTP proxy on ports 80 and 443 only. Proxy variables are already set.";
    let ports = "Windows can reach guest ports 80, 5000. Servers must listen on 0.0.0.0.";
    let git = "git fetch and git pull from https://example.test/fixture.git work through a fetch-only relay. Pushing is not available.";
    machine.egress = true;
    assert_eq!(machine.note().unwrap(), web);
    machine.ports = vec![(8080, 80), (5001, 5000)];
    machine.git = "https://example.test/fixture.git".into();
    assert_eq!(machine.note().unwrap(), format!("{web} {ports} {git}"));
    assert_eq!(note_for(&folder, false, &machine.ports, "").unwrap(), ports);
    assert_eq!(note_for(&folder, false, &[], &machine.git).unwrap(), git);
    // "No network unless this prompt says otherwise": QEMU restricts the guest, and each way in is bound to Windows loopback.
    assert!(SYSTEM.contains("No network unless this prompt says otherwise."));
    let args = qemu_args(384, 2, 2222, &machine.ports, Path::new("boot.log"), "key", false, None, None);
    let net = args.iter().find(|a| a.starts_with("user,")).unwrap();
    assert_eq!(net, "user,id=n,restrict=on,ipv6=off,hostfwd=tcp:127.0.0.1:2222-10.0.2.15:22,hostfwd=tcp:127.0.0.1:8080-10.0.2.15:80,hostfwd=tcp:127.0.0.1:5001-10.0.2.15:5000");
    assert_eq!(args.iter().filter(|a| *a == "-netdev").count(), 1);
}

/// QEMU for Windows cannot open a path with a letter outside ASCII. An ordinary path is passed as guest.py passes it.
#[test]
fn qemu_is_given_paths_it_can_open() {
    let at = |p: &str, runtime: &str| for_qemu(Path::new(p), Path::new(runtime)).display().to_string().replace('\\', "/");
    let disk = "/apps/bf/data/0a1b/project.raw";
    assert_eq!(at(disk, "/apps/bf/runtime"), disk);
    assert_eq!(at(disk, "/caf\u{e9}/bf/runtime"), disk);
    for top in ["/caf\u{e9}/bf", "/Users/Zo\u{eb}/My apps/bf", "/\u{3a9}"] {
        assert_eq!(at(&format!("{top}/data/0a1b/evidence/set.raw"), &format!("{top}/runtime")), "../data/0a1b/evidence/set.raw");
    }
    // What is given to QEMU names the same file from the folder it runs in.
    let root = std::env::temp_dir().join(format!("bf-guest-path-{}-\u{e9}", crate::token_hex(9)));
    let (project, runtime) = (root.join("data").join("0a1b"), root.join("runtime"));
    for d in [&project, &runtime] { fs::create_dir_all(d).unwrap() }
    fs::write(project.join("project.raw"), "here").unwrap();
    let given = for_qemu(&project.join("project.raw"), &runtime);
    assert!(given.is_relative() && given.to_str().unwrap().is_ascii(), "{given:?}");
    assert_eq!(fs::read_to_string(runtime.join(given)).unwrap(), "here");
    // One VM's key and logs: in TEMP, or in the project when TEMP is such a path.
    let temp = root.join("Zo\u{eb}");
    fs::create_dir(&temp).unwrap();
    let kept = scratch_in(&temp, &project).unwrap();
    assert_eq!((kept.parent(), kept.is_dir(), fs::read_dir(&temp).unwrap().count()), (Some(project.as_path()), true, 0));
    assert!(for_qemu(&kept.join("boot.log"), &runtime).to_str().unwrap().is_ascii());
    let plain = std::env::temp_dir();
    if plain.to_str().unwrap().is_ascii() {
        let usual = scratch_in(&plain, &project).unwrap();
        assert_eq!(usual.parent(), Some(plain.as_path()));
        assert!(usual.file_name().unwrap().to_str().unwrap().starts_with("FreeHand-"));
        fs::remove_dir(usual).unwrap();
    }
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::ledger::{quiet, Session, Shared};
    use std::sync::{Arc, Mutex};

    /// The stand-in ssh. $2 is the command for the guest. It notes what it was asked, and can end the stand-in QEMU.
    const STAND_IN: &str = r#"PATH=/usr/bin:/bin
here=$(dirname "$0")
cmd=$2
die() { printf '%s\n' "$1" > "$here/die.tmp" && mv "$here/die.tmp" "$here/die"; }
if [ "$cmd" = 'touch /tmp/freehand-stop' ]; then echo stop >> "$here/stops"; die 'exit 0'; exit 0; fi
printf '%s' "$cmd" > "$here/cmd"
echo $$ > "$here/pid"
"#;
    /// The command the host really sent, run here as the guest would, with /tmp and the project disk moved aside.
    const GUEST: &str = r#"cmd=${cmd//\/tmp/$here/tmp}
cmd=${cmd//\/data\/project/$here/disk}
exec /bin/sh -c "$cmd"
"#;
    const DROPPED: &str = "[SSH transport failed (exit 255; Alpine Linux guest VM still running). Command state unconfirmed; verify state before retrying.]\n";
    fn stopped(vm: i32, ssh: i32) -> String { format!("[VM exited {vm}; Alpine Linux guest stopped (ssh exit {ssh}). Command state unconfirmed; verify state before retrying.]\n") }
    /// An ssh warning with a Windows path, as the key or known_hosts file would be named.
    const WARNING: &str = r"Warning: Identity file C:\Users\fixture\AppData\Local\Temp\FreeHand-1\id not accessible";

    /// A Machine whose VM is already up, so execute() goes straight to the client.
    struct Fake { m: Machine, dir: PathBuf, said: Arc<Mutex<Vec<String>>> }
    impl Fake {
        fn new(body: &str) -> Fake {
            let dir = std::env::temp_dir().join(format!("bf-guest-shell-{}", crate::token_hex(9)));
            for d in ["tmp", "disk", "vm"] { fs::create_dir_all(dir.join(d)).unwrap(); }
            fs::write(dir.join("ssh"), format!("{STAND_IN}{body}\n")).unwrap();
            let qemu = Command::new("/bin/sh").args(["-c", "while [ -d \"${0%/*}\" ] && [ ! -e \"$0\" ]; do /bin/sleep 0.02; done; . \"$0\""])
                .arg(dir.join("die")).spawn().unwrap();
            let paths = Paths { ssh: dir.join("openssh"), runtime: dir.join("runtime") };
            let said = Arc::new(Mutex::new(vec![]));
            let tell = said.clone();
            let mut m = Machine::new(dir.join("project"), Box::new(move |t| tell.lock().unwrap().push(t.to_string())), paths.clone());
            let mut vm = Guest::new(None, dir.join("vm"), 384, 2, vec![], paths);
            vm.client = vec!["/bin/bash".into(), dir.join("ssh").into()];
            vm.proc = Some(qemu);
            vm.ready = true;
            vm.grace = 5;
            m.vm = Some(vm);
            m.tmp = Some(dir.join("vm"));
            Fake { m, dir, said }
        }
        fn run(&mut self, script: &str, limit: u64) -> (String, i32) { self.m.execute(script, limit, &Stop::new()).unwrap() }
        fn read(&self, name: &str) -> String { fs::read_to_string(self.dir.join(name)).unwrap_or_default() }
        /// The VM is gone and its temporary folder with it.
        fn closed(&self) -> bool { self.m.vm.is_none() && self.m.tmp.is_none() && !self.dir.join("vm").exists() }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            if let Some(p) = self.m.vm.as_mut().and_then(|v| v.proc.as_mut()) { let _ = p.kill(); let _ = p.wait(); }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    /// No such process, or one that has ended and not been reaped yet.
    fn gone(pid: &str) -> bool {
        assert!(pid.trim().parse::<u32>().is_ok(), "no pid: {pid:?}");
        for _ in 0..40 {
            match fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
                Err(_) => return true,
                Ok(t) if t.rsplit(") ").next().is_some_and(|s| s.starts_with(['Z', 'X'])) => return true,
                Ok(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
        false
    }

    /// Replies scripted ahead, one per step.
    struct Scripted { stop: Stop, replies: Vec<(Vec<V>, V, String)> }
    impl crate::turn::Client for Scripted {
        fn stop(&self) -> Stop { self.stop.clone() }
        fn call(&mut self, _: &str, _: &[V], _: &mut dyn FnMut(&str), _: bool) -> Result<(Vec<V>, V, String)> { Ok(self.replies.remove(0)) }
        fn limit(&self) -> u64 { 300000 }
    }
    /// One reply with a shell call per input, then "done".
    fn calls_then_done(inputs: Vec<V>) -> Scripted {
        let calls = inputs.into_iter().enumerate().map(|(i, input)| json!({"type": "tool_use", "id": format!("c{i}"), "name": "shell", "input": input})).collect();
        Scripted { stop: Stop::new(), replies: vec![(calls, json!({}), "tool_use".into()), (vec![text("done")], json!({}), "end_turn".into())] }
    }
    fn session(dir: &Path) -> Shared { Arc::new(Mutex::new(Session::open(&dir.join(format!("chat-{}.jsonl", crate::token_hex(6))), quiet()).unwrap())) }
    fn turn_run(sess: &Shared, client: &mut Scripted, mode: &str, wait: u64, execute: &mut crate::turn::Execute) -> Result<()> {
        crate::turn::run(sess, client, crate::turn::Run { model: "fixture".into(), prompt: "check".into(), steps: 8, wait, mode: mode.into(), session_compact: true,
                                                         scheduled: None, mark: V::Null, execute: Box::new(|s: &str, l: u64, st: &Stop| execute(s, l, st)), actions: vec![] })
    }
    /// The tool results of the first step.
    fn results(sess: &Shared) -> Vec<V> { arr(&sess.lock().unwrap().messages[2]["content"]).to_vec() }

    /// test_benchmark.py::test_exact_exit_codes_and_strict_contract
    #[test]
    fn test_exact_exit_codes_and_strict_contract() {
        let codes = [0, 1, 2, 124, 143, 139, 153];
        let mut f = Fake::new(GUEST);
        for mode in ["normal", "strict"] {
            let sess = session(&f.dir);
            let mut client = calls_then_done(codes.iter().map(|c| json!({"script": format!("exit {c}")})).collect());
            let mut seen = vec![];
            turn_run(&sess, &mut client, mode, 60, &mut |script, limit, stop| { seen.push(script.to_string()); f.m.execute(script, limit, stop) }).unwrap();
            let results = results(&sess);
            assert_eq!(results.len(), codes.len());
            for ((rc, result), script) in codes.iter().zip(&results).zip(&seen) {
                let said = if mode == "strict" { format!("Exit {rc} [strict]\n") } else { format!("Exit {rc}\n") };
                assert!(s(&result["content"]).starts_with(&said), "{mode} {rc}: {}", result["content"]);
                assert_eq!(result["is_error"], *rc != 0);
                assert_eq!(script.starts_with(STRICT), mode == "strict");
            }
        }
        // Strict mode accepts exact 256 KiB scripts and refuses 256 KiB + 1 byte or NUL.
        let sess = session(&f.dir);
        let exact = "#".repeat(SCRIPT_BYTES - 8) + "\necho OK";
        assert_eq!(exact.len(), SCRIPT_BYTES);
        let too_long = "x".repeat(SCRIPT_BYTES + 1);
        // Two bytes each, so the limit counts bytes and not characters.
        let wide = "\u{e9}".repeat(SCRIPT_BYTES / 2 + 1);
        let inputs = [exact.as_str(), &too_long, "echo \0bad", &wide].iter().map(|s| json!({"script": s})).collect();
        let mut ran = 0;
        turn_run(&sess, &mut calls_then_done(inputs), "strict", 60, &mut |script, limit, stop| { ran += 1; f.m.execute(script, limit, stop) }).unwrap();
        let results = results(&sess);
        assert_eq!((s(&results[0]["content"]), &results[0]["is_error"]), ("Exit 0 [strict]\nOK\n", &json!(false)));
        for refused in &results[1..] {
            assert_eq!((s(&refused["content"]), &refused["is_error"]), ("Invalid script or script exceeds 256 KiB.", &json!(true)));
        }
        assert_eq!(ran, 1);
    }

    /// test_redteam.py::test_strict_mode_accepts_exact_256kib_script: the host's own check does not count the prefix,
    /// and what it refuses never reaches the guest.
    #[test]
    fn test_strict_mode_accepts_exact_256kib_script() {
        let mut f = Fake::new(GUEST);
        let exact = "#".repeat(SCRIPT_BYTES - 8) + "\necho OK";
        assert_eq!(f.run(&format!("{STRICT}{exact}"), 60), ("OK\n".into(), 0));
        fs::remove_file(f.dir.join("cmd")).unwrap();
        for bad in [format!("{STRICT}{exact}#"), "x".repeat(SCRIPT_BYTES + 1), "echo \0bad".into()] {
            assert_eq!(f.run(&bad, 60), ("Invalid script or script exceeds 256 KiB.".into(), 2));
        }
        assert!(!f.dir.join("cmd").exists());
    }

    /// test_benchmark.py::test_strict_names_the_failing_line_and_keeps_exit_codes: the same from a script file, as the
    /// guest runs it, through the real runner.
    #[test]
    fn strict_scripts_name_the_line_through_the_guest_runner() {
        let mut f = Fake::new(GUEST);
        assert_eq!(f.run(&format!("{STRICT}echo a\nfalse\necho never"), 30), ("a\n[strict] line 2 exited 1: false\n".into(), 1));
        let (out, rc) = f.run(&format!("{STRICT}seq 1 100000 | head -1"), 30);
        assert_eq!(rc, 141);
        assert!(out.contains("line 1 exited 141 (pipe: 141 0): head -1 \u{b7} 141 is SIGPIPE"), "{out}");
    }

    /// test_benchmark.py::test_independent_vm_death_vs_ssh_drop_vs_guest_exit_255
    #[test]
    fn test_independent_vm_death_vs_ssh_drop_vs_guest_exit_255() {
        // 1. The guest really exits 255 while the VM lives: a plain 255, no SSH failure.
        let mut f = Fake::new("printf 'guest-255\\n'; printf 'FH_GUEST_RC=255\\n' >&2; exit 255");
        assert_eq!(f.run("echo test", 10), ("guest-255\n".into(), 255));
        assert!(f.m.vm.is_some());
        let mut f = Fake::new(GUEST);
        assert_eq!(f.run("echo guest-255; exit 255", 10), ("guest-255\n".into(), 255));
        assert!(f.m.vm.is_some());
        // 2 and 3. The transport drops: empty or partial output, and ssh's Windows paths stay on the host.
        for (printed, body) in [("", ""), ("partial line\\n", "partial line\n"), ("partial", "partial\n")] {
            let mut f = Fake::new(&format!("printf '{printed}'; printf '%s\\n' '{WARNING}' >&2; exit 255"));
            let (out, rc) = f.run("echo test", 10);
            assert_eq!((out.clone(), rc), (format!("{body}{DROPPED}"), 255));
            assert!(!out.contains(":\\") && !out.contains("AppData"));
            assert!(f.m.vm.is_some());
        }
        // 4. QEMU dies with partial output: said so, the VM closed, never 0.
        let mut f = Fake::new("printf 'before crash'; die 'kill -9 $$'; /bin/sleep 0.6; exit 0");
        assert_eq!(f.run("echo test", 10), (format!("before crash\n{}", stopped(-9, 0)), 255));
        assert!(f.closed());
        // 5. QEMU dies while ssh is still waiting: the wait ends at once, not at the deadline.
        let mut f = Fake::new("printf 'halfway\\n'; die 'exit 1'; /bin/sleep 0.6; exit 255");
        assert_eq!(f.run("echo test", 600), (format!("halfway\n{}", stopped(1, 255)), 255));
        assert!(f.closed());
        let mut f = Fake::new("printf 'halfway\\n'; die 'exit 1'; exec /bin/sleep 30");
        let began = Instant::now();
        // ssh had to be killed, so its own status is the signal, as Popen.returncode has it.
        assert_eq!(f.run("echo test", 600), (format!("halfway\n{}", stopped(1, -9)), -9));
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
        assert!(f.closed() && gone(&f.read("pid")));
    }

    /// test_benchmark.py::test_independent_vm_death_vs_ssh_drop_vs_guest_exit_255: the liveness helpers.
    #[test]
    fn liveness_tells_running_from_exited() {
        let mut f = Fake::new("exit 0");
        let mut unready = Guest::new(Some(f.dir.join("project.raw")), f.dir.clone(), 384, 2, vec![], f.m.paths.clone());
        assert!(!unready.alive());
        assert_eq!(unready.exit_code(), None);
        assert_eq!(f.m.liveness(), "running");
        assert!(f.m.running());
        let vm = f.m.vm.as_mut().unwrap();
        assert!(vm.alive());
        vm.ready = false;
        assert!(!vm.alive());
        assert_eq!(f.m.liveness(), "starting");
        let vm = f.m.vm.as_mut().unwrap();
        vm.ready = true;
        fs::write(f.dir.join("die"), "exit 137\n").unwrap();
        assert!(wait_for(vm.proc.as_mut().unwrap(), Duration::from_secs(5)).is_some());
        assert!(!vm.alive());
        assert_eq!(vm.exit_code(), Some(137));
        assert_eq!(f.m.liveness(), "exited");
        f.m.close().unwrap();
        assert_eq!(f.m.liveness(), "stopped");
    }

    /// test_regressions.py::test_vm_death_ssh_drop_and_native_gone_exit_codes: the VM and SSH halves.
    #[test]
    fn test_vm_death_ssh_drop_and_native_gone_exit_codes() {
        let mut f = Fake::new(r"printf 'partial\n'; printf '%s' 'C:\Users\secret\id: fail' >&2; exit 255");
        let (out, rc) = f.run("echo hi", 10);
        assert_eq!(rc, 255);
        assert!(out.contains("partial\n[SSH transport failed"), "{out}");
        assert!(!out.contains(":\\"));
        let mut f = Fake::new("printf 'half'; die 'kill -9 $$'; /bin/sleep 0.6; exit 255");
        let (out, rc) = f.run("echo hi", 10);
        assert_eq!(rc, 255);
        assert!(out.contains("[VM exited -9; Alpine Linux guest stopped"), "{out}");
        assert!(f.closed());
    }

    /// test_redteam.py::test_ssh_stderr_never_leaks_windows_path: a warning from ssh beside a command that worked.
    #[test]
    fn test_ssh_stderr_never_leaks_windows_path() {
        let mut f = Fake::new(&format!("printf '%s\\n' '{WARNING}' >&2\n{GUEST}"));
        let (out, rc) = f.run("echo hi", 10);
        assert!(!out.contains(":\\") && !out.contains("AppData"), "{out}");
        assert_eq!((out, rc), ("hi\n".into(), 0));
    }

    /// test_regressions.py::test_host_deadline_closes_vm_and_records_reason
    #[test]
    fn test_host_deadline_closes_vm_and_records_reason() {
        let mut f = Fake::new("exec /bin/sleep 30");
        // limit 1 gives a deadline of 13 seconds; 12 of them are taken as already gone.
        HEAD_START.with(|h| h.set(Duration::from_secs(12)));
        let sess = session(&f.dir);
        let began = Instant::now();
        let ended = turn_run(&sess, &mut calls_then_done(vec![json!({"script": "true"})]), "normal", 1, &mut |s, l, st| f.m.execute(s, l, st));
        let took = began.elapsed();
        assert_eq!(ended, Err(Fail::Timeout("Shell deadline exceeded.".into())));
        assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(5), "{took:?}");
        assert!(f.closed());
        assert_eq!(f.read("stops"), "stop\n");
        assert!(gone(&f.read("pid")));
        let again = Session::open(&sess.lock().unwrap().path.clone(), quiet()).unwrap();
        assert_eq!(again.messages.last().unwrap()["content"][0]["content"],
                   "[Host deadline exceeded. Action started; side effects unconfirmed. Do not blindly replay; verify state first.]");
        assert_eq!(again.events.iter().find(|e| e["kind"] == "ended").unwrap()["value"], "Shell deadline exceeded.");
    }

    /// workspace.Machine.execute: the except path closes the VM, and close() says when the disk was not unmounted cleanly.
    /// Python raises that in place of the deadline error. Here the owner is told both, and the model still hears of the deadline.
    #[test]
        fn a_dirty_stop_after_the_deadline_is_reported() {
        let mut f = Fake::new("exec /bin/sleep 30");
        // A serial log without FREEHAND_STOPPED.
        fs::write(f.dir.join("vm").join("boot.log"), "booted\n").unwrap();
        HEAD_START.with(|h| h.set(Duration::from_secs(12)));
        let ended = f.m.execute("true", 1, &Stop::new());
        assert!(f.closed());
        assert_eq!(ended, Err(Fail::Timeout("Shell deadline exceeded. Guest stopped before confirming a clean unmount. Disk will be checked next boot.".into())));
    }

    /// workspace.Machine.execute: Python starts the client outside its except path, so the VM stays up when it cannot start.
    #[test]
        fn a_client_that_cannot_start_leaves_the_vm_up() {
        let mut f = Fake::new("exit 0");
        let vm = f.m.vm.as_mut().unwrap();
        vm.client = vec![f.dir.join("absent").into()];
        vm.grace = 0;
        assert!(f.m.execute("true", 10, &Stop::new()).is_err());
        assert!(f.m.vm.is_some());
    }

    /// workspace.Machine.execute: Stop ends a running command and the VM with it.
    #[test]
    fn stop_ends_a_running_command_and_closes_the_vm() {
        let mut f = Fake::new("exec /bin/sleep 30");
        let stop = Stop::new();
        let pressed = stop.clone();
        let presser = thread::spawn(move || { thread::sleep(Duration::from_millis(400)); pressed.set(); });
        let began = Instant::now();
        assert_eq!(f.m.execute("true", 600, &stop), Err(Fail::Stopped));
        presser.join().unwrap();
        assert!(began.elapsed() < Duration::from_secs(8));
        assert!(f.closed() && gone(&f.read("pid")));
        // Stop that is already set runs nothing and leaves the VM up.
        let mut f = Fake::new("exit 0");
        assert_eq!(f.m.execute("true", 10, &stop), Err(Fail::Stopped));
        assert!(f.m.vm.is_some() && !f.dir.join("cmd").exists());
    }

    /// test_policy.py::test_shell_timeout_ceiling_and_truncation_wrapper: the command is fixed, the script goes on stdin.
    #[test]
    fn test_shell_timeout_ceiling_and_truncation_wrapper() {
        let mut f = Fake::new("cat > \"$here/stdin\"; printf ok; printf 'FH_GUEST_RC=0\\n' >&2; exit 0");
        for (asked, limit) in [(1800, 1800), (99999, 3600), (0, 1)] {
            assert_eq!(f.run("echo hi", asked), ("ok".into(), 0));
            let cmd = f.read("cmd");
            assert!(cmd.is_ascii());
            assert!(!cmd.contains("echo hi"));
            assert_eq!(cmd, format!("{} {limit} 16", runner()));
            assert_eq!(f.read("stdin"), "echo hi");
        }
        f.m.file_mb = 3;
        f.run("true", 10);
        assert_eq!(f.read("cmd"), format!("{} 10 3", runner()));
        // The project's network setup goes ahead of it, only for a VM booted with it.
        let repo = "https://example.test/fixture.git";
        let vm = f.m.vm.as_mut().unwrap();
        vm.egress = true;
        vm.git = repo.into();
        f.run("true", 10);
        assert_eq!(f.read("cmd"), format!("{}{}{} 10 3", crate::egress::ENV, crate::gitrelay::environment(repo), runner()));
        assert_eq!(f.said.lock().unwrap().last().map(String::as_str), Some("Running Bash"));
    }

    /// test_redteam.py::test_timeout_line_absent_on_early_self_signal
    #[test]
    fn test_timeout_line_absent_on_early_self_signal() {
        let mut f = Fake::new(GUEST);
        for _ in 0..2 {
            assert_eq!(f.run("sleep 0.4; kill -TERM $$", 1), ("Terminated\n".into(), 143));
        }
    }

    /// test_redteam.py::test_timeout_line_absent_on_early_ulimit_sigxfsz
    #[test]
    fn test_timeout_line_absent_on_early_ulimit_sigxfsz() {
        let mut f = Fake::new(GUEST);
        f.m.file_mb = 1;
        let (out, rc) = f.run("sleep 0.35; dd if=/dev/zero of=big bs=1M count=20 2>&1", 1);
        assert_eq!(rc, 153, "{out}");
        assert!(out.ends_with("[shell_file_mb 1 MiB reached]\n"), "{out}");
        assert!(!out.contains("[timeout_s 1 reached]"), "{out}");
    }

    /// test_redteam.py::test_timeout_kills_foreground_child_processes
    #[test]
    fn test_timeout_kills_foreground_child_processes() {
        let mut f = Fake::new(GUEST);
        // One child ignores TERM and outlives its shell until the KILL; one stays in the foreground.
        let (out, rc) = f.run("bash -c 'trap \"\" TERM; echo $$ > stubborn; exec sleep 20' &\n\
                               python3 -c \"import os,time; open('child','w').write(str(os.getpid())); time.sleep(20)\"", 1);
        assert_eq!(rc, 143, "{out}");
        assert!(out.ends_with("[timeout_s 1 reached]\n"), "{out}");
        for name in ["disk/child", "disk/stubborn"] { assert!(gone(&f.read(name)), "{name} survived") }
    }

    /// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does: a new Bash in the project folder for each call,
    /// no terminal and nothing on stdin.
    #[test]
    fn each_call_is_a_new_bash_with_no_terminal() {
        let mut f = Fake::new(GUEST);
        let disk = f.dir.join("disk");
        assert_eq!(f.run("[ -t 0 ] || [ -t 1 ] || [ -t 2 ] || echo no terminal; cat; echo \"read $?\"; [ -n \"$BASH_VERSION\" ] && echo bash", 10),
                   ("no terminal\nread 0\nbash\n".into(), 0));
        assert_eq!(f.run("mkdir sub; cd sub; LOCAL=1; export SHARED=2; echo kept > ../kept", 10), (String::new(), 0));
        assert_eq!(f.run("pwd; echo \"${LOCAL-unset} ${SHARED-unset}\"; cat kept", 10), (format!("{}\nunset unset\nkept\n", disk.display()), 0));
    }

    /// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does: what a background process needs to outlive its
    /// call, and the exit codes of a call that runs out of time.
    #[test]
    fn a_background_process_outlives_a_call_only_as_the_prompt_says() {
        let mut f = Fake::new(GUEST);
        let wait = "for i in $(seq 100); do [ -e go ] && break; sleep 0.05; done";
        // Output to a file, call in time: it runs on.
        assert_eq!(f.run(&format!("({wait}; echo ran > quiet) > log 2>&1 &"), 10), (String::new(), 0));
        assert_eq!(f.run("touch go; sleep 0.4; cat quiet", 10), ("ran\n".into(), 0));
        // Output to the call's own pipe: writing after the call has ended kills it.
        assert_eq!(f.run("(sleep 0.4; echo tick; echo ran > loud) &", 10), (String::new(), 0));
        assert_eq!(f.run("sleep 0.8; test ! -e loud && echo gone", 10), ("gone\n".into(), 0));
        // The call times out: the process group goes, file or no file.
        assert_eq!(f.run("sleep 20 > log 2>&1 & echo $! > late; printf hi; sleep 5", 1), ("hi\nTerminated\n[timeout_s 1 reached]\n".into(), 143));
        assert!(gone(&f.read("disk/late")));
        // A script that traps TERM and ends well still failed to finish.
        assert_eq!(f.run("trap 'exit 0' TERM; printf hi; sleep 10 & wait", 1), ("hi\n[timeout_s 1 reached]\n".into(), 124));
    }

    /// test_matrix.py::test_what_a_model_is_told_is_what_the_harness_does: output past 16 KiB is cut and saved whole,
    /// the last four such files are kept, and the runner's two limits are named.
    #[test]
    fn long_output_is_cut_saved_and_only_four_are_kept() {
        let mut f = Fake::new(GUEST);
        let tmp = f.dir.join("tmp");
        let kept = || fs::read_dir(&tmp).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("fh-out.")).count();
        let print = |n: usize| format!("head -c {n} /dev/zero | tr '\\0' x");
        assert_eq!(f.run(&print(16384), 10), ("x".repeat(16384), 0));
        assert_eq!(kept(), 0);
        let mut first = PathBuf::new();
        for i in 0..5 {
            let (out, rc) = f.run(&print(16385), 10);
            assert_eq!(rc, 0);
            let half = "x".repeat(8192);
            let name = out.strip_prefix(&format!("{half}\n[Full output: ")).and_then(|r| r.strip_suffix(&format!(" (1 lines, 16385 bytes)]\n{half}"))).expect("cut marker");
            assert!(Path::new(name).starts_with(&tmp));
            assert_eq!(fs::metadata(name).unwrap().len(), 16385);
            if i == 0 { first = name.into() }
        }
        assert_eq!(kept(), 4);
        assert!(!first.exists());
        f.m.file_mb = 1;
        let (out, rc) = f.run("python3 -c 'print(\"x\"*1200000)'", 20);
        assert_eq!(rc, 0);
        assert!(out.contains("[Saved prefix: "), "cut marker");
        assert!(out.contains(" (1 lines, 1200001 bytes)]\n"), "byte count");
        assert!(out.ends_with("x\n[shell_file_mb 1 MiB reached]\n[Output cut at 1048576 bytes.]\n"), "notes");
    }

    /// The host's own cut applies to whatever the client hands back.
    #[test]
    fn what_the_client_returns_is_cut_at_20000_bytes() {
        let mut f = Fake::new("head -c 25000 /dev/zero | tr '\\0' x; printf 'FH_GUEST_RC=0\\n' >&2; exit 0");
        let (out, rc) = f.run("true", 10);
        let half = "x".repeat(10000);
        assert_eq!((out, rc), (format!("{half}\n[Host output cut at 20000 bytes.]\n{half}"), 0));
    }

    /// A program the test process never holds open for writing, so that running it cannot fail as busy.
    fn program(path: &Path, body: &str) {
        let mut c = Command::new("/bin/sh").args(["-c", "cat > \"$0\" && chmod 700 \"$0\""]).arg(path).stdin(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(format!("#!/bin/sh\nPATH=/usr/bin:/bin\n{body}\n").as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
    }
    fn nvidia(found: Option<PathBuf>) { NVIDIA_SMI.with(|f| *f.borrow_mut() = Some(found)) }

    /// test_wiring.py::test_gpu_probe_inspection_and_require_gpu_fail_early: the guest part.
    #[test]
    fn test_gpu_probe_inspection_and_require_gpu_fail_early() {
        let mut f = Fake::new("exit 0");
        // Start with no VM, so a start that got past the check would have to boot one.
        f.m.close().unwrap();
        f.said.lock().unwrap().clear();
        let smi = f.dir.join("nvidia-smi");
        program(&smi, "printf '%s\\n' \"$@\" > \"$0.args\"\nprintf 'NVIDIA GeForce RTX 4090, 24564\\nNVIDIA RTX A4000, 16376\\n'");
        nvidia(Some(smi.clone()));
        let note = "NVIDIA GeForce RTX 4090 (24564 MiB), NVIDIA RTX A4000 (16376 MiB)";
        assert_eq!(probe_gpu(), note);
        assert_eq!(f.read("nvidia-smi.args"), "--query-gpu=name,memory.total\n--format=csv,noheader,nounits\n");
        let backend = "cpu-only: QEMU+WHPX does not support Windows GPU passthrough";
        assert_eq!(format_gpu(false), format!("Host GPU: {note}\nGuest backend: {backend}\nrequire_gpu: off"));
        assert!(format_gpu(true).ends_with("\nrequire_gpu: on"));
        // The default is CPU only and does not fail.
        assert!(!f.m.require_gpu);
        f.m.check_gpu().unwrap();
        // require_gpu fails before any VM, never falling back to the CPU without saying so.
        f.m.require_gpu = true;
        let refused = |note: &str| format!("Project requires GPU (require_gpu=on), but guest backend is {backend}. Host GPU: {note}. Disable with /set require_gpu off to run on CPU.");
        assert_eq!(f.m.start(), Err(Fail::Error(refused(note))));
        assert_eq!(f.m.execute("train", 10, &Stop::new()), Err(Fail::Error(refused(note))));
        assert!(f.m.vm.is_none() && f.m.tmp.is_none());
        assert!(f.said.lock().unwrap().is_empty());
        nvidia(None);
        assert_eq!(probe_gpu(), "none detected (nvidia-smi not found)");
        assert_eq!(f.m.start(), Err(Fail::Error(refused("none detected (nvidia-smi not found)"))));
    }

    /// test_wiring.py::test_gpu_probe_inspection_and_require_gpu_fail_early: what nvidia-smi prints, fails with or never says.
    #[test]
    fn the_gpu_probe_reads_nvidia_smi_as_python_does() {
        let f = Fake::new("exit 0");
        let smi = |name: &str, body: &str| { let p = f.dir.join(name); program(&p, body); nvidia(Some(p)); probe_gpu() };
        assert_eq!(smi("odd", "printf 'no comma\\n , 5\\nFixture A, [N/A]\\nFixture B, 0\\n Fixture C ,  8192.9 \\n'"), "Fixture A, Fixture B, Fixture C (8192 MiB)");
        assert_eq!(smi("empty", "exit 0"), "none detected");
        assert_eq!(smi("failed", "echo 'Fixture, 1'; exit 9"), "none detected");
        nvidia(Some(f.dir.join("absent")));
        assert_eq!(probe_gpu(), "none detected (nvidia-smi unavailable)");
        // The probe gives up after 5 seconds.
        let began = Instant::now();
        assert_eq!(smi("hangs", "exec sleep 30"), "none detected (nvidia-smi unavailable)");
        assert!(began.elapsed() >= Duration::from_secs(4) && began.elapsed() < Duration::from_secs(15));
    }
}
