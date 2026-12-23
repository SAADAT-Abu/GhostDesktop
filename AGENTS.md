<!-- @author kongweiguang -->

# GhostDesk engineering rules

GhostDesk is a native Rust remote desktop application, forked from [nnDesk](https://github.com/kongweiguang/nndesk). The visible name is GhostDesk, and crate names, data folders, environment variables, service names, and network identifiers consistently use `ghostdesk`.

## 1. Baseline and toolchain
- **License**: `GPL-3.0-or-later` (see `LICENSE`).
- **Toolchain**: Rust edition `2024`, `rust-version = "1.98"`, `rust-toolchain.toml` pinned to `1.98.1`.
- **UI versions**: `gpui-kit = "=0.11.0"` and `gpui-pre = "=0.3.14"`. No drift and no second GPUI snapshot.
- **Comments and credit**: keep `@author kongweiguang` at the top of maintained files. Write comments in English and explain intent, limits and trade-offs.

## 2. One-way dependencies (checked by `cargo xtask architecture`)
- `ghostdesk-domain`: pure domain models and state machines. No runtime, I/O or platform dependencies (only `serde`, `thiserror`, `uuid`, `chrono`).
- `ghostdesk-protocol`: wire protocol and zero-allocation frame headers. Depends only on `ghostdesk-domain` and codec libraries; no I/O, async runtime or UI.
- `ghostdesk-application`: use cases, the shared `ApplicationTaskExecutor`, bounded `ShutdownDeadline` and all outbound port traits. No adapters or UI crates.
- `ghostdesk-transport` / `ghostdesk-media` / `ghostdesk-infrastructure`: must **not depend on each other**; they implement ports for `ghostdesk-domain` / `ghostdesk-protocol` / `ghostdesk-application`.
- `ghostdesk-ui`: GPUI + `gpui-kit` only. No direct `tokio`, `iroh`, `rusqlite`, `keyring`, `windows`, `windows-sys`, `cpal`, `enigo`, `arboard` or any WebView/Tauri crate, and no `std::fs`, `std::process` or raw sockets in `src/`.
- `ghostdesk-desktop` and `ghostdesk-host`: the only two composition roots. They wire the layers together and own the shutdown.

## 3. Code layout and tests
- Production code lives in each crate's `src/`, and all tests in its `tests/`. No `#[test]`, `#[tokio::test]` or inline `mod tests { ... }` in `src/` (only `#[cfg(test)] #[path = "../tests/..."] mod tests;` is allowed).
- Review whether to split a file at about 500 lines.

## 4. Root causes and checks
- For any defect: reproduce it, find the root cause, fix it at the source, look for the same problem elsewhere and lock it with a regression test in `tests/`. Never hide problems with `#[allow(...)]`, `sleep` or swallowed errors.
- Every change must pass `cargo xtask ci` (`architecture` + `fmt` + `clippy -D warnings` + `test`) before a commit.
- Stage exact paths with `git add <path>`; never `git add -A` or `git add .`.

## 5. UI design
- `design.md` is the only source of truth for visual tokens, layout budgets, interaction states and shortcuts.
