#!/usr/bin/python3
"""Collect classified serial diagnostics from the leased libvirt domains."""

import contextlib
import hashlib
import json
import os
import re
from pathlib import Path
import sqlite3
import ssl
import stat
import subprocess
import sys
import time
import uuid
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import (
    HTTPSHandler,
    HTTPRedirectHandler,
    ProxyHandler,
    Request,
    build_opener,
)
from xml.etree import ElementTree


MAX_PENDING = 8192
MAX_LINE_BYTES = 4096
MAX_LINES_PER_FILE = 64
MAX_AGE_MS = 3 * 86400 * 1000

SCHEMA = """
CREATE TABLE IF NOT EXISTS cursor (
    resource TEXT PRIMARY KEY, generation INTEGER NOT NULL,
    device INTEGER NOT NULL, inode INTEGER NOT NULL, file_generation INTEGER NOT NULL,
    offset INTEGER NOT NULL, marker BLOB NOT NULL, continued INTEGER NOT NULL, private_block INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS pending (
    id TEXT PRIMARY KEY, resource TEXT NOT NULL, generation INTEGER NOT NULL,
    observed_at INTEGER NOT NULL, code TEXT NOT NULL, text TEXT
);
CREATE INDEX IF NOT EXISTS pending_resource ON pending(resource, generation, observed_at);
CREATE TABLE IF NOT EXISTS poll_position (singleton INTEGER PRIMARY KEY CHECK (singleton=1), resource TEXT NOT NULL);
"""


def now_ms():
    return time.time_ns() // 1_000_000


def classify(line):
    line = line[:MAX_LINE_BYTES].lower()
    if b"kernel panic" in line:
        return "kernel_panic"
    if b"mount failed" in line or b"filesystem error" in line:
        return "filesystem_failure"
    if b"cloud-init" in line and (b"failed" in line or b"error" in line):
        return "provisioning_failure"
    if b"failed to start" in line:
        return "service_failure"
    if b"linux version " in line or b"booting linux" in line:
        return "boot"
    return "suppressed"


SECRET_WORDS = (
    "password", "passwd", "passphrase", "secret", "token", "authorization", "bearer",
    "credential", "private key", "api_key", "api-key", "ssh-rsa", "ssh-ed25519",
    "-----begin", "-----end", "ghp_", "gho_", "akia", "://",
)
OPAQUE_WORD = re.compile(r"[A-Za-z0-9_+/=\-]{32,}")


def seen_text(line, private_block):
    line = line.removesuffix(b"\n").removesuffix(b"\r")
    try:
        source = line.decode("utf-8")
    except UnicodeDecodeError:
        return None, private_block
    lower = source.lower()
    if "-----begin" in lower and "private key" in lower:
        return None, True
    if "-----end" in lower and "private key" in lower:
        return None, False
    # Emit only printable UTF-8 and reject credential-like lines in their entirety.
    if (private_block or len(line) > 2048 or not source or not source.isprintable()
            or any(marker in lower for marker in SECRET_WORDS) or OPAQUE_WORD.search(source)):
        return None, private_block
    return source, private_block


@contextlib.contextmanager
def open_console(root, filename):
    parts = Path(filename).relative_to(root).parts
    if not parts or any(part in (".", "..") for part in parts) or parts[-1] != "console.log":
        raise ValueError("invalid console file")
    with contextlib.ExitStack() as stack:
        flags = os.O_DIRECTORY | os.O_NOFOLLOW
        parent = os.open(root, flags)
        stack.callback(os.close, parent)
        for component in parts[:-1]:
            parent = os.open(component, flags, dir_fd=parent)
            stack.callback(os.close, parent)
        fd = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        with os.fdopen(fd, "rb") as file:
            if not stat.S_ISREG(os.fstat(file.fileno()).st_mode):
                raise ValueError("serial source is not a file")
            yield file


def marker(file, offset):
    start = max(0, offset - 64)
    file.seek(start)
    return hashlib.sha256(file.read(offset - start)).digest()


