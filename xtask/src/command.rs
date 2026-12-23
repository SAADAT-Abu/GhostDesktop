//! @author kongweiguang

use std::{
    error::Error,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

pub fn workspace_root() -> Result<PathBuf, Box<dyn Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "xtask is not located under workspace root".into())
}

pub fn cargo(root: &Path, arguments: &[&str]) -> Result<(), Box<dyn Error>> {
    let status = Command::new("cargo")
        .current_dir(root)
        .args(arguments)
        .status()?;
    require_success("cargo", status)
}

fn require_success(program: &str, status: ExitStatus) -> Result<(), Box<dyn Error>> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with status {status}").into())
    }
}
