use super::*;
use serde_json::json;
#[test]
fn negotiates_an_intersection_instead_of_trusting_the_server_version() {
    for (max, min, expected) in [
        ("1.55", "1.40", Some("1.47")),
        ("1.44", "1.24", Some("1.44")),
        ("1.40", "1.24", None),
        ("1.55", "1.48", None),
        ("1.44", "1.46", None),
        ("garbage", "1.24", None),
    ] {
        let version: EngineVersion = serde_json::from_value(json!({
            "ApiVersion": max, "MinAPIVersion": min,
        }))
        .unwrap();
        assert_eq!(version.negotiate().ok().as_deref(), expected);
    }
}

#[test]
fn empty_daemon_collections_accept_json_null() {
    let container: Container = serde_json::from_slice(br#"{"Id":"abc","Names":null,"Image":"scratch","State":"exited","Status":"Exited (0)","Labels":null,"Ports":null}"#).unwrap();
    assert!(container.labels.is_empty());
    assert!(container.ports.is_empty());
    assert_eq!(container.project(), "");
}
