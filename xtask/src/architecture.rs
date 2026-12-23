//! @author kongweiguang

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::Path,
    process::Command,
};

use serde_json::Value;

use crate::source_policy;

type CheckResult<T> = Result<T, Box<dyn Error>>;

const EXPECTED_WORKSPACE_PACKAGES: [&str; 10] = [
    "ghostdesk-domain",
    "ghostdesk-protocol",
    "ghostdesk-application",
    "ghostdesk-transport",
    "ghostdesk-media",
    "ghostdesk-infrastructure",
    "ghostdesk-ui",
    "ghostdesk-host",
    "ghostdesk-desktop",
    "xtask",
];

const DOMAIN_ALLOWED_DEPENDENCIES: &[&str] = &["chrono", "serde", "thiserror", "uuid"];

const PROTOCOL_ALLOWED_DEPENDENCIES: &[&str] = &[
    "ghostdesk-domain",
    "blake3",
    "bytes",
    "postcard",
    "serde",
    "thiserror",
    "uuid",
];

const UI_FORBIDDEN_DEPENDENCIES: &[&str] = &[
    "ghostdesk-protocol",
    "ghostdesk-transport",
    "ghostdesk-media",
    "ghostdesk-infrastructure",
    "ghostdesk-host",
    "ghostdesk-desktop",
    "arboard",
    "axum",
    "cpal",
    "dirs",
    "enigo",
    "gtk",
    "iroh",
    "iroh-mdns-address-lookup",
    "keyring",
    "objc2-web-kit",
    "openh264",
    "opus",
    "opus1",
    "opusic-sys",
    "audiopus",
    "audiopus_sys",
    "libopus_sys",
    "mousiki",
    "portable-pty",
    "reqwest",
    "rfd",
    "rusqlite",
    "sonora",
    "sonora-aec3",
    "sqlx",
    "tokio",
    "tokio-util",
    "webview2-com",
    "webkit2gtk",
    "windows",
    "windows-sys",
    "wry",
    "yuvutils-rs",
];

pub fn check(root: &Path) -> CheckResult<()> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args(["metadata", "--locked", "--format-version", "1", "--no-deps"])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let packages = index_packages(&metadata)?;
    let mut violations = validate_packages(&packages);
    validate_lock_graph(root, &mut violations);

    if violations.is_empty() {
        println!(
            "architecture boundaries: OK ({} workspace packages)",
            packages.len()
        );
        Ok(())
    } else {
        Err(violations.join("\n").into())
    }
}

fn index_packages(metadata: &Value) -> CheckResult<BTreeMap<String, Value>> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata did not return a package array")?;
    let mut indexed = BTreeMap::new();
    for package in packages {
        let name = package
            .get("name")
            .and_then(Value::as_str)
            .ok_or("cargo metadata package has no name")?;
        indexed.insert(name.to_owned(), package.clone());
    }
    Ok(indexed)
}

pub fn validate_packages(packages: &BTreeMap<String, Value>) -> Vec<String> {
    let mut violations = Vec::new();
    let package_names: BTreeSet<String> = packages.keys().cloned().collect();
    validate_workspace_package_set(&package_names, &mut violations);

    for package in packages.values() {
        let Some(name) = package.get("name").and_then(Value::as_str) else {
            continue;
        };
        if package.get("edition").and_then(Value::as_str) != Some("2024") {
            violations.push(format!("{name} must use Rust edition 2024"));
        }
        if package.get("rust_version").and_then(Value::as_str) != Some("1.98") {
            violations.push(format!("{name} must declare rust-version = 1.98"));
        }
        if package.get("license").and_then(Value::as_str) != Some("GPL-3.0-or-later") {
            violations.push(format!("{name} must declare license = GPL-3.0-or-later"));
        }

        let deps = dependency_names(package);
        if deps.iter().any(|dep| dep.starts_with("tauri")) {
            violations.push(format!("{name} must not depend on Tauri: {deps:?}"));
        }

        validate_layer_edges(name, &deps, &mut violations);
        validate_gpui_pins(name, package, &mut violations);
        source_policy::validate_external_tests(name, package, &mut violations);
        if name == "ghostdesk-ui" {
            source_policy::validate_ui_resource_sources(package, &mut violations);
        }
    }

    violations
}