def spool(db, file, source, resource, generation, sampled_at, budget, raw=False):
    previous = db.execute(
        "SELECT generation,device,inode,file_generation,offset,marker,continued,private_block FROM cursor WHERE resource=?",
        (resource,),
    ).fetchone()
    info = os.fstat(file.fileno())
    device, inode = info.st_dev, info.st_ino
    file_generation, offset, continued, private_block = 1, 0, False, False
    if previous and previous[0] == generation:
        _, old_device, old_inode, old_file, old_offset, fingerprint, old_continued, old_private = previous
        if ((device, inode) == (old_device, old_inode)
                and old_offset <= info.st_size and marker(file, old_offset) == fingerprint):
            file_generation, offset, continued, private_block = old_file, old_offset, bool(old_continued), bool(old_private)
        else:
            file_generation = old_file + 1
    else:
        # The file may contain lines from before permission was granted or
        # from an earlier owner. A new observation generation follows from EOF.
        offset = info.st_size
        if offset:
            file.seek(offset - 1)
            continued = file.read(1) != b"\n"
    file.seek(offset)
    entries = []
    for _ in range(min(budget, MAX_LINES_PER_FILE)):
        start = file.tell()
        line = file.readline(MAX_LINE_BYTES + 1)
        if not line:
            break
        ended = line.endswith(b"\n")
        if not ended and len(line) <= MAX_LINE_BYTES:
            # A partially written line is retried on the next poll.
            file.seek(start)
            break
        if not continued:
            event = uuid.uuid5(uuid.NAMESPACE_OID, f"{source}:{resource}:{generation}:serial:{file_generation}:{start}")
            code = classify(line) if ended and len(line) <= MAX_LINE_BYTES else "suppressed"
            text = None
            if raw:
                text, private_block = seen_text(line, private_block)
                if not ended:
                    text = None
            entries.append((str(event), resource, generation, sampled_at, code, text))
        continued = not ended
    offset = file.tell()
    db.executemany("INSERT OR IGNORE INTO pending VALUES(?,?,?,?,?,?)", entries)
    db.execute(
        "INSERT OR REPLACE INTO cursor VALUES(?,?,?,?,?,?,?,?,?)",
        (resource, generation, device, inode, file_generation, offset, marker(file, offset), continued, private_block),
    )
    return len(entries)


def serial_path(connection, resource):
    domain = connection.lookupByUUIDString(resource)
    tree = ElementTree.fromstring(domain.XMLDesc(0))
    serial = tree.findall("./devices/serial[@type='file']/source[@path]")
    return serial[0].get("path") if len(serial) == 1 else None


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        return None


def client_for(settings):
    context = ssl.create_default_context(cafile=settings["ca_certificate"])
    context.load_cert_chain(settings["identity"])
    return build_opener(ProxyHandler({}), HTTPSHandler(context=context), NoRedirect())


def deliver(db, settings, service=False):
    client = client_for(settings)
    lease = settings["lease"]
    next_resources = db.execute(
        "SELECT resource,generation FROM pending GROUP BY resource,generation ORDER BY min(observed_at),resource LIMIT 4"
    ).fetchall()
    for resource_id, generation in next_resources:
        if now_ms() >= lease["valid_until_ms"]:
            return
        rows = db.execute(
            "SELECT id,observed_at,code,text FROM pending WHERE resource=? AND generation=? ORDER BY observed_at,id LIMIT 250",
            (resource_id, generation),
        ).fetchall()
        if not rows:
            continue
        records = [{"event_id": ident, "observed_at_ms": observed_at, "code": code,
                    **({"text": text} if text is not None else {})} for ident, observed_at, code, text in rows]
        payload = json.dumps({"version": 1, "source_id": lease["source_id"], "resource_id": resource_id,
                              "generation": generation, "records": records}).encode()
        expected = {row[0] for row in rows}
        for origin in lease["monitor_origins"]:
            target = urlsplit(origin)
            if target.scheme != "https" or target.username or target.password or target.path not in ("", "/"):
                continue
            route = "/ingest/v1/service-logs" if service else "/ingest/v1/serial"
            request = Request(origin.rstrip("/") + route, data=payload, headers={
                "Content-Type": "application/json", "X-VMotter-Policy-Revision": str(lease["revision"]),
            })
            try:
                with client.open(request, timeout=1.2) as response:
                    accepted = json.loads(response.read(128 * 1024))["accepted"]
                if len(accepted) != len(expected) or set(accepted) != expected:
                    break
            except HTTPError as error:
                if error.code not in (400, 403, 413):
                    continue
            except (OSError, ValueError, KeyError):
                continue
            with db:
                db.executemany("DELETE FROM pending WHERE id=?", [(event,) for event in expected])
            break


def trim_serial_overflow(db):
    count, = db.execute("SELECT count(*) FROM pending").fetchone()
    if count <= MAX_PENDING:
        return
    # SQLite row IDs break timestamp ties in the same order the log was read.
    old = db.execute(
        "SELECT rowid,observed_at FROM pending ORDER BY observed_at,rowid LIMIT ?",
        (count - MAX_PENDING,),
    ).fetchall()
    db.executemany("DELETE FROM pending WHERE rowid=?", [(rowid,) for rowid, _ in old])
    print(f"Node serial spool evicted {len(old)} records with timestamps {old[0][1]} through {old[-1][1]} ms",
          file=sys.stderr)


