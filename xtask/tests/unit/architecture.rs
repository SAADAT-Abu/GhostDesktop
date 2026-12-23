//! @author kongweiguang

use std::{collections::BTreeMap, path::Path};

use serde_json::{Value, json};

use super::validate_packages;
use crate::source_policy::{validate_source_test_policy, validate_ui_source_text};

fn make_pkg(name: &str, deps: &[(&str, &str)]) -> Value {
    let dependencies: Vec<Value> = deps
        .iter()
        .map(|(dep_name, req)| {
            json!({
                "name": dep_name,
                "req": req,
                "kind": null
            })
        })
        .collect();
    json!({
        "name": name,
        "edition": "2024",
        "rust_version": "1.98",
        "license": "GPL-3.0-or-later",
        "dependencies": dependencies
    })
}

fn valid_workspace() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert(
        "ghostdesk-domain".to_owned(),
        make_pkg("ghostdesk-domain", &[("serde", "^1"), ("thiserror", "^2")]),
    );
    map.insert(
        "ghostdesk-protocol".to_owned(),
        make_pkg(
            "ghostdesk-protocol",
            &[("ghostdesk-domain", "^0.1"), ("postcard", "^1.2")],
        ),
    );
    map.insert(
        "ghostdesk-application".to_owned(),
        make_pkg(
            "ghostdesk-application",
            &[("ghostdesk-domain", "^0.1"), ("ghostdesk-protocol", "^0.1")],
        ),
    );
    map.insert(
        "ghostdesk-transport".to_owned(),
        make_pkg(
            "ghostdesk-transport",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-protocol", "^0.1"),
                ("ghostdesk-application", "^0.1"),
            ],
        ),
    );
    map.insert(
        "ghostdesk-media".to_owned(),
        make_pkg(
            "ghostdesk-media",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-protocol", "^0.1"),
                ("ghostdesk-application", "^0.1"),
            ],
        ),
    );
    map.insert(
        "ghostdesk-infrastructure".to_owned(),
        make_pkg(
            "ghostdesk-infrastructure",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-application", "^0.1"),
            ],
        ),
    );
    map.insert(
        "ghostdesk-ui".to_owned(),
        make_pkg(
            "ghostdesk-ui",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-application", "^0.1"),
                ("gpui-kit", "=0.11.0"),
                ("gpui-pre", "=0.3.14"),
            ],
        ),
    );
    map.insert(
        "ghostdesk-host".to_owned(),
        make_pkg(
            "ghostdesk-host",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-application", "^0.1"),
                ("ghostdesk-transport", "^0.1"),
                ("ghostdesk-media", "^0.1"),
                ("ghostdesk-infrastructure", "^0.1"),
            ],
        ),
    );
    map.insert(
        "ghostdesk-desktop".to_owned(),
        make_pkg(
            "ghostdesk-desktop",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-application", "^0.1"),
                ("ghostdesk-transport", "^0.1"),
                ("ghostdesk-media", "^0.1"),
                ("ghostdesk-infrastructure", "^0.1"),
                ("ghostdesk-ui", "^0.1"),
                ("gpui-kit", "=0.11.0"),
                ("gpui-pre", "=0.3.14"),
            ],
        ),
    );
    map.insert("xtask".to_owned(), make_pkg("xtask", &[("regex", "^1")]));
    map
}

#[test]
fn valid_ddd_workspace_passes_all_checks() {
    let packages = valid_workspace();
    let violations = validate_packages(&packages);
    assert!(
        violations.is_empty(),
        "unexpected violations: {violations:?}"
    );
}

#[test]
fn catches_cross_layer_and_forbidden_runtime_dependencies() {
    let mut packages = valid_workspace();
    packages.insert(
        "ghostdesk-domain".to_owned(),
        make_pkg("ghostdesk-domain", &[("serde", "^1"), ("tokio", "^1")]),
    );
    packages.insert(
        "ghostdesk-transport".to_owned(),
        make_pkg("ghostdesk-transport", &[("ghostdesk-media", "^0.1")]),
    );
    packages.insert(
        "ghostdesk-ui".to_owned(),
        make_pkg(
            "ghostdesk-ui",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("tokio", "^1"),
                ("gpui-kit", "^0.11.0"),
                ("gpui-pre", "=0.3.14"),
            ],
        ),
    );

    packages.insert(
        "ghostdesk-infrastructure".to_owned(),
        make_pkg(
            "ghostdesk-infrastructure",
            &[("ghostdesk-protocol", "^0.1")],
        ),
    );

    let violations = validate_packages(&packages);
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-domain has forbidden dependency tokio"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-transport has forbidden dependency ghostdesk-media"))
    );
    assert!(violations.iter().any(|v| {
        v.contains("ghostdesk-infrastructure has forbidden dependency ghostdesk-protocol")
    }));
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-ui has forbidden dependency tokio"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-ui must pin gpui-kit to =0.11.0"))
    );
}

#[test]
fn rejects_pty_and_opus_leaks_into_pure_or_ui_layers() {
    let mut packages = valid_workspace();
    packages.insert(
        "ghostdesk-domain".to_owned(),
        make_pkg(
            "ghostdesk-domain",
            &[("serde", "^1"), ("portable-pty", "^0.9")],
        ),
    );
    packages.insert(
        "ghostdesk-protocol".to_owned(),
        make_pkg(
            "ghostdesk-protocol",
            &[("ghostdesk-domain", "^0.1"), ("opus1", "^0.3")],
        ),
    );
    packages.insert(
        "ghostdesk-application".to_owned(),
        make_pkg(
            "ghostdesk-application",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-protocol", "^0.1"),
                ("portable-pty", "^0.9"),
            ],
        ),
    );
    packages.insert(
        "ghostdesk-ui".to_owned(),
        make_pkg(
            "ghostdesk-ui",
            &[
                ("ghostdesk-domain", "^0.1"),
                ("ghostdesk-application", "^0.1"),
                ("gpui-kit", "=0.11.0"),
                ("gpui-pre", "=0.3.14"),
                ("portable-pty", "^0.9"),
                ("opus1", "^0.3"),
                ("sonora-aec3", "^0.3"),
            ],
        ),
    );

    let violations = validate_packages(&packages);
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-domain has forbidden dependency portable-pty"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-protocol has forbidden dependency opus1"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-application has forbidden dependency portable-pty"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-ui has forbidden dependency portable-pty"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-ui has forbidden dependency opus1"))
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("ghostdesk-ui has forbidden dependency sonora-aec3"))
    );
}

#[test]
fn catches_inline_tests_and_direct_ui_fs_usage() {
    let mut violations = Vec::new();
    validate_source_test_policy(
        "ghostdesk-domain",
        Path::new("crates/domain"),
        Path::new("crates/domain/src/lib.rs"),
        "#[cfg(all(test, windows))]\nmod tests {\n    #[test]\n    fn bad() {}\n}\n",
        &mut violations,
    );
    assert!(
        violations.len() >= 2,
        "expected inline test violations: {violations:?}"
    );

    let mut ui_violations = Vec::new();
    validate_ui_source_text(
        Path::new("crates/ghostdesk-ui/src/console/mod.rs"),
        "pub fn load() { let _ = std::fs::read_to_string(\"a\"); }\n",
        &mut ui_violations,
    );
    assert!(
        ui_violations
            .iter()
            .any(|v| v.contains("filesystem/process")),
        "expected UI fs violation: {ui_violations:?}"
    );
}
