//! test_benchmark.py: what adding and removing an evidence set tells the model, and damaged sets.
use super::*;
use crate::guest::Machine;

struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("bf-ev-more-{}", crate::token_hex(9)));
        fs::create_dir(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn write_set(project: &Path, name: &str) -> V {
    let w = project.join("evidence");
    fs::create_dir_all(&w).unwrap();
    let image = format!("img-{name}");
    let manifest = format!("{}  files/x.txt\n", "a".repeat(64));
    fs::write(w.join(format!("{name}.raw")), &image).unwrap();
    fs::write(w.join(format!("{name}.sha256")), &manifest).unwrap();
    let record = json!({"format": FORMAT, "name": name, "created": "2026-12-14T00:00:00+00:00", "source": format!("C:\\src\\{name}"),
        "files": 1, "bytes": 4, "folders": 0, "manifest_sha256": guest::sha256_hex(manifest.as_bytes()),
        "image_sha256": guest::sha256_hex(image.as_bytes()), "image_bytes": image.len()});
    fs::write(w.join(format!("{name}.json")), record.to_string()).unwrap();
    record
}

/// A dated record Python's datetime.fromisoformat refuses is a damaged record.
fn record_with(project: &Path, created: &str) -> Result<Vec<V>> {
    let mut record = write_set(project, "alpha");
    record["created"] = json!(created);
    fs::write(project.join("evidence").join("alpha.json"), record.to_string()).unwrap();
    records(project)
}

#[test]
fn test_evidence_add_preserves_machine_note_and_native_binding() {
    let tmp = Tmp::new();
    let project = tmp.0.join("evproj");
    fs::create_dir(&project).unwrap();
    let m = Machine::new(project.clone(), Box::new(|_| {}), Paths { ssh: tmp.0.join("offline"), runtime: tmp.0.join("offline") });

    let note0 = m.note().unwrap();
    let alpha = write_set(&project, "alpha");
    let note1 = m.note().unwrap();
    write_set(&project, "beta");
    let note2 = m.note().unwrap();
    // The system note carries no set name, so adding one leaves a native conversation and its cache alone.
    assert_eq!((note0.as_str(), note1.as_str(), note2.as_str()), ("", "", ""));
    assert!(m.evidence_note().unwrap().contains("/evidence/alpha, /evidence/beta"), "{}", m.evidence_note().unwrap());
    assert!(notice("add", "alpha", Some(&alpha)).contains("mounted read-only at /evidence/alpha: 1 files"));
    assert!(notice("remove", "alpha", None).contains("removed by the owner"));
    assert!(!reset_required("add"));
    assert!(reset_required("remove"));
    assert!(reset_required("permissions"));

    fs::write(project.join("evidence").join("beta.json"), "{broken").unwrap();
    let why = m.note().unwrap_err().msg();
    assert!(why.contains("Invalid record beta.json"), "{why}");
}

/// evidence.py read_record: datetime.fromisoformat(r['created']) must succeed.
#[test]
fn test_record_with_an_invalid_date_fails_closed() {
    for bad in ["2026-99-99", "2026-12-14junk", "2026-02-30T00:00:00+00:00"] {
        let tmp = Tmp::new();
        let why = record_with(&tmp.0, bad).expect_err(bad).msg();
        assert!(why.contains("Invalid record alpha.json"), "{bad}: {why}");
    }
}

#[test]
fn test_record_with_python_dates_is_accepted() {
    for good in ["2026-12-14T00:00:00+00:00", "2026-12-14"] {
        let tmp = Tmp::new();
        assert_eq!(record_with(&tmp.0, good).expect(good).len(), 1);
    }
}

/// evidence.py records(): only a missing folder means no sets. Any other listing error is raised.
#[cfg(unix)]
#[test]
fn test_unlistable_evidence_folder_fails_closed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = Tmp::new();
    write_set(&tmp.0, "alpha");
    let folder = tmp.0.join("evidence");
    // Entry can be opened but not listed.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o100)).unwrap();
    let got = records(&tmp.0);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(got.is_err(), "the set was silently dropped: {got:?}");
}

/// policy-redteam.md: evidence skips FreeHand's own data and runtime folders, as imports do.
#[test]
fn test_evidence_pack_skips_freehand_folders() {
    let tmp = Tmp::new();
    let fh = tmp.0.join("freehand_app");
    for rel in ["app.py", "data/secret.txt", "runtime/qemu.exe", "aws_runtime/boto3.py"] {
        let f = fh.join(rel);
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, b"x").unwrap();
    }
    let alias = fh.join("runtime").join("..");
    let protected = [alias.join("data"), alias.join("runtime"), alias.join("aws_runtime")];
    let (manifest, files, ..) = pack(&fh, &tmp.0.join("out.tar"), &protected).unwrap();
    assert_eq!(files, 1);
    assert_eq!(String::from_utf8(manifest).unwrap(), format!("{}  files/app.py\n", guest::sha256_hex(b"x")));
    for folder in &protected {
        assert!(pack(folder, &tmp.0.join("no.tar"), &protected).is_err(), "{}", folder.display());
    }
}