fn validate_workspace_package_set(names: &BTreeSet<String>, violations: &mut Vec<String>) {
    let expected: BTreeSet<String> = EXPECTED_WORKSPACE_PACKAGES
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
    for missing in expected.difference(names) {
        violations.push(format!("missing workspace package: {missing}"));
    }
    for unexpected in names.difference(&expected) {
        violations.push(format!("unexpected workspace package: {unexpected}"));
    }
}

fn dependency_names(package: &Value) -> BTreeSet<String> {
    package
        .get("dependencies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|dep| {
            dep.get("kind").is_none_or(Value::is_null)
                || dep.get("kind").and_then(Value::as_str) == Some("normal")
        })
        .flat_map(|dep| {
            [
                dep.get("name").and_then(Value::as_str),
                dep.get("rename").and_then(Value::as_str),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned)
        })
        .collect()
}

fn validate_layer_edges(name: &str, deps: &BTreeSet<String>, violations: &mut Vec<String>) {
    match name {
        "ghostdesk-domain" => {
            for dep in deps {
                if !DOMAIN_ALLOWED_DEPENDENCIES.contains(&dep.as_str()) {
                    violations.push(format!(
                        "ghostdesk-domain has forbidden dependency {dep} (only pure domain deps allowed)"
                    ));
                }
            }
            return;
        }
        "ghostdesk-protocol" => {
            for dep in deps {
                if !PROTOCOL_ALLOWED_DEPENDENCIES.contains(&dep.as_str()) {
                    violations.push(format!(
                        "ghostdesk-protocol has forbidden dependency {dep} (zero I/O or runtime deps allowed)"
                    ));
                }
            }
            return;
        }
        _ => {}
    }

    let forbidden: &[&str] = match name {
        "ghostdesk-application" => &[
            "ghostdesk-transport",
            "ghostdesk-media",
            "ghostdesk-infrastructure",
            "ghostdesk-ui",
            "ghostdesk-host",
            "ghostdesk-desktop",
            "arboard",
            "audiopus",
            "audiopus_sys",
            "cpal",
            "gpui-kit",
            "gpui-pre",
            "gpui-pre-platform",
            "iroh",
            "iroh-mdns-address-lookup",
            "keyring",
            "libopus_sys",
            "mousiki",
            "openh264",
            "opus",
            "opus1",
            "opusic-sys",
            "portable-pty",
            "rusqlite",
            "sonora",
            "sonora-aec3",
            "windows",
            "windows-sys",
            "yuvutils-rs",
        ],
        "ghostdesk-transport" => &[
            "ghostdesk-media",
            "ghostdesk-infrastructure",
            "ghostdesk-ui",
            "ghostdesk-host",
            "ghostdesk-desktop",
            "audiopus",
            "audiopus_sys",
            "gpui-kit",
            "gpui-pre",
            "gpui-pre-platform",
            "keyring",
            "libopus_sys",
            "mousiki",
            "openh264",
            "opus",
            "opus1",
            "opusic-sys",
            "portable-pty",
            "rusqlite",
            "sonora",
            "sonora-aec3",
            "yuvutils-rs",
        ],
        "ghostdesk-media" => &[
            "ghostdesk-transport",
            "ghostdesk-infrastructure",
            "ghostdesk-ui",
            "ghostdesk-host",
            "ghostdesk-desktop",
            "gpui-kit",
            "gpui-pre",
            "gpui-pre-platform",
            "iroh",
            "iroh-mdns-address-lookup",
            "keyring",
            "portable-pty",
            "rusqlite",
        ],
        "ghostdesk-infrastructure" => &[
            "ghostdesk-protocol",
            "ghostdesk-transport",
            "ghostdesk-media",
            "ghostdesk-ui",
            "ghostdesk-host",
            "ghostdesk-desktop",
            "audiopus",
            "audiopus_sys",
            "gpui-kit",
            "gpui-pre",
            "gpui-pre-platform",
            "iroh",
            "iroh-mdns-address-lookup",
            "libopus_sys",
            "mousiki",
            "openh264",
            "opus",
            "opus1",
            "opusic-sys",
            "sonora",
            "sonora-aec3",
            "yuvutils-rs",
        ],
        "ghostdesk-ui" => UI_FORBIDDEN_DEPENDENCIES,
        "ghostdesk-host" => &[
            "ghostdesk-ui",
            "ghostdesk-desktop",
            "gpui-kit",
            "gpui-pre",
            "gpui-pre-platform",
        ],
        "ghostdesk-desktop" => &["ghostdesk-host"],
        "xtask" => &[
            "ghostdesk-domain",
            "ghostdesk-protocol",
            "ghostdesk-application",
            "ghostdesk-transport",
            "ghostdesk-media",
            "ghostdesk-infrastructure",
            "ghostdesk-ui",
            "ghostdesk-host",
            "ghostdesk-desktop",
        ],
        _ => &[],
    };

    for dep in forbidden {
        if deps.contains(*dep) || deps.contains(&dep.replace('-', "_")) {
            violations.push(format!("{name} has forbidden dependency {dep}"));
        }
    }
}