def run(settings):
    import libvirt

    root = Path(settings["log_root"])
    if not root.is_absolute():
        raise ValueError("serial root must be absolute")
    lease = settings["lease"]
    now = now_ms()
    if not lease["issued_at_ms"] <= now < lease["valid_until_ms"]:
        return
    allowed = {entry["resource_id"]: entry["generation"] for entry in lease["serial_logs"]}
    raw_allowed = set(lease.get("raw_serial_logs", ()))
    path = Path(settings["state_directory"]) / "serial.sqlite3"
    with contextlib.closing(sqlite3.connect(path, timeout=1)) as db:
        db.executescript(SCHEMA)
        if not any(row[1] == "private_block" for row in db.execute("PRAGMA table_info(cursor)")):
            db.execute("ALTER TABLE cursor ADD COLUMN private_block INTEGER NOT NULL DEFAULT 0")
        if not any(row[1] == "text" for row in db.execute("PRAGMA table_info(pending)")):
            db.execute("ALTER TABLE pending ADD COLUMN text TEXT")
        with db:
            for resource, generation in db.execute("SELECT DISTINCT resource,generation FROM pending").fetchall():
                if allowed.get(resource) != generation:
                    db.execute("DELETE FROM pending WHERE resource=? AND generation=?", (resource, generation))
            for resource, in db.execute("SELECT resource FROM cursor").fetchall():
                if resource not in allowed:
                    db.execute("DELETE FROM cursor WHERE resource=?", (resource,))
            db.execute("DELETE FROM pending WHERE observed_at<?", (now - MAX_AGE_MS,))
        if allowed:
            connection = libvirt.openReadOnly("qemu:///system")
            if connection is not None:
                try:
                    resume = db.execute("SELECT resource FROM poll_position WHERE singleton=1").fetchone()
                    resources = sorted(allowed)
                    if resume:
                        previous = resume[0]
                        resources = [resource for resource in resources if resource > previous] + [
                            resource for resource in resources if resource <= previous
                        ]
                    for resource in resources[:16]:
                        generation = allowed[resource]
                        if now_ms() >= lease["valid_until_ms"]:
                            break
                        try:
                            path = serial_path(connection, resource)
                            if path:
                                with open_console(root, path) as file, db:
                                    spool(db, file, lease["source_id"], resource, generation, now, MAX_LINES_PER_FILE, resource in raw_allowed)
                                    trim_serial_overflow(db)
                        except (OSError, ValueError, libvirt.libvirtError, ElementTree.ParseError):
                            pass
                        with db:
                            db.execute("INSERT OR REPLACE INTO poll_position VALUES(1,?)", (resource,))
                finally:
                    connection.close()
        if allowed:
            deliver(db, settings)


def traffic_record(line, targets, now):
    try:
        host, received, sent, status, balancer = line["MESSAGE"].split()
        balancer = str(uuid.UUID(balancer))
        target = targets.get(balancer)
        minute = int(line["__REALTIME_TIMESTAMP"]) // 60_000_000 * 60_000
        cursor = line["__CURSOR"]
        if not target or host not in target["endpoints"] or minute < target["from_minute_ms"]:
            return None
        if minute + 60_000 > now:
            return False
        if not (0 <= int(received) < 2**64 and 0 <= int(sent) < 2**64 and 100 <= int(status) <= 599):
            return None
        return (balancer, host, minute), int(received), int(sent), int(500 <= int(status) < 600), cursor
    except (KeyError, ValueError, TypeError, AttributeError):
        return None


