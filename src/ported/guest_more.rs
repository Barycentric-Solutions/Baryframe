//! test_policy.py::test_walk_skips_freehand_runtime_not_project_runtime
use super::*;

struct Tmp(PathBuf);
impl Drop for Tmp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn files(root: &Path, protected: &[PathBuf]) -> Vec<String> {
    let mut out = vec![];
    walk(root, protected, &mut |_, name, folder| { if !folder { out.push(name.to_string()) } Ok(()) }).unwrap();
    out
}

#[test]
fn test_walk_skips_freehand_runtime_not_project_runtime() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bf-walk-more-{}", token_hex(9))));
    let fh = tmp.0.join("freehand_app");
    let proj = tmp.0.join("user_proj");
    for (base, rel) in [(&fh, "app.py"), (&fh, "data/secret.txt"), (&fh, "runtime/qemu.exe"), (&fh, "aws_runtime/boto3.py"), (&proj, "main.py"), (&proj, "runtime/agent.py")] {
        let f = base.join(rel);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, b"x").unwrap();
    }
    // A non-canonical installation path, as on a machine where FreeHand was started through one.
    let alias = fh.join("runtime").join("..");
    let protected = [alias.join("data"), alias.join("runtime"), alias.join("aws_runtime")];
    assert_eq!(files(&fh, &protected), ["app.py"]);
    assert_eq!(files(&proj, &protected), ["main.py", "runtime/agent.py"]);
    for folder in &protected {
        assert!(walk(folder, &protected, &mut |_, _, _| Ok(())).is_err(), "{}", folder.display());
        assert!(walk_strict(folder, &protected, &mut |_, _, _| Ok(())).is_err(), "{}", folder.display());
    }
}

/// proc_exit and str(rc): an exit code as Python prints it on each system.
#[test]
fn an_exit_code_reads_as_python_prints_it() {
    assert_eq!([shown(0), shown(9)], [0, 9]);
    assert_eq!(shown(0xC0000005u32 as i32), if cfg!(windows) { 3221225477 } else { -1073741819 });
    assert_eq!(shown(-9), if cfg!(windows) { 4294967287 } else { -9 });
}
