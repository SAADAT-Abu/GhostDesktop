//! @author kongweiguang

mod architecture;
mod command;
mod source_policy;

use std::{env, error::Error};

fn main() {
    if let Err(error) = dispatch(env::args().skip(1).collect()) {
        eprintln!("xtask failed: {error}");
        std::process::exit(1);
    }
}

fn dispatch(arguments: Vec<String>) -> Result<(), Box<dyn Error>> {
    let root = command::workspace_root()?;
    let Some(task) = arguments.first().map(String::as_str) else {
        return Err("expected a task: architecture, fmt, check, clippy, test, ci".into());
    };

    match task {
        "architecture" => architecture::check(&root),
        "fmt" => command::cargo(&root, &["fmt", "--all", "--", "--check"]),
        "check" => command::cargo(
            &root,
            &["--locked", "check", "--workspace", "--all-targets"],
        ),
        "clippy" => command::cargo(
            &root,
            &[
                "--locked",
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        "test" => command::cargo(&root, &["--locked", "test", "--workspace"]),
        "ci" | "verify" => {
            architecture::check(&root)?;
            command::cargo(&root, &["fmt", "--all", "--", "--check"])?;
            command::cargo(
                &root,
                &[
                    "--locked",
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ],
            )?;
            // Report every failing test program at once; the run still fails if any of them does.
            command::cargo(
                &root,
                &["--locked", "test", "--workspace", "--no-fail-fast"],
            )
        }
        other => Err(format!("unknown xtask command: {other}").into()),
    }
}
