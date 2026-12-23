#!/usr/bin/env python3
# @author kongweiguang
"""Self-test for generate-release-notes.py: sorting, duplicates, summary, extra notes and tag ranges."""

from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "generate-release-notes.py"

spec = importlib.util.spec_from_file_location("generate_release_notes", SCRIPT)
assert spec is not None and spec.loader is not None
notes_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notes_mod)


def _git(repo: Path, *args: str) -> None:
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            *args,
        ],
        cwd=repo,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )


def test_classification_and_deduplication() -> None:
    assert notes_mod.classify("feat(drivers,ui): add a separate drivers tab") == (
        "New features",
        "add a separate drivers tab",
    )
    assert notes_mod.classify("fix(media/audio)!: correct 5.1 mixing") == (
        "Fixes",
        "correct 5.1 mixing",
    )
    assert notes_mod.classify("docs(readme): add English docs") == ("Improvements", "add English docs")
    assert notes_mod.classify("chore(release): bump the workspace to 0.1.5") is None
    assert notes_mod.classify("manual note") == ("Improvements", "manual note")

    sections = notes_mod.collect_sections(
        [
            "feat(ui): add drivers tab",
            "feat(ui): add drivers tab",
            "fix(net): correct reconnect race",
            "chore(release): bump version",
            "perf(media): reduce first frame delay",
        ]
    )
    assert sections["New features"] == ["add drivers tab"]
    assert sections["Fixes"] == ["correct reconnect race"]
    assert sections["Improvements"] == ["reduce first frame delay"]


def test_git_tag_range_and_cli_outputs() -> None:
    with tempfile.TemporaryDirectory(prefix="ghostdesk-notes-test-") as tmp:
        repo = Path(tmp) / "repo"
        repo.mkdir()
        _git(repo, "init")
        (repo / "README.md").write_text("init\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "feat: initial version")
        _git(repo, "tag", "v0.1.0")

        (repo / "README.md").write_text("v0.1.1\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "feat(ui): add a separate drivers tab")
        (repo / "README.md").write_text("v0.1.1-fix\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "fix(transfer): support dragging folders")
        (repo / "README.md").write_text("v0.1.1-chore\n", encoding="utf-8")
        _git(repo, "add", "README.md")
        _git(repo, "commit", "-m", "chore(release): bump version to 0.1.1")
        _git(repo, "tag", "v0.1.1")

        notes_out = Path(tmp) / "release-notes.md"
        summary_out = Path(tmp) / "release-summary.txt"
        subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--tag",
                "v0.1.1",
                "--repository",
                str(repo),
                "--extra-notes",
                "This release improves driver management and drag and drop.",
                "--out",
                str(notes_out),
                "--summary-out",
                str(summary_out),
            ],
            check=True,
        )

        markdown = notes_out.read_text(encoding="utf-8")
        assert "## GhostDesk v0.1.1" in markdown
        assert "This release improves driver management and drag and drop." in markdown
        assert "### New features\n\n- add a separate drivers tab" in markdown
        assert "### Fixes\n\n- support dragging folders" in markdown
        assert "initial version" not in markdown
        assert "bump version" not in markdown
        assert "### Improvements" not in markdown
        assert "GhostDesk-v0.1.1-windows-x86_64-setup.exe" in markdown
        assert "GhostDesk-v0.1.1-macos-aarch64.dmg" in markdown
        assert "GhostDesk-v0.1.1-macos-aarch64.app.tar.gz" in markdown
        assert "GhostDesk-v0.1.1-macos-x86_64.dmg" in markdown
        assert "GhostDesk-v0.1.1-macos-x86_64.app.tar.gz" in markdown
        assert "macOS 13.0" in markdown
        assert "14.2+" in markdown
        assert "ad-hoc" in markdown
        assert "remove the old entry" in markdown
        assert "add and authorize the current GhostDesk again" in markdown
        assert "tccutil reset" in markdown
        assert "SmartScreen" in markdown
        assert "compare/v0.1.0...v0.1.1" in markdown

        summary = summary_out.read_text(encoding="utf-8")
        summary_lines = [line for line in summary.splitlines() if line.strip()]
        assert summary_lines[0] == "This release improves driver management and drag and drop."
        assert "[New features] add a separate drivers tab" in summary_lines
        assert "[Fixes] support dragging folders" in summary_lines


def main() -> None:
    test_classification_and_deduplication()
    test_git_tag_range_and_cli_outputs()
    print("generate-release-notes.py self-tests passed.")


if __name__ == "__main__":
    main()
