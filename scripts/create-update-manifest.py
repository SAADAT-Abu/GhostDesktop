#!/usr/bin/env python3
# @author kongweiguang

"""Create and self-verify the signed Ed25519 GhostDesk update manifest (SignedEnvelopeV1 + UpdateManifestV1)."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
from datetime import datetime, timezone
from pathlib import Path


APP_ID = "ghostdesk"
SCHEMA_VERSION = 1
SIGNATURE_ALGORITHM = "Ed25519"
DOWNLOAD_URL_BASE = "https://github.com/SAADAT-Abu/GhostDesktop/releases/download"
MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
MAX_PAYLOAD_BYTES = 128 * 1024
MAX_ENVELOPE_BYTES = 256 * 1024
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$")

PLATFORM_ARTIFACTS: dict[str, tuple[str, str]] = {
    "windows-x86_64": ("windows-x86_64-setup.exe", "windows-setup-exe"),
    "macos-aarch64": ("macos-aarch64.app.tar.gz", "macos-app-tar-gz"),
    "macos-x86_64": ("macos-x86_64.app.tar.gz", "macos-app-tar-gz"),
    "linux-x86_64": ("linux-x86_64.AppImage", "linux-app-image"),
}

COMPANION_INSTALLER_SUFFIXES: tuple[str, ...] = (
    "macos-aarch64.dmg",
    "macos-x86_64.dmg",
    "linux-x86_64.deb",
    "linux-x86_64.rpm",
)


def resolve_openssl() -> str:
    explicit = os.environ.get("GHOSTDESK_OPENSSL")
    if explicit:
        path = Path(explicit)
        if path.is_file():
            return str(path)
        raise SystemExit(f"GHOSTDESK_OPENSSL does not point to an existing executable: {explicit}")

    discovered = shutil.which("openssl")
    if discovered:
        return discovered

    candidates: list[Path] = []
    for variable in ("ProgramFiles", "ProgramFiles(x86)"):
        root = os.environ.get(variable)
        if root:
            candidates.append(Path(root) / "Git" / "usr" / "bin" / "openssl.exe")
    candidates.append(Path("C:/Program Files/Git/usr/bin/openssl.exe"))
    for candidate in candidates:
        if candidate.is_file():
            return str(candidate)

    raise SystemExit(
        "OpenSSL was not found; install it, add it to PATH, or set GHOSTDESK_OPENSSL"
    )


def run_openssl(openssl_bin: str, args: list[str]) -> None:
    completed = subprocess.run(
        [openssl_bin, *args],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if completed.returncode != 0:
        stderr_text = completed.stderr.decode("utf-8", errors="replace").strip()
        raise SystemExit(
            f"openssl {' '.join(args[:2])} failed (exit {completed.returncode}): {stderr_text}"
        )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as artifact:
        for chunk in iter(lambda: artifact.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().lower()


def decode_public_key(encoded: str) -> bytes:
    trimmed = encoded.strip()
    if not trimmed:
        raise SystemExit("public key base64 must not be empty")
    try:
        key = base64.b64decode(trimmed, validate=True)
    except ValueError as error:
        raise SystemExit(f"invalid public key base64: {error}") from error
    if len(key) != 32:
        raise SystemExit(
            f"Ed25519 public key must decode to exactly 32 bytes, got {len(key)}"
        )
    return key


def collect_platform_assets(
    dist: Path, release_tag: str, *, verify_companion_installers: bool = False
) -> dict[str, dict[str, object]]:
    if not dist.is_dir():
        raise SystemExit(f"dist directory does not exist: {dist}")

    platforms: dict[str, dict[str, object]] = {}
    for platform_key, (suffix, archive_format) in PLATFORM_ARTIFACTS.items():
        filename = f"GhostDesk-{release_tag}-{suffix}"
        path = dist / filename
        if not path.is_file():
            raise SystemExit(f"required release artifact is missing: {path}")
        size = path.stat().st_size
        if size <= 0:
            raise SystemExit(f"required release artifact is empty: {path}")
        if size > MAX_ARCHIVE_BYTES:
            raise SystemExit(
                f"release artifact exceeds {MAX_ARCHIVE_BYTES} bytes limit: {path} ({size} bytes)"
            )
        platforms[platform_key] = {
            "url": f"{DOWNLOAD_URL_BASE}/{release_tag}/{filename}",
            "sha256": sha256_file(path),
            "size": size,
            "archive_format": archive_format,
        }

    if verify_companion_installers:
        for suffix in COMPANION_INSTALLER_SUFFIXES:
            filename = f"GhostDesk-{release_tag}-{suffix}"
            path = dist / filename
            if not path.is_file():
                raise SystemExit(f"required companion installer is missing: {path}")
            if path.stat().st_size <= 0:
                raise SystemExit(f"required companion installer is empty: {path}")

    return platforms


def sign_and_verify_envelope(
    payload: dict[str, object],
    private_key: Path,
    public_key: bytes,
) -> dict[str, object]:
    if not private_key.is_file():
        raise SystemExit(f"private key file does not exist: {private_key}")

    payload_bytes = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    if not payload_bytes or len(payload_bytes) > MAX_PAYLOAD_BYTES:
        raise SystemExit(
            f"manifest payload size out of bounds (1..={MAX_PAYLOAD_BYTES}): {len(payload_bytes)}"
        )

    openssl_bin = resolve_openssl()
    with tempfile.TemporaryDirectory(prefix="ghostdesk-update-sign-") as temp_dir:
        temp_path = Path(temp_dir)
        payload_path = temp_path / "payload.json"
        signature_path = temp_path / "signature.bin"
        public_der_path = temp_path / "public.der"

        payload_path.write_bytes(payload_bytes)

        run_openssl(
            openssl_bin,
            [
                "pkeyutl",
                "-sign",
                "-rawin",
                "-inkey",
                str(private_key),
                "-in",
                str(payload_path),
                "-out",
                str(signature_path),
            ],
        )

        run_openssl(
            openssl_bin,
            [
                "pkey",
                "-in",
                str(private_key),
                "-pubout",
                "-outform",
                "DER",
                "-out",
                str(public_der_path),
            ],
        )

        public_der = public_der_path.read_bytes()
        expected_der_len = len(ED25519_SPKI_PREFIX) + 32
        if len(public_der) != expected_der_len or not public_der.startswith(
            ED25519_SPKI_PREFIX
        ):
            raise SystemExit(
                "private key is not a valid Ed25519 key (unexpected SubjectPublicKeyInfo DER)"
            )
        if public_der[-32:] != public_key:
            raise SystemExit(
                "private key does not match the configured --public-key-base64"
            )

        run_openssl(
            openssl_bin,
            [
                "pkeyutl",
                "-verify",
                "-rawin",
                "-pubin",
                "-inkey",
                str(public_der_path),
                "-keyform",
                "DER",
                "-in",
                str(payload_path),
                "-sigfile",
                str(signature_path),
            ],
        )

        signature = signature_path.read_bytes()

    if len(signature) != 64:
        raise SystemExit(f"Ed25519 signature must be 64 bytes, got {len(signature)}")

    return {
        "schema_version": SCHEMA_VERSION,
        "algorithm": SIGNATURE_ALGORITHM,
        "payload": base64.b64encode(payload_bytes).decode("ascii"),
        "signature": base64.b64encode(signature).decode("ascii"),
    }


def write_envelope(path: Path, envelope: dict[str, object]) -> None:
    rendered = json.dumps(envelope, ensure_ascii=False, indent=2) + "\n"
    encoded = rendered.encode("utf-8")
    if len(encoded) > MAX_ENVELOPE_BYTES:
        raise SystemExit(
            f"signed envelope exceeds {MAX_ENVELOPE_BYTES} bytes limit ({len(encoded)} bytes)"
        )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(rendered, encoding="utf-8", newline="\n")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Create and self-verify GhostDesk Ed25519 signed update manifest (v1)."
    )
    parser.add_argument("--version", required=True, help="SemVer version, e.g. 0.1.0")
    parser.add_argument(
        "--release-tag", required=True, help="Git release tag, must equal v<version>"
    )
    parser.add_argument(
        "--dist",
        type=Path,
        required=True,
        help="Directory containing all four platform release archives",
    )
    parser.add_argument(
        "--private-key",
        type=Path,
        required=True,
        help="Path to PKCS#8 Ed25519 private key PEM file",
    )
    parser.add_argument(
        "--public-key-base64",
        required=True,
        help="Base64-encoded 32-byte raw Ed25519 public key",
    )
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="Output path for ghostdesk-update-manifest.json",
    )
    parser.add_argument("--notes", default="", help="Optional release notes summary")
    parser.add_argument(
        "--notes-file",
        type=Path,
        default=None,
        help="Optional UTF-8 file containing release notes summary (mutually exclusive with --notes)",
    )
    parser.add_argument(
        "--paused",
        action="store_true",
        help="Mark this manifest as paused so clients do not auto-prompt updates",
    )
    parser.add_argument(
        "--require-installers",
        action="store_true",
        help="Also verify companion user installers (macOS DMG and Linux DEB) exist in --dist",
    )
    return parser.parse_args()


def resolve_notes(notes: str, notes_file: Path | None) -> str:
    if notes and notes_file is not None:
        raise SystemExit("--notes and --notes-file cannot be used together")
    if notes_file is not None:
        if not notes_file.is_file():
            raise SystemExit(f"notes file does not exist: {notes_file}")
        return notes_file.read_text(encoding="utf-8").strip()
    return notes.strip()


def main() -> None:
    args = parse_args()

    if not VERSION_RE.fullmatch(args.version):
        raise SystemExit(f"invalid version format: {args.version!r}")
    if args.release_tag != f"v{args.version}":
        raise SystemExit(
            f"release tag ({args.release_tag!r}) must exactly match v{args.version}"
        )

    notes = resolve_notes(args.notes, args.notes_file)
    public_key = decode_public_key(args.public_key_base64)
    platforms = collect_platform_assets(
        args.dist,
        args.release_tag,
        verify_companion_installers=args.require_installers,
    )
    published_at = (
        datetime.now(timezone.utc)
        .replace(microsecond=0)
        .isoformat()
        .replace("+00:00", "Z")
    )

    payload: dict[str, object] = {
        "schema_version": SCHEMA_VERSION,
        "app": APP_ID,
        "version": args.version,
        "release_tag": args.release_tag,
        "published_at": published_at,
        "notes": notes,
        "paused": args.paused,
        "platforms": platforms,
    }

    envelope = sign_and_verify_envelope(payload, args.private_key, public_key)
    write_envelope(args.output, envelope)


if __name__ == "__main__":
    main()