fn validate_gpui_pins(name: &str, package: &Value, violations: &mut Vec<String>) {
    if name == "ghostdesk-ui" || name == "ghostdesk-desktop" {
        check_requirement(package, "gpui-kit", "=0.11.0", name, violations);
        check_requirement(package, "gpui-pre", "=0.3.14", name, violations);
    }
}

fn check_requirement(
    package: &Value,
    dependency_name: &str,
    expected: &str,
    package_name: &str,
    violations: &mut Vec<String>,
) {
    let renamed = dependency_name.replace('-', "_");
    let dependency = package
        .get("dependencies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|dep| {
            dep.get("name").and_then(Value::as_str) == Some(dependency_name)
                || dep.get("rename").and_then(Value::as_str) == Some(renamed.as_str())
        });
    let found = dependency
        .and_then(|dep| dep.get("req"))
        .and_then(Value::as_str);
    if found != Some(expected) {
        violations.push(format!(
            "{package_name} must pin {dependency_name} to {expected}, found {found:?}"
        ));
    }
}

fn validate_lock_graph(root: &Path, violations: &mut Vec<String>) {
    let lock_path = root.join("Cargo.lock");
    let contents = match fs::read_to_string(&lock_path) {
        Ok(text) => text,
        Err(error) => {
            violations.push(format!("cannot read Cargo.lock: {error}"));
            return;
        }
    };
    let document: toml::Value = match toml::from_str(&contents) {
        Ok(doc) => doc,
        Err(error) => {
            violations.push(format!("cannot parse Cargo.lock: {error}"));
            return;
        }
    };
    let Some(packages) = document.get("package").and_then(toml::Value::as_array) else {
        violations.push("Cargo.lock does not contain a package array".to_owned());
        return;
    };

    for package in packages {
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_forbidden_webview = matches!(lower.as_str(), "wry" | "webview2-com" | "webkit2gtk")
            || ((lower == "tauri" || lower.starts_with("tauri-"))
                && lower != "tauri-winrt-notification");
        if is_forbidden_webview {
            violations.push(format!("Cargo.lock resolves forbidden package {name}"));
        }
        if name.starts_with("gpui-pre-") && name != "gpui-pre-reqwest" {
            let version = package.get("version").and_then(toml::Value::as_str);
            if version != Some("0.3.14") {
                violations.push(format!(
                    "Cargo.lock resolves {name} to {version:?}, expected GPUI snapshot 0.3.14"
                ));
            }
        }
    }

    for (name, expected) in [
        ("gpui-kit", "0.11.0"),
        ("gpui-pre", "0.3.14"),
        ("gpui-pre-platform", "0.3.14"),
        ("gpui-pre-macros", "0.3.14"),
    ] {
        validate_locked_version(packages, name, expected, violations);
    }
}

fn validate_locked_version(
    packages: &[toml::Value],
    name: &str,
    expected: &str,
    violations: &mut Vec<String>,
) {
    let matching: Vec<&toml::Value> = packages
        .iter()
        .filter(|pkg| pkg.get("name").and_then(toml::Value::as_str) == Some(name))
        .collect();
    let versions: BTreeSet<&str> = matching
        .iter()
        .filter_map(|pkg| pkg.get("version").and_then(toml::Value::as_str))
        .collect();
    if matching.len() != 1 || versions.len() != 1 || !versions.contains(expected) {
        violations.push(format!(
            "Cargo.lock must resolve {name} exactly once at {expected}, found {versions:?}"
        ));
    }
}

#[cfg(test)]
#[path = "../tests/unit/architecture.rs"]
mod tests;
