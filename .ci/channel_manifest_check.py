#!/usr/bin/env python3
"""Prove this checkout against the ccid its own channel.json names.

Runners execute the ccid that ``channel.json`` on main selects (see the
rendered shim: ``$CCID_TOOL_URL/<revision>/ccid-<triple>``, verified by
sha256, from ``$CCID_TOOL_ROOT/ccid/<revision>/<triple>/ccid`` or the
runner's ``ccid-channel/tools`` cache). A commit that changes
``channel.json`` (its ``default``/``linux`` row) or ``.ci/ccid.toml`` must
therefore be proven against the ccid the channel will name *after* the
commit, before it lands: on 2026-12-18 a new ``cache_inputs_measured``
field in ``.ci/ccid.toml`` landed while the channel still named a ccid
that predated the field, and CI stayed red (``unknown field``, exit 2)
until the channel moved.

This check reads the ``default``/``linux`` row of the ``channel.json`` in
the checkout, obtains that release binary the way the shim does, verifies
its sha256, and runs with it ``render --check`` on this checkout -- the
cheapest command a runner runs first that parses the whole manifest. It
fails naming the channel row and the error. When the binary already
running this check is that release, it is a no-op: that binary already
parsed this manifest to run the check.

Offline fixture overrides (used by ``channel_manifest_check_test.py``):
``CCID_CHANNEL_CHECK_CHANNEL`` names another channel file and
``CCID_CHANNEL_CHECK_BINARY`` a local file to verify and run instead of
fetching the release.
"""

import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROW_HINT = "channel row classes.linux (else default)"
FAIL_PREFIX = "channel-manifest check"


def fail(row_label, revision, message):
    print(
        f"{FAIL_PREFIX}: {row_label} (revision {revision}): {message}",
        file=sys.stderr,
    )
    raise SystemExit(1)


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def triple(environment):
    return environment.get("CCID_TOOL_TRIPLE") or (
        f"{platform.machine()}-unknown-linux-gnu"
    )


def channel_row(document):
    """(label, revision, sha256) for the linux class, else the default."""
    classes = document.get("classes")
    if isinstance(classes, dict) and isinstance(classes.get("linux"), dict):
        label, row = "classes.linux", classes["linux"]
    elif isinstance(document.get("default"), dict):
        label, row = "default", document["default"]
    else:
        fail(ROW_HINT, "<none>", "channel.json names no default/linux row")
    revision, sha256 = row.get("revision"), row.get("sha256")
    if not (
        isinstance(revision, str)
        and len(revision) == 40
        and all(c in "0123456789abcdef" for c in revision)
    ):
        fail(label, revision, "revision is not a full lowercase commit id")
    if not (
        isinstance(sha256, str)
        and len(sha256) == 64
        and all(c in "0123456789abcdef" for c in sha256)
    ):
        fail(label, revision, "sha256 is not a lowercase hex digest")
    return label, revision, sha256


def run(binary, args, environment):
    return subprocess.run(
        [str(binary), *args],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        env=environment,
    )


def child_environment(environment):
    # A ccid subprocess refuses an empty CCID_PLACEMENT_FILE; the variable
    # is this runner's placement plumbing, never an input of the proof.
    # The fixture overrides must not leak into the release binary either.
    cleaned = dict(environment)
    for key in (
        "CCID_PLACEMENT_FILE",
        "CCID_CHANNEL_CHECK_CHANNEL",
        "CCID_CHANNEL_CHECK_BINARY",
        "CCID_CHANNEL_CHECK_REPO",
    ):
        cleaned.pop(key, None)
    return cleaned


def running_binary(environment):
    """The binary running this check, if it can be named: CCID_BIN, else
    the parent process (ccid runs its checks)."""
    named = environment.get("CCID_BIN")
    if named and os.path.isfile(named) and os.access(named, os.X_OK):
        return Path(named)
    parent_exe = Path(f"/proc/{os.getppid()}/exe")
    if parent_exe.is_file():
        return parent_exe
    return None


def tool_url(root, environment):
    base = environment.get("CCID_TOOL_URL")
    if base:
        return base.rstrip("/")
    release = root / ".ci" / "release.json"
    try:
        document = json.loads(release.read_text())
        origin = document["endpoint"]["origin"].rstrip("/")
        return f"{origin}/api/packages/{document['owner']}/generic/{document['package']}"
    except Exception as error:  # noqa: BLE001 - reported as the check's failure
        fail(
            ROW_HINT,
            "<none>",
            f"CCID_TOOL_URL is not set and {release} gives no package base: {error}",
        )


def cache_candidates(root, environment, revision, name):
    candidates = []
    tool_root = environment.get("CCID_TOOL_ROOT")
    if tool_root:
        candidates.append(Path(tool_root) / "ccid" / revision / name / "ccid")
    cache_home = environment.get("XDG_CACHE_HOME") or str(
        Path(environment.get("HOME", "/tmp")) / ".cache"
    )
    candidates.append(
        Path(cache_home) / "ccid-channel" / "tools" / revision / name / "ccid"
    )
    return candidates


