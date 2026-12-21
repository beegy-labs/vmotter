#!/usr/bin/python3
"""Enroll or renew a local VMOtter management client identity."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener
import uuid

from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def openssl(*arguments):
    return subprocess.run(
        ["openssl", *map(str, arguments)], check=True, capture_output=True, timeout=8,
    ).stdout


def replace(identity, content):
    owner = identity.stat() if identity.exists() else None
    try:
        with tempfile.NamedTemporaryFile(dir=identity.parent, mode="wb", delete=False) as output:
            name = output.name
            if owner is not None and os.geteuid() == 0:
                os.fchown(output.fileno(), owner.st_uid, owner.st_gid)
            os.fchmod(output.fileno(), 0o600)
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(name, identity)
        parent = os.open(identity.parent, os.O_DIRECTORY)
        try:
            os.fsync(parent)
        finally:
            os.close(parent)
    finally:
        if "name" in locals():
            Path(name).unlink(missing_ok=True)


def issue(options):
    target = urlsplit(options.origin)
    if (target.scheme != "https" or not target.hostname or target.username or target.password
            or target.path not in ("", "/") or target.query or target.fragment):
        raise ValueError("use an HTTPS Master origin")
    identity = options.identity
    client_ca = options.client_ca or options.ca
    if not identity.is_absolute() or not options.ca.is_absolute() or not client_ca.is_absolute() or identity.is_symlink():
        raise ValueError("use absolute credential paths and a regular identity file")
    if options.mode == "enroll" and identity.exists():
        raise ValueError("use renew for an installed identity")
    lock = os.open(identity.with_suffix(".lock"), os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if options.mode == "enroll" and identity.exists():
            raise ValueError("use renew for an installed identity")
        suffix = str(options.registration_id) if options.mode == "enroll" else "renew"
        pending = identity.with_name(identity.name + ".pending-" + suffix)
        pending.mkdir(mode=0o700, exist_ok=True)
        if pending.is_symlink() or pending.stat().st_mode & 0o077:
            raise ValueError("pending credentials require a private directory")
        key, csr = pending / "key", pending / "request"
        if key.is_symlink() or csr.is_symlink():
            raise ValueError("invalid pending credential paths")
        if not key.is_file() or not csr.is_file():
            openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                    "-keyout", key, "-out", csr, "-subj", "/CN=vmotter-observation")
        payload = {"csr": csr.read_text()}
        context = ssl.create_default_context(cafile=str(options.ca))
        if options.mode == "enroll":
            payload["registration_id"] = suffix
            payload["registration_token"] = sys.stdin.read(1024).strip()
            if len(payload["registration_token"]) != 43:
                raise ValueError("enter the one-time registration token on standard input")
        else:
            context.load_cert_chain(identity)
        client = build_opener(ProxyHandler({}), HTTPSHandler(context=context), NoRedirect())
        request = Request(options.origin.rstrip("/") + "/api/internal/monitor/v1/" + options.mode,
                          data=json.dumps(payload).encode(), headers={"Content-Type": "application/json"})
        with client.open(request, timeout=12) as response:
            raw = response.read(128 * 1024 + 1)
        if len(raw) > 128 * 1024:
            raise ValueError("oversized certificate response")
        grant = json.loads(raw)
        with tempfile.TemporaryDirectory(dir=pending) as location:
            leaf = Path(location) / "leaf"
            chain = Path(location) / "chain"
            leaf.write_text(grant["certificate"])
            chain.write_text(grant["trust_chain"])
            openssl("verify", "-purpose", "sslclient", "-CAfile", client_ca, "-untrusted", chain, leaf)
            actual = openssl("x509", "-in", leaf, "-noout", "-pubkey")
            if actual != openssl("pkey", "-in", key, "-pubout"):
                raise ValueError("certificate key mismatch")
            replace(identity, leaf.read_bytes() + chain.read_bytes() + key.read_bytes())
        key.unlink()
        csr.unlink()
        pending.rmdir()
        return {name: grant[name] for name in ("registration_id", "source_id", "role", "valid_until_ms")}
    finally:
        os.close(lock)


def renew_if_due(config):
    settings = json.loads(config.read_text())
    options = argparse.Namespace(
        mode="renew",
        origin=settings["origin"],
        identity=Path(settings["identity"]),
        ca=Path(settings["ca"]),
        client_ca=Path(settings["client_ca"]) if settings.get("client_ca") else None,
    )
    if not options.identity.is_absolute() or options.identity.is_symlink():
        raise ValueError("invalid identity file")
    # The issued leaf lives for one day. Check hourly and rotate six hours before expiry.
    result = subprocess.run(
        ["openssl", "x509", "-in", options.identity, "-noout", "-checkend", "21600"],
        capture_output=True, timeout=8,
    )
    if result.returncode != 0:
        return issue(options)
    return None


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("enroll", "renew", "renew-if-due"))
    parser.add_argument("--config", type=Path)
    parser.add_argument("--origin")
    parser.add_argument("--ca", type=Path, help="CA that authenticates the Master HTTPS server")
    parser.add_argument("--client-ca", type=Path, help="CA that signs observer client credentials, defaults to --ca")
    parser.add_argument("--identity", type=Path)
    parser.add_argument("--registration-id", type=uuid.UUID)
    options = parser.parse_args()
    if options.mode == "renew-if-due":
        if options.config is None or any((options.origin, options.ca, options.client_ca,
                                          options.identity, options.registration_id)):
            parser.error("renew-if-due requires only --config")
    elif options.config or not all((options.origin, options.ca, options.identity)):
        parser.error("enroll and renew require --origin, --ca and --identity")
    elif (options.mode == "enroll") != (options.registration_id is not None):
        parser.error("only enroll requires --registration-id")
    try:
        grant = renew_if_due(options.config) if options.mode == "renew-if-due" else issue(options)
        if grant is not None:
            print(json.dumps(grant))
    except HTTPError as error:
        sys.exit(f"Observation identity request returned HTTP {error.code}")
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        sys.exit("Observation identity could not be installed; pending credentials were retained")


if __name__ == "__main__":
    main()
