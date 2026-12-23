#!/usr/bin/env python3
# @author kongweiguang
"""Create GhostDesk release notes (Markdown) and the plain-text update summary from conventional commits."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

REPOSITORY_SLUG = "SAADAT-Abu/GhostDesktop"

SECTION_ORDER = ("New features", "Improvements", "Fixes")

CATEGORY_BY_TYPE = {
    "feat": "New features",
    "fix": "Fixes",
    "perf": "Improvements",
    "refactor": "Improvements",
    "docs": "Improvements",
    "build": "Improvements",
    "test": "Improvements",
    "ci": "Improvements",
    "style": "Improvements",
    "revert": "Improvements",
}

SUBJECT_PATTERN = re.compile(r"^(?P<type>[a-z]+)(?:\([^)]*\))?!?:\s*(?P<summary>\S.*)$")

FALLBACK_SECTION = "Improvements"

MAX_SUMMARY_ITEMS = 6

NOTICE_LINES = (
    "### Notes",
    "",
    "- **Windows signing**: the installer has no Authenticode signature, so SmartScreen may show a warning.",
    "- **macOS signing**: the macOS build is ad-hoc signed and not notarized. Allow it once under System Settings → Privacy & Security, or right-click it in Finder and choose Open.",
    "- **macOS permissions after an update**: if access stops working, quit GhostDesk, remove the old entry under System Settings → Privacy & Security → Screen Recording and Accessibility, add and authorize the current GhostDesk again, then restart it (`tccutil reset` for `com.kongweiguang.ghostdesk` also works).",
    "- In-app updates check the Ed25519-signed manifest and the SHA-256 of the package before installing; `SHA256SUMS.txt` lets you check downloads by hand.",
    "- GhostDesk is licensed under `GPL-3.0-or-later` and is based on [nnDesk](https://github.com/kongweiguang/nndesk) by kongweiguang.",
)


def classify(subject: str) -> tuple[str, str] | None:
    trimmed = subject.strip()
    if not trimmed:
        return None
    match = SUBJECT_PATTERN.match(trimmed)
    if match is None:
        return (FALLBACK_SECTION, trimmed)
    section = CATEGORY_BY_TYPE.get(match.group("type"))
    if section is None:
        return None
    return (section, match.group("summary").strip())


def collect_sections(subjects: list[str]) -> dict[str, list[str]]:
    sections: dict[str, list[str]] = {section: [] for section in SECTION_ORDER}
    for subject in subjects:
        classified = classify(subject)
        if classified is None:
            continue
        section, summary = classified
        entries = sections.setdefault(section, [])
        if summary not in entries:
            entries.append(summary)
    return sections


def render_download_section(tag: str) -> list[str]:
    return [
        "### Download and install",
        "",
        f"- **Windows x64**: `GhostDesk-{tag}-windows-x86_64-setup.exe` (installer with the desktop app and the optional `ghostdesk-host` service)",
        f"- **macOS Apple Silicon**: `GhostDesk-{tag}-macos-aarch64.dmg` (macOS 13.0 or later, system audio needs 14.2+; open the DMG and drag it to Applications; `GhostDesk-{tag}-macos-aarch64.app.tar.gz` is for in-app updates)",
        f"- **macOS Intel (x64)**: `GhostDesk-{tag}-macos-x86_64.dmg` (macOS 13.0 or later, system audio needs 14.2+; open the DMG and drag it to Applications; `GhostDesk-{tag}-macos-x86_64.app.tar.gz` is for in-app updates)",
        f"- **Linux x64**: `GhostDesk-{tag}-linux-x86_64.AppImage` (runs directly and updates itself; use a package below for login screen access)",
        f"- **Fedora x64**: `GhostDesk-{tag}-linux-x86_64.rpm` (install with `sudo dnf install ./GhostDesk-{tag}-linux-x86_64.rpm`)",
        f"- **Ubuntu / Debian x64**: `GhostDesk-{tag}-linux-x86_64.deb` (Ubuntu 22.04 or later; install with `sudo apt install ./GhostDesk-{tag}-linux-x86_64.deb`)",
        "- **Signed manifest and checksums**: `ghostdesk-update-manifest.json` (Ed25519-signed update manifest) and `SHA256SUMS.txt`",
    ]


def render_markdown(
    tag: str,
    version: str,
    sections: dict[str, list[str]],
    source_commit: str,
    previous_tag: str | None = None,
    extra_notes: str = "",
) -> str:
    prerelease = "-" in version
    lines = [f"## GhostDesk {tag}", ""]
    if prerelease:
        lines.append(
            "This is a GhostDesk pre-release for early testing, built with Rust, GPUI and Iroh 1.5 QUIC."
        )
    else:
        lines.append(
            "Open source, low-latency native remote desktop built with Rust, GPUI and Iroh 1.5 QUIC."
        )

    cleaned_extra = extra_notes.strip()
    if cleaned_extra:
        lines.extend(["", cleaned_extra])

    populated = [section for section in SECTION_ORDER if sections.get(section)]
    if populated:
        for section in populated:
            lines.extend(["", f"### {section}", ""])
            lines.extend(f"- {entry}" for entry in sections[section])
    elif not cleaned_extra:
        lines.extend(["", "This release mainly contains maintenance and build updates."])

    lines.extend(["", *render_download_section(tag), "", *NOTICE_LINES])

    footer: list[str] = []
    if previous_tag:
        footer.append(
            f"**Full Changelog**: https://github.com/{REPOSITORY_SLUG}/compare/{previous_tag}...{tag}"
        )
    footer.append(f"Commit: `{source_commit}`")
    lines.extend(["", *footer])
    return "\n".join(lines) + "\n"


def render_updater_summary(
    version: str,
    sections: dict[str, list[str]],
    extra_notes: str = "",
) -> str:
    lines: list[str] = []
    for raw in extra_notes.splitlines():
        stripped = raw.strip().lstrip("#").strip()
        if stripped:
            lines.append(stripped)
            if len(lines) >= MAX_SUMMARY_ITEMS:
                return "\n".join(lines) + "\n"

    for section in ("New features", "Fixes", "Improvements"):
        for entry in sections.get(section, ()):
            lines.append(f"[{section}] {entry}")
            if len(lines) >= MAX_SUMMARY_ITEMS:
                return "\n".join(lines) + "\n"

    if not lines:
        lines.append(f"GhostDesk v{version}: maintenance and build updates.")
    return "\n".join(lines) + "\n"


def _git(arguments: list[str], repository: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *arguments],
        cwd=repository,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )


def resolve_previous_tag(tag: str, repository: Path) -> str | None:
    result = _git(
        ["describe", "--tags", "--abbrev=0", "--match", "v*", f"{tag}^"],
        repository,
    )
    if result.returncode != 0:
        return None
    return result.stdout.strip() or None


def collect_subjects(tag: str, previous_tag: str | None, repository: Path) -> list[str]:
    revision = f"{previous_tag}..{tag}" if previous_tag else tag
    result = _git(["log", "--no-merges", "--pretty=format:%s", revision], repository)
    if result.returncode != 0:
        raise SystemExit(f"git log failed for {revision}: {result.stderr.strip()}")
    return [line for line in result.stdout.splitlines() if line.strip()]


def resolve_commit(tag: str, repository: Path) -> str:
    result = _git(["rev-parse", f"{tag}^{{commit}}"], repository)
    if result.returncode != 0:
        raise SystemExit(f"git rev-parse failed for {tag}: {result.stderr.strip()}")
    return result.stdout.strip()


def build_notes(
    tag: str,
    version: str,
    repository: Path,
    extra_notes: str = "",
) -> tuple[str, str]:
    previous_tag = resolve_previous_tag(tag, repository)
    subjects = collect_subjects(tag, previous_tag, repository)
    sections = collect_sections(subjects)
    source_commit = resolve_commit(tag, repository)
    markdown = render_markdown(
        tag=tag,
        version=version,
        sections=sections,
        source_commit=source_commit,
        previous_tag=previous_tag,
        extra_notes=extra_notes,
    )
    summary = render_updater_summary(
        version=version,
        sections=sections,
        extra_notes=extra_notes,
    )
    return markdown, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="Release tag, e.g. v0.1.5")
    parser.add_argument(
        "--version",
        help="SemVer version; defaults to tag without leading 'v'",
    )
    parser.add_argument(
        "--repository",
        default=".",
        help="Git repository root; defaults to current directory",
    )
    parser.add_argument(
        "--extra-notes",
        default="",
        help="Optional extra Markdown notes prepended above auto-classified commits",
    )
    parser.add_argument(
        "--out",
        help="Output path for Markdown release notes; writes to stdout when omitted",
    )
    parser.add_argument(
        "--summary-out",
        help="Optional output path for concise plain-text updater manifest notes",
    )
    arguments = parser.parse_args(argv)

    repository = Path(arguments.repository).resolve()
    version = arguments.version or arguments.tag.lstrip("v")
    markdown, summary = build_notes(
        tag=arguments.tag,
        version=version,
        repository=repository,
        extra_notes=arguments.extra_notes,
    )

    if arguments.out:
        output = Path(arguments.out)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(markdown, encoding="utf-8", newline="\n")
    else:
        sys.stdout.write(markdown)

    if arguments.summary_out:
        summary_output = Path(arguments.summary_out)
        summary_output.parent.mkdir(parents=True, exist_ok=True)
        summary_output.write_text(summary, encoding="utf-8", newline="\n")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