def fetch_binary(root, environment, label, revision, sha256, name):
    """Fetch the release by digest, shim-style: into the first writable
    tool/cache directory by temp file and rename, else a fresh temp dir."""
    url = f"{tool_url(root, environment)}/{revision}/ccid-{name}"
    destinations = [
        candidate.parent for candidate in cache_candidates(root, environment, revision, name)
    ]
    last_error = None
    for directory in destinations:
        try:
            directory.mkdir(parents=True, exist_ok=True)
            if not os.access(directory, os.W_OK):
                continue
            return download(url, directory / "ccid", label, revision, sha256)
        except OSError as error:
            last_error = error
    try:
        directory = Path(tempfile.mkdtemp(prefix="ccid-channel-fetch-"))
        return download(url, directory / "ccid", label, revision, sha256)
    except OSError as error:
        fail(
            label,
            revision,
            f"cannot fetch or store the release from {url}: {last_error or error}",
        )


def download(url, destination, label, revision, sha256):
    # -q first, as the shim: no ~/.curlrc. The digest is the guard.
    handle, part = tempfile.mkstemp(prefix=destination.name + ".", dir=destination.parent)
    os.close(handle)
    part = Path(part)
    try:
        result = subprocess.run(
            [
                "curl", "-q", "--fail", "--silent", "--show-error",
                "--location", "--max-time", "300",
                "--output", str(part), url,
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            fail(label, revision, f"fetching {url} failed: {result.stderr.strip()}")
        actual = sha256_of(part)
        if actual != sha256:
            fail(
                label,
                revision,
                f"{url} has sha256 {actual}, channel names {sha256}",
            )
        os.chmod(part, 0o555)
        os.replace(part, destination)
    finally:
        if part.exists():
            part.unlink()
    return destination


def verified(path, label, revision, sha256, what, environment):
    try:
        actual = sha256_of(path)
    except OSError as error:
        fail(label, revision, f"{what} {path} cannot be read: {error}")
    if actual != sha256:
        fail(
            label,
            revision,
            f"{what} {path} has sha256 {actual}, channel names {sha256}",
        )
    result = run(path, ["source-revision"], environment)
    if result.returncode != 0 or result.stdout.strip() != revision:
        fail(
            label,
            revision,
            f"{what} {path} does not report source-revision {revision}: "
            f"{(result.stdout + result.stderr).strip()}",
        )
    return path


def main():
    environment = dict(os.environ)
    script_root = Path(__file__).resolve().parent.parent
    root = Path(environment.get("CCID_CHANNEL_CHECK_REPO") or script_root)
    channel_path = Path(
        environment.get("CCID_CHANNEL_CHECK_CHANNEL") or root / "channel.json"
    )
    if not channel_path.is_file():
        fail(ROW_HINT, "<none>", f"no channel file at {channel_path}")
    try:
        document = json.loads(channel_path.read_text())
    except Exception as error:  # noqa: BLE001 - reported as the check's failure
        fail(ROW_HINT, "<none>", f"{channel_path} is not JSON: {error}")
    if not isinstance(document, dict):
        fail(ROW_HINT, "<none>", f"{channel_path} is not a channel object")
    label, revision, sha256 = channel_row(document)
    name = triple(environment)
    child = child_environment(environment)

    # The binary already running this check: if it is the channel release,
    # it parsed this manifest to get here, so there is nothing to prove.
    running = running_binary(environment)
    if running is not None:
        try:
            if sha256_of(running) == sha256:
                result = run(running, ["source-revision"], child)
                if result.returncode == 0 and result.stdout.strip() == revision:
                    print(
                        f"{FAIL_PREFIX}: no-op: the running ccid is "
                        f"{label} revision {revision} (sha256 verified); "
                        "it already parsed .ci/ccid.toml to run this check"
                    )
                    return 0
        except OSError:
            pass

    override = environment.get("CCID_CHANNEL_CHECK_BINARY")
    if override:
        binary = verified(
            Path(override), label, revision, sha256, "fixture binary", child
        )
    else:
        binary = None
        for candidate in cache_candidates(root, environment, revision, name):
            if candidate.is_file() and sha256_of(candidate) == sha256:
                binary = verified(candidate, label, revision, sha256, "cached ccid", child)
                break
        if binary is None:
            binary = fetch_binary(root, environment, label, revision, sha256, name)
            binary = verified(binary, label, revision, sha256, "fetched ccid", child)

    result = run(
        binary,
        ["render", "--repo", str(root), "--manifest", ".ci/ccid.toml", "--check"],
        child,
    )
    if result.returncode != 0:
        detail = (result.stdout + result.stderr).strip()
        fail(
            label,
            revision,
            f"ccid {revision} cannot parse/render this checkout "
            f"(`render --check` exited {result.returncode}): {detail}",
        )
    print(
        f"{FAIL_PREFIX}: ok: {label} revision {revision} ({binary}) "
        "parses .ci/ccid.toml and renders this checkout"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
