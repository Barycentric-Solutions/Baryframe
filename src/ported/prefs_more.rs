//! test_policy.py::test_isolation_is_per_project
use super::*;
use serde_json::json;

#[test]
fn test_isolation_is_per_project() {
    let mut cfg = json!({});
    assert!(!command(&mut cfg, "vm_egress web", "").1);
    assert!(command(&mut cfg, "vm_egress web", "one").1);
    assert!(command(&mut cfg, "set vm_ingress 8080:3000, 5173", "one").1);
    assert_eq!((get_s(&cfg, "vm_egress", "one"), get_s(&cfg, "vm_egress", "two")), ("web".to_string(), "off".to_string()));
    assert_eq!(pairs(&get_s(&cfg, "vm_ingress", "one")).unwrap(), [(8080, 3000), (5173, 5173)]);
    assert_eq!(get_s(&cfg, "vm_ingress", "two"), "");
    for bad in ["80", "8080:0", "8080 8080", "web"] {
        let (said, changed) = command(&mut cfg, &format!("set vm_ingress {bad}"), "one");
        assert!(!changed, "{bad}: {said}");
    }
    assert!(command(&mut cfg, "reset all", "one").1);
    assert_eq!(cfg, json!({}));
}