def edge_traffic(db, client, lease):
    targets = lease.get("traffic_endpoints", {})
    db.executescript("""
        CREATE TABLE IF NOT EXISTS edge_position(singleton INTEGER PRIMARY KEY CHECK(singleton=1), cursor TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS edge_pending(
            event_id TEXT PRIMARY KEY, balancer_id TEXT NOT NULL, hostname TEXT NOT NULL, minute_ms INTEGER NOT NULL,
            requests TEXT NOT NULL, errors_5xx TEXT NOT NULL, received_bytes TEXT NOT NULL, sent_bytes TEXT NOT NULL
        );
    """)
    now = now_ms()
    with db:
        for balancer, host, minute in db.execute("SELECT DISTINCT balancer_id,hostname,minute_ms FROM edge_pending").fetchall():
            target = targets.get(balancer)
            if not target or host not in target["endpoints"] or minute < target["from_minute_ms"] or minute < now - 172800000:
                db.execute("DELETE FROM edge_pending WHERE balancer_id=? AND hostname=? AND minute_ms=?", (balancer, host, minute))
    if not targets:
        return
    count, = db.execute("SELECT count(*) FROM edge_pending").fetchone()
    if count < MAX_PENDING:
        previous = db.execute("SELECT cursor FROM edge_position WHERE singleton=1").fetchone()

        def poll(cursor):
            window = "--after-cursor=" + cursor if cursor else "--since=-5min"
            with subprocess.Popen(
                ["/usr/bin/journalctl", "--quiet", "--no-pager", "-o", "json",
                 "--output-fields=MESSAGE,__REALTIME_TIMESTAMP,__CURSOR", "--identifier", "vmotter_edge_traffic", window],
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            ) as reader:
                aggregates = {}
                last = None
                try:
                    for _ in range(min(1500, MAX_PENDING - count)):
                        item = reader.stdout.readline(65537)
                        if not item or len(item) > 65536:
                            break
                        line = json.loads(item)
                        if not isinstance(line.get("__CURSOR"), str):
                            continue
                        value = traffic_record(line, targets, now)
                        if value is False:
                            break
                        last = line["__CURSOR"]
                        if value is None:
                            continue
                        key, received, sent, errors, event = value
                        current = aggregates.setdefault(key, [0, 0, 0, 0, event, event])
                        current[0] += 1
                        current[1] += errors
                        current[2] = min(2**64-1, current[2] + received)
                        current[3] = min(2**64-1, current[3] + sent)
                        current[5] = event
                finally:
                    if reader.poll() is None:
                        reader.terminate()
                    status = reader.wait(timeout=2)
            return aggregates, last, status

        windows, last, status = poll(previous[0] if previous else None)
        if not last and previous and status > 0:
            windows, last, _ = poll(None)
        with db:
            for (balancer, host, minute), (requests, errors, received, sent, first, end) in windows.items():
                event_id = uuid.uuid5(uuid.NAMESPACE_OID, f"{lease['source_id']}:{balancer}:{host}:{minute}:{first}:{end}")
                db.execute("INSERT OR IGNORE INTO edge_pending VALUES(?,?,?,?,?,?,?,?)",
                           (str(event_id), balancer, host, minute, str(requests), str(errors), str(received), str(sent)))
            if last:
                db.execute("INSERT OR REPLACE INTO edge_position VALUES(1,?)", (last,))

    db.row_factory = sqlite3.Row
    queued = [dict(row) for row in db.execute("SELECT * FROM edge_pending ORDER BY minute_ms,event_id LIMIT 250")]
    deadline = time.monotonic() + 6

    def send(records):
        if not records or now_ms() >= lease["valid_until_ms"] or time.monotonic() >= deadline:
            return
        expected = {fragment["event_id"] for fragment in records}
        data = {"version": 1, "source_id": lease["source_id"], "records": records}
        permanent = False
        for monitor in lease["monitor_origins"]:
            if urlsplit(monitor).scheme != "https":
                continue
            request = Request(monitor.rstrip("/") + "/ingest/v1/traffic", data=json.dumps(data).encode(),
                              headers={"Content-Type": "application/json",
                                       "X-VMotter-Policy-Revision": str(lease["revision"])})
            try:
                with client.open(request, timeout=1.2) as response:
                    accepted = json.loads(response.read(64 * 1024))["accepted"]
                if len(accepted) != len(expected) or set(accepted) != expected:
                    return
                permanent = False
                break
            except HTTPError as error:
                if error.code in (400, 403, 413):
                    permanent = True
                    break
            except (OSError, KeyError, ValueError):
                continue
        else:
            return
        if permanent and len(records) > 1:
            middle = len(records) // 2
            send(records[:middle])
            send(records[middle:])
            return
        with db:
            db.executemany("DELETE FROM edge_pending WHERE event_id=?", [(event,) for event in expected])

    try:
        send(queued)
    finally:
        db.row_factory = None


