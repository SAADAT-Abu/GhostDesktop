//! @author kongweiguang

use std::{
    fs,
    path::{Path, PathBuf},
};

use regex::Regex;
use serde_json::Value;

pub fn validate_external_tests(name: &str, package: &Value, violations: &mut Vec<String>) {
    let Some(manifest) = package.get("manifest_path").and_then(Value::as_str) else {
        return;
    };
    let Some(package_root) = Path::new(manifest).parent() else {
        return;
    };
    let source_root = package_root.join("src");
    if !source_root.is_dir() {
        return;
    }

    let mut sources = Vec::new();
    if let Err(error) = collect_rust_sources(&source_root, &mut sources) {
        violations.push(format!("cannot inspect {name} source tree: {error}"));
        return;
    }

    for source in sources {
        match fs::read_to_string(&source) {
            Ok(contents) => {
                validate_source_test_policy(name, package_root, &source, &contents, violations);
            }
            Err(error) => violations.push(format!("cannot read {}: {error}", source.display())),
        }
    }
}

pub fn validate_source_test_policy(
    package_name: &str,
    package_root: &Path,
    source: &Path,
    contents: &str,
    violations: &mut Vec<String>,
) {
    let test_attribute =
        Regex::new(r#"^\s*#\s*\[\s*(?:test\s*\]|tokio\s*::\s*test(?:\s*\(|\s*\]))"#)
            .expect("valid test regex");
    let cfg_attribute =
        Regex::new(r#"^\s*#\s*\[\s*cfg\s*\((?P<expr>[^]]*)\)\s*\]\s*$"#).expect("valid cfg regex");
    let path_attribute =
        Regex::new(r##"^\s*#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]\s*$"##).expect("valid path regex");
    let module_declaration =
        Regex::new(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*;")
            .expect("valid mod regex");
    let import_declaration =
        Regex::new(r"^(?:pub(?:\([^)]*\))?\s+)?use\s+").expect("valid use regex");
    let lines = contents.lines().collect::<Vec<_>>();

    for (index, line) in lines.iter().enumerate() {
        if test_attribute.is_match(line) {
            violations.push(format!(
                "{package_name} contains inline test function in {}:{}; move tests under tests/",
                source.display(),
                index + 1
            ));
        }

        let Some(captures) = cfg_attribute.captures(line) else {
            continue;
        };
        let expression = captures.name("expr").map_or("", |m| m.as_str()).trim();
        if !cfg_expression_is_test_only(expression) {
            continue;
        }

        if next_test_module_path(&lines, index, &path_attribute, &module_declaration).is_some_and(
            |path| {
                path.as_deref()
                    .is_some_and(|rel| is_external_test_path(package_root, source, rel))
            },
        ) {
            continue;
        }

        if next_attribute_item(&lines, index).is_some_and(|item| import_declaration.is_match(item))
        {
            continue;
        }

        violations.push(format!(
            "{package_name} contains inline #[cfg(test)] item in {}:{}; move test implementation under tests/",
            source.display(),
            index + 1
        ));
    }
}

pub fn validate_ui_resource_sources(package: &Value, violations: &mut Vec<String>) {
    let Some(manifest) = package.get("manifest_path").and_then(Value::as_str) else {
        return;
    };
    let Some(package_root) = Path::new(manifest).parent() else {
        return;
    };
    let source_root = package_root.join("src");
    if !source_root.is_dir() {
        return;
    }

    let mut sources = Vec::new();
    if let Err(error) = collect_rust_sources(&source_root, &mut sources) {
        violations.push(format!("cannot inspect ghostdesk-ui source tree: {error}"));
        return;
    }

    for source in sources {
        match fs::read_to_string(&source) {
            Ok(contents) => validate_ui_source_text(&source, &contents, violations),
            Err(error) => violations.push(format!("cannot read {}: {error}", source.display())),
        }
    }
}

pub fn validate_ui_source_text(source: &Path, contents: &str, violations: &mut Vec<String>) {
    let patterns = [
        (
            Regex::new(r"\b(?:std|tokio)::(?:fs|process)(?:::|\b)").expect("valid fs/process regex"),
            "filesystem/process",
        ),
        (
            Regex::new(
                r"\b(?:std|tokio)::net::(?:TcpStream|TcpListener|UdpSocket|UnixStream|UnixListener)\b",
            )
            .expect("valid socket regex"),
            "network socket",
        ),
        (
            Regex::new(r"\btokio::").expect("valid tokio regex"),
            "tokio runtime",
        ),
    ];

    let stripped = contents
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") || trimmed.starts_with('*') {
                ""
            } else {
                trimmed.split_once("//").map_or(trimmed, |(code, _)| code)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    for (pattern, category) in &patterns {
        if let Some(found) = pattern.find(&stripped) {
            let line_number = stripped[..found.start()]
                .bytes()
                .filter(|b| *b == b'\n')
                .count()
                + 1;
            violations.push(format!(
                "ghostdesk-ui source directly uses {category} API in {}:{}; route access through ghostdesk-application",
                source.display(),
                line_number
            ));
        }
    }
}

fn next_test_module_path(
    lines: &[&str],
    cfg_index: usize,
    path_attribute: &Regex,
    module_declaration: &Regex,
) -> Option<Option<String>> {
    let mut path = None;
    for line in lines.iter().skip(cfg_index + 1) {
        let item = line.trim();
        if item.is_empty() || item.starts_with("//") {
            continue;
        }
        if item.starts_with("#[") {
            if let Some(captures) = path_attribute.captures(item) {
                path = captures.get(1).map(|m| m.as_str().to_owned());
            }
            continue;
        }
        return module_declaration.is_match(item).then_some(path);
    }
    None
}

fn is_external_test_path(package_root: &Path, source: &Path, relative_path: &str) -> bool {
    let Some(tests_root) = package_root.join("tests").canonicalize().ok() else {
        return false;
    };
    let Some(target) = source
        .parent()
        .map(|parent| parent.join(relative_path))
        .and_then(|path| path.canonicalize().ok())
    else {
        return false;
    };
    target.is_file() && target.starts_with(tests_root)
}

fn next_attribute_item<'a>(lines: &'a [&'a str], cfg_index: usize) -> Option<&'a str> {
    lines.iter().skip(cfg_index + 1).find_map(|line| {
        let item = line.trim();
        (!item.is_empty() && !item.starts_with('#') && !item.starts_with("//")).then_some(item)
    })
}

fn cfg_expression_is_test_only(expression: &str) -> bool {
    cfg_expression_without_test(expression) == Some(false)
}

fn cfg_expression_without_test(expression: &str) -> Option<bool> {
    let expression = expression.trim();
    if expression == "test" {
        return Some(false);
    }
    let open = expression.find('(')?;
    if !expression.ends_with(')') {
        return None;
    }
    let operator = expression[..open].trim();
    let inner = &expression[open + 1..expression.len() - 1];
    let values: Vec<Option<bool>> = split_cfg_arguments(inner)
        .into_iter()
        .map(cfg_expression_without_test)
        .collect();
    match operator {
        "all" if values.contains(&Some(false)) => Some(false),
        "all" if values.iter().all(|v| *v == Some(true)) => Some(true),
        "all" => None,
        "any" if values.contains(&Some(true)) => Some(true),
        "any" if values.iter().all(|v| *v == Some(false)) => Some(false),
        "any" => None,
        "not" if values.len() == 1 => values[0].map(|v| !v),
        _ => None,
    }
}

fn split_cfg_arguments(expression: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let mut depth = 0u32;
    let mut start = 0usize;
    for (index, ch) in expression.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(expression[start..index].trim());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = expression[start..].trim();
    if !tail.is_empty() {
        args.push(tail);
    }
    args
}

fn collect_rust_sources(directory: &Path, sources: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_rust_sources(&path, sources)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            sources.push(path);
        }
    }
    Ok(())
}
