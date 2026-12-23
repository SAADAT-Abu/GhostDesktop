#!/usr/bin/env bash
# @author kongweiguang
#
# Installs the package in a clean Fedora container, so a dependency that Fedora does not have fails
# here and not on a user's computer.

set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage: $0 <package.rpm> <expected-version> [fedora-image]" >&2
    exit 2
fi

RPM="$(readlink -f "$1")"
EXPECTED="$2"
IMAGE="${3:-registry.fedoraproject.org/fedora:latest}"
ENGINE="${CONTAINER_ENGINE:-docker}"

"$ENGINE" run --rm --security-opt label=disable -e EXPECTED="$EXPECTED" \
    -v "$RPM:/ghostdesk.rpm:ro" "$IMAGE" bash -euc '
    dnf install -y --setopt=install_weak_deps=False /ghostdesk.rpm
    [[ "$(ghostdesk --version)" == "GhostDesk $EXPECTED" ]]
    [[ "$(ghostdesk-host --version)" == "ghostdesk-host $EXPECTED" ]]
    dnf remove -y ghostdesk
    [[ ! -e /usr/bin/ghostdesk && ! -e /usr/bin/ghostdesk-host ]]
'
echo "Fedora install lifecycle smoke passed."