def service_diagnostics(settings):
    if credentials := os.environ.get("CREDENTIALS_DIRECTORY"):
        settings = {**settings, "ca_certificate": str(Path(credentials) / "ca"),
                    "identity": str(Path(credentials) / "identity"), "state_directory": os.environ["STATE_DIRECTORY"]}
    origin = urlsplit(settings["master_origin"])
    if (origin.scheme != "https" or not origin.hostname or origin.username or origin.password
            or origin.path not in ("", "/") or origin.query or origin.fragment):
        raise ValueError("use an HTTPS Master origin")
    client = client_for(settings)
    with client.open(settings["master_origin"].rstrip("/") + "/api/internal/monitor/v1/config", timeout=4) as response:
        lease = json.loads(response.read(1024 * 1024))
    service = lease.get("service")
    if not service or service["unit"] not in ("vmotter-master.service", "vmotter-edge.service"):
        raise ValueError("service identity is not registered")
    observed_at = now_ms()
    if not lease["issued_at_ms"] <= observed_at < lease["valid_until_ms"]:
        return
    resource = str(uuid.UUID(service["resource_id"]))
    state = Path(settings["state_directory"])
    with contextlib.closing(sqlite3.connect(state / "service-diagnostics.sqlite3", timeout=1)) as db:
        db.executescript(SCHEMA)
        db.execute("CREATE TABLE IF NOT EXISTS journal_position (resource TEXT PRIMARY KEY, cursor TEXT NOT NULL)")
        with db:
            db.execute("DELETE FROM pending WHERE resource<>? OR observed_at<?", (resource, observed_at - MAX_AGE_MS))
            db.execute("DELETE FROM journal_position WHERE resource<>?", (resource,))
        pending, = db.execute("SELECT count(*) FROM pending").fetchone()
        cursor = db.execute("SELECT cursor FROM journal_position WHERE resource=?", (resource,)).fetchone()
        budget = min(250, MAX_PENDING - pending)

        def poll(previous):
            window = "--after-cursor=" + previous if previous else "--since=-5min"
            commands = ["/usr/bin/journalctl", "--quiet", "--no-pager", "-o", "json",
                        "--output-fields=MESSAGE,__CURSOR", "--unit", service["unit"], window]
            with subprocess.Popen(commands, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as reader:
                rows = []
                try:
                    for _ in range(budget):
                        data = reader.stdout.readline(65537)
                        if not data or len(data) > 65536:
                            break
                        line = json.loads(data)
                        if isinstance(line.get("__CURSOR"), str):
                            rows.append(line)
                finally:
                    if reader.poll() is None:
                        reader.terminate()
                    status = reader.wait(timeout=2)
            return rows, status

        if budget > 0:
            findings, status = poll(cursor[0] if cursor else None)
            if not findings and cursor and status > 0:
                findings, _ = poll(None)
            if findings:
                rows = []
                for line in findings:
                    ident = uuid.uuid5(uuid.NAMESPACE_OID, resource + ":" + line["__CURSOR"])
                    message = line.get("MESSAGE")
                    code = classify(message.encode()) if isinstance(message, str) else "suppressed"
                    rows.append((str(ident), resource, 1, observed_at, code))
                with db:
                    db.executemany("INSERT OR IGNORE INTO pending(id,resource,generation,observed_at,code) VALUES(?,?,?,?,?)", rows)
                    db.execute("INSERT OR REPLACE INTO journal_position VALUES(?,?)", (resource, findings[-1]["__CURSOR"]))
        deliver(db, {**settings, "lease": lease}, service=True)
        if service["unit"] == "vmotter-edge.service":
            edge_traffic(db, client, lease)
    counters = subprocess.run(
        ["/usr/bin/systemctl", "show", "--property=CPUUsageNSec,NRestarts", service["unit"]],
        capture_output=True, text=True, timeout=2,
    )
    values = dict(line.split("=", 1) for line in counters.stdout.splitlines() if "=" in line)
    sample = {"event_id": str(uuid.uuid4()), "sampled_at_ms": observed_at}
    for output, source in (("cpu_time_ns", "CPUUsageNSec"), ("service_errors", "NRestarts")):
        if values.get(source, "").isdigit():
            sample[output] = values[source]
    if len(sample) <= 2 or now_ms() >= lease["valid_until_ms"]:
        return
    payload = {"version": 1, "batches": [{
        "batch_id": str(uuid.uuid4()), "source_id": lease["source_id"], "kind": "service_metrics",
        "resource_id": resource, "generation": 1, "records": [sample],
    }]}
    for monitor in lease["monitor_origins"]:
        if urlsplit(monitor).scheme != "https":
            continue
        request = Request(monitor.rstrip("/") + "/ingest/v1/batches", data=json.dumps(payload).encode(),
                          headers={"Content-Type": "application/json",
                                   "X-VMotter-Policy-Revision": str(lease["revision"])})
        try:
            with client.open(request, timeout=2):
                break
        except OSError:
            continue


if __name__ == "__main__":
    try:
        if len(sys.argv) == 2:
            with open(sys.argv[1], encoding="utf-8") as config:
                service_diagnostics(json.load(config))
        else:
            run(json.load(sys.stdin))
    except (OSError, ValueError, KeyError, sqlite3.Error, subprocess.SubprocessError):
        sys.exit("Node serial diagnostics unavailable")
