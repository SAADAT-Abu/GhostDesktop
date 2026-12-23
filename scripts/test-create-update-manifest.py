#!/usr/bin/env python3
# @author kongweiguang

"""Self-test for create-update-manifest.py: temporary keys, fake packages, signature and missing-file checks."""

from __future__ import annotations

import base64
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "create-update-manifest.py"
sys.path.insert(0, str(ROOT / "scripts"))
import importlib.util  # noqa: E402

spec = importlib.util.spec_from_file_location("create_update_manifest", SCRIPT)
assert spec is not None and spec.loader is not None
manifest_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(manifest_mod)


def generate_ephemeral_ed25519_keypair(temp_dir: Path) -> tuple[Path, str]:
    openssl_bin = manifest_mod.resolve_openssl()
    priv_pem = temp_dir / "test-ed25519.pem"
    pub_der = temp_dir / "test-ed25519.pub.der"
    manifest_mod.run_openssl(
        openssl_bin, ["genpkey", "-algorithm", "ED25519", "-out", str(priv_pem)]
    )
    manifest_mod.run_openssl(
        openssl_bin,
        ["pkey", "-in", str(priv_pem), "-pubout", "-outform", "DER", "-out", str(pub_der)],
    )
    raw_pub = pub_der.read_bytes()[-32:]
    return priv_pem, base64.b64encode(raw_pub).decode("ascii")


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="ghostdesk-manifest-test-") as tmp:
        tmp_path = Path(tmp)
        priv_key, pub_b64 = generate_ephemeral_ed25519_keypair(tmp_path)
        dist = tmp_path / "dist"
        dist.mkdir()

        tag = "v0.2.0"
        mac_arm_bytes = b"fake-macos-arm64-app-archive"
        mac_x64_bytes = b"fake-macos-x86_64-intel-app-archive-distinct"
        (dist / f"GhostDesk-{tag}-windows-x86_64-setup.exe").write_bytes(b"MZ-fake-inno-installer")
        (dist / f"GhostDesk-{tag}-macos-aarch64.app.tar.gz").write_bytes(mac_arm_bytes)
        (dist / f"GhostDesk-{tag}-macos-aarch64.dmg").write_bytes(b"fake-macos-arm64-dmg")
        (dist / f"GhostDesk-{tag}-linux-x86_64.rpm").write_bytes(b"fake-linux-rpm")
        (dist / f"GhostDesk-{tag}-macos-x86_64.app.tar.gz").write_bytes(mac_x64_bytes)
        (dist / f"GhostDesk-{tag}-macos-x86_64.dmg").write_bytes(b"fake-macos-x86_64-dmg")
        (dist / f"GhostDesk-{tag}-linux-x86_64.AppImage").write_bytes(b"\x7fELF-fake-appimage")
        (dist / f"GhostDesk-{tag}-linux-x86_64.deb").write_bytes(b"fake-linux-deb")

        notes_file = tmp_path / "release-summary.txt"
        notes_file.write_text("[New features] native installer update check\n[Fixes] pass the summary through\n", encoding="utf-8")

        output = tmp_path / "ghostdesk-update-manifest.json"
        subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--require-installers",
                "--notes-file",
                str(notes_file),
                "--output",
                str(output),
            ],
            check=True,
        )

        envelope = json.loads(output.read_text(encoding="utf-8"))
        assert envelope["schema_version"] == 1
        assert envelope["algorithm"] == "Ed25519"
        payload = json.loads(base64.b64decode(envelope["payload"]).decode("utf-8"))
        assert payload["app"] == "ghostdesk"
        assert payload["version"] == "0.2.0"
        assert payload["notes"] == "[New features] native installer update check\n[Fixes] pass the summary through"
        assert payload["platforms"]["windows-x86_64"]["archive_format"] == "windows-setup-exe"
        assert payload["platforms"]["windows-x86_64"]["url"].endswith(
            "/v0.2.0/GhostDesk-v0.2.0-windows-x86_64-setup.exe"
        )
        assert set(payload["platforms"].keys()) == {
            "windows-x86_64",
            "macos-aarch64",
            "macos-x86_64",
            "linux-x86_64",
        }
        assert payload["platforms"]["macos-aarch64"]["archive_format"] == "macos-app-tar-gz"
        assert payload["platforms"]["macos-aarch64"]["url"].endswith(
            "/v0.2.0/GhostDesk-v0.2.0-macos-aarch64.app.tar.gz"
        )
        assert payload["platforms"]["macos-aarch64"]["size"] == len(mac_arm_bytes)
        assert payload["platforms"]["macos-aarch64"]["sha256"] == manifest_mod.sha256_file(
            dist / f"GhostDesk-{tag}-macos-aarch64.app.tar.gz"
        )
        assert payload["platforms"]["macos-x86_64"]["archive_format"] == "macos-app-tar-gz"
        assert payload["platforms"]["macos-x86_64"]["url"].endswith(
            "/v0.2.0/GhostDesk-v0.2.0-macos-x86_64.app.tar.gz"
        )
        assert payload["platforms"]["macos-x86_64"]["size"] == len(mac_x64_bytes)
        assert payload["platforms"]["macos-x86_64"]["sha256"] == manifest_mod.sha256_file(
            dist / f"GhostDesk-{tag}-macos-x86_64.app.tar.gz"
        )
        assert (
            payload["platforms"]["macos-x86_64"]["sha256"]
            != payload["platforms"]["macos-aarch64"]["sha256"]
        )
        assert (
            payload["platforms"]["macos-x86_64"]["size"]
            != payload["platforms"]["macos-aarch64"]["size"]
        )
        assert payload["platforms"]["linux-x86_64"]["archive_format"] == "linux-app-image"
        assert payload["platforms"]["linux-x86_64"]["url"].endswith(
            "/v0.2.0/GhostDesk-v0.2.0-linux-x86_64.AppImage"
        )

        (dist / f"GhostDesk-{tag}-linux-x86_64.deb").unlink()
        failed = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--require-installers",
                "--output",
                str(tmp_path / "should-fail.json"),
            ],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert failed.returncode != 0, "missing companion .deb must fail when --require-installers is set"

        (dist / f"GhostDesk-{tag}-linux-x86_64.deb").write_bytes(b"fake-linux-deb")
        (dist / f"GhostDesk-{tag}-macos-x86_64.dmg").unlink()
        failed_x64_dmg = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--require-installers",
                "--output",
                str(tmp_path / "should-fail-x64-dmg.json"),
            ],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert (
            failed_x64_dmg.returncode != 0
        ), "missing companion macos-x86_64.dmg must fail when --require-installers is set"

        (dist / f"GhostDesk-{tag}-macos-x86_64.dmg").write_bytes(b"fake-macos-x86_64-dmg")
        (dist / f"GhostDesk-{tag}-macos-x86_64.app.tar.gz").unlink()
        failed_x64_missing = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--output",
                str(tmp_path / "should-fail-x64-missing.json"),
            ],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert (
            failed_x64_missing.returncode != 0
        ), "missing macos-x86_64.app.tar.gz must fail manifest generation"

        (dist / f"GhostDesk-{tag}-macos-x86_64.app.tar.gz").write_bytes(b"")
        failed_x64_empty = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--output",
                str(tmp_path / "should-fail-x64-empty.json"),
            ],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert (
            failed_x64_empty.returncode != 0
        ), "empty macos-x86_64.app.tar.gz must fail manifest generation"

        (dist / f"GhostDesk-{tag}-macos-x86_64.app.tar.gz").write_bytes(mac_x64_bytes)
        (dist / f"GhostDesk-{tag}-windows-x86_64-setup.exe").unlink()
        (dist / f"GhostDesk-{tag}-windows-x86_64.zip").write_bytes(b"PK-legacy-portable-zip")
        failed_portable_zip = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--version",
                "0.2.0",
                "--release-tag",
                tag,
                "--dist",
                str(dist),
                "--private-key",
                str(priv_key),
                "--public-key-base64",
                pub_b64,
                "--output",
                str(tmp_path / "should-fail-win-zip.json"),
            ],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert (
            failed_portable_zip.returncode != 0
        ), "legacy Windows portable .zip must not satisfy windows-setup-exe artifact requirement"

    print("create-update-manifest.py self-tests passed.")


if __name__ == "__main__":
    main()
