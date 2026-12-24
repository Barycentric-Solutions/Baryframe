//! model.STRICT: what strict mode puts ahead of a script, run by a real Bash as the guest runs it.
use super::*;

/// test_benchmark.py::test_strict_prefix_is_single_line_and_ifs_independent
#[test]
fn test_strict_prefix_is_single_line_and_ifs_independent() {
    assert_eq!(STRICT.matches('\n').count(), 1);
    // One line that ends the prefix, so the script starts on Bash's line 2.
    assert!(STRICT.ends_with('\n'));
    assert!(STRICT.starts_with("set -eo pipefail; "));
    assert!(STRICT.contains("_fh_a=(\"${PIPESTATUS[@]}\")"));
    assert!(STRICT.contains("((${#_fh_a[@]}>1))"));
    assert!(!STRICT.contains("== *\" \"*"));
}

/// (exit status, stdout, stderr) of `bash -c STRICT+body`.
#[cfg(unix)]
fn bash(body: &str) -> (i32, String, String) {
    let done = std::process::Command::new("/bin/bash").arg("-c").arg(format!("{STRICT}{body}"))
        .env_clear().env("PATH", "/usr/bin:/bin").stdin(std::process::Stdio::null()).output().unwrap();
    let said = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (done.status.code().unwrap_or(-1), said(done.stdout), said(done.stderr))
}

/// test_benchmark.py::test_strict_names_the_failing_line_and_keeps_exit_codes
#[cfg(unix)]
#[test]
fn test_strict_names_the_failing_line_and_keeps_exit_codes() {
    // Line numbers are the model's, not counting the prefix.
    assert_eq!(bash("echo a\nfalse\necho never"), (1, "a\n".into(), "[strict] line 2 exited 1: false\n".into()));
    let (rc, _, stderr) = bash("seq 1 100000 | head -1");
    assert_eq!(rc, 141);
    assert!(stderr.contains("line 1 exited 141 (pipe: 141 0): head -1 \u{b7} 141 is SIGPIPE: a reader such as head closed the pipe early"), "{stderr}");
    for (body, rc) in [("false || true", 0), ("if false; then :; fi", 0), ("exit 7", 7), ("trap - ERR; false", 1)] {
        let (got, _, stderr) = bash(body);
        assert_eq!((got, stderr.as_str()), (rc, ""), "{body}");
    }
    assert_eq!(STRICT.matches('\n').count(), 1);
    // After set +e: no banner; $? and the script's variables intact.
    assert_eq!(bash("s=1 p=2 h=3\nset +e\nfalse\necho \"rc=$? $s$p$h\""), (0, "rc=1 123\n".into(), String::new()));
}

/// test_benchmark.py::test_strict_names_the_failing_line_and_keeps_exit_codes: a failing command keeps its own status,
/// and only its first 200 characters are quoted.
#[cfg(unix)]
#[test]
fn a_banner_keeps_the_status_and_quotes_200_characters() {
    let (rc, out, stderr) = bash("(exit 3)\necho never");
    assert_eq!((rc, out.as_str()), (3, ""));
    assert!(stderr.starts_with("[strict] line 1 exited 3"), "{stderr}");
    let (rc, _, stderr) = bash(&format!("false {}", "A".repeat(300)));
    assert_eq!((rc, stderr), (1, format!("[strict] line 1 exited 1: false {}\n", "A".repeat(194))));
}

/// test_benchmark.py::test_strict_prefix_is_single_line_and_ifs_independent: a script's own IFS changes nothing.
#[cfg(unix)]
#[test]
fn the_pipe_note_does_not_depend_on_ifs() {
    for ifs in ["IFS=,", "IFS=", "IFS=1", "IFS=' '"] {
        let (rc, _, stderr) = bash(&format!("{ifs}; false | true"));
        assert_eq!((rc, stderr.as_str()), (1, "[strict] line 1 exited 1 (pipe: 1 0): true\n"), "{ifs}");
        // One command is not a pipe, whatever splits words.
        let (rc, _, stderr) = bash(&format!("{ifs}; false"));
        assert_eq!((rc, stderr.as_str()), (1, "[strict] line 1 exited 1: false\n"), "{ifs}");
    }
}
