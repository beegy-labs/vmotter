"""Integration fixture with local TLS, an isolated policy server and ClickHouse."""

import base64
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import math
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen
import uuid


def invoke(*args, data=None):
    return subprocess.run(args, input=data, capture_output=True, check=True).stdout


def request(url, data=None, headers=None, context=None):
    if data is not None:
        data = json.dumps(data).encode()
    message = Request(url, data=data, headers=headers or {})
    try:
        with urlopen(message, timeout=4, context=context) as response:
            return response.status, response.read()
    except HTTPError as error:
        return error.code, error.read()


def eventually(check, expected):
    result = None
    for _ in range(100):
        try:
            result = check()
            if result[0] == expected:
                return result[1]
        except ConnectionError:
            pass
        except OSError:
            pass
        time.sleep(0.1)
    raise AssertionError(f"expected status {expected}, last response {result!r}")


def certificate(directory, name, purpose, serial):
    key, csr, cert = (str(directory / f"{name}.{extension}") for extension in ("key", "csr", "crt"))
    extensions = directory / "certificate.ext"
    extensions.write_text(f"extendedKeyUsage={purpose}\nsubjectAltName=IP:127.0.0.1\n")
    invoke("openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes",
           "-keyout", key, "-out", csr, "-subj", f"/CN={name}")
    invoke("openssl", "x509", "-req", "-in", csr, "-CA", str(directory / "ca.crt"),
           "-CAkey", str(directory / "ca.key"), "-set_serial", str(serial), "-days", "1",
           "-extfile", str(extensions), "-out", cert)
    return key, cert


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def jwt(key, claims, directory):
    encode = lambda data: base64.urlsafe_b64encode(data).rstrip(b"=")
    header = {"alg": "EdDSA", "typ": "JWT", "kid": "fixture"}
    body = b".".join(encode(json.dumps(value).encode()) for value in (header, claims))
    signing_input = directory / "jwt-input"
    signing_input.write_bytes(body)
    signature = invoke("openssl", "pkeyutl", "-sign", "-inkey", str(key),
                       "-rawin", "-in", str(signing_input))
    return (body + b"." + encode(signature)).decode()


def storage_outage(clickhouse, local, management, context, spool, queue_record, sql, database):
    container = os.environ.get("VMOTTER_TEST_OUTAGE_CONTAINER")
    if not container:
        return
    seconds = int(os.environ.get("VMOTTER_TEST_OUTAGE_SECONDS", "300"))
    podman = ["podman", "--connection", os.environ["VMOTTER_TEST_PODMAN_CONNECTION"]]
    metadata, = json.loads(invoke(*podman, "inspect", container))
    port = str(urlsplit(clickhouse).port)
    assert container.startswith("mon-outage-") and seconds >= 1
    assert metadata["Config"]["Labels"]["io.vmotter.test.disposable"] == "true"
    assert metadata["HostConfig"]["PortBindings"]["8123/tcp"] == [{"HostIp": "127.0.0.1", "HostPort": port}]
    invoke(*podman, "stop", "--time", "10", container)
    began = time.monotonic()
    queue = []
    try:
        assert request(local + "/readyz/read")[0] == 503
        assert request(management + "/readyz/write", context=context)[0] == 503
        eventually(queue_record, 200)
        time.sleep(max(0, seconds - (time.monotonic() - began)))
        for path in spool.glob("*.batch"):
            payload = json.loads(path.read_text())
            queue.extend(record["event_id"] for batch in payload["batches"] for record in batch["records"])
        assert queue
    finally:
        invoke(*podman, "start", container)
    downtime = time.monotonic() - began
    eventually(lambda: request(local + "/readyz/read"), 200)

    def recovered():
        event_ids = ", ".join(f"'{uuid.UUID(event)}'" for event in queue)
        count = int(sql(f"SELECT uniqExact(event_id) FROM observation_metrics_v1 WHERE event_id IN ({event_ids})", database))
        return (200 if count == len(set(queue)) else 503, count)

    # The sender's retry delay is capped at 30 seconds, so allow one full retry delay.
    end = time.monotonic() + 45
    while True:
        status, count = recovered()
        if status == 200:
            break
        assert time.monotonic() < end, f"stored {count} of {len(queue)} queued events"
        time.sleep(0.25)
    print(json.dumps({"outage_seconds": round(downtime,2), "replayed_distinct_events": count}), flush=True)


def main():
    clickhouse = os.environ["VMOTTER_TEST_CLICKHOUSE"]
    origin = urlsplit(clickhouse)
    if origin.scheme != "http" or origin.hostname != "127.0.0.1" or origin.port is None:
        raise ValueError("use a disposable ClickHouse on IPv4 loopback")
    database = "runtime_test_" + uuid.uuid4().hex
    reader, writer = database + "_reader", database + "_writer"

    def sql(query, db=None):
        url = clickhouse if db is None else clickhouse + "/?database=" + db
        with urlopen(Request(url, data=query.encode()), timeout=5) as response:
            return response.read()

    sql(f"CREATE DATABASE {database}")
    try:
        sql(Path(__file__).resolve().parents[1].joinpath("sql/metrics_v1.sql").read_text(), database)
        for name, permission in [(reader, "SELECT"), (writer, "INSERT")]:
            sql(f"CREATE USER {name} IDENTIFIED WITH no_password")
            sql(f"GRANT {permission} ON {database}.observation_metrics_v1 TO {name}")
        with tempfile.TemporaryDirectory() as location:
            directory = Path(location)
            invoke("openssl", "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes",
                   "-subj", "/CN=Runtime fixture CA", "-days", "1", "-keyout", str(directory / "ca.key"),
                   "-out", str(directory / "ca.crt"))
            master_key, master_cert = certificate(directory, "master", "serverAuth", 1)
            monitor_key, monitor_cert = certificate(directory, "monitor", "serverAuth,clientAuth", 2)
            node_key, node_cert = certificate(directory, "node", "clientAuth", 3)
            identity = directory / "monitor-identity"
            identity.write_bytes(Path(monitor_cert).read_bytes() + Path(monitor_key).read_bytes())
            jwt_key = directory / "signing"
            invoke("openssl", "genpkey", "-algorithm", "Ed25519", "-out", str(jwt_key))
            public = list(invoke("openssl", "pkey", "-in", str(jwt_key), "-pubout", "-outform", "DER")[-32:])
            fingerprint = list(hashlib.sha256(ssl.PEM_cert_to_DER_cert(Path(node_cert).read_text())).digest())
            installation, project, resource, job, user, session = (str(uuid.uuid4()) for _ in range(6))
            current = int(time.time() * 1000)
            force_stale = threading.Event()
            storage_revoked = threading.Event()
            management, query = port(), port()
            duration = int(os.environ.get("VMOTTER_TEST_LOAD_SECONDS", "0"))
            from load import fleet, measure
            simulated = fleet() if duration > 0 else []
            synthetic = {
                resource_id: [{
                    "job_id": job_id, "resource_id": resource_id, "project_id": project,
                    "source_id": f"synthetic-{index}", "generation": 1, "from_ms": current - 60_000,
                    "store_metrics": True,
                }]
                for index, resources in enumerate(simulated) for job_id, resource_id in resources
            }
            synthetic_access = {entry[0]["job_id"]: {"metrics": True, "history": True}
                                for entry in synthetic.values()}
            synthetic_hosts = {f"synthetic-{index}": str(uuid.uuid4()) for index in range(len(simulated))}

            class Master(BaseHTTPRequestHandler):
                def do_GET(self):
                    now = int(time.time() * 1000)
                    if self.path == "/api/internal/monitor/v1/config":
                        self.respond({
                            "issued_at_ms": now, "valid_until_ms": now + 120_000,
                            "source_id": "node", "collection_interval_ms": 1_000,
                            "monitor_origins": [f"https://127.0.0.1:{management}"],
                            "instances": [{"resource_id": resource, "generation": 1,
                                           "store_metrics": not storage_revoked.is_set()}],
                        })
                        return
                    assert self.path == "/api/internal/monitor/v1/state"
                    policy = {
                        "installation_id": installation, "revision": 1,
                        "issued_at_ms": now, "valid_until_ms": now + (0 if force_stale.is_set() else 8_000),
                        "keys": {"fixture": public}, "metrics_access": {job: {"metrics": True, "history": True}},
                        "senders": {"node": {"role": "node", "host_id": str(uuid.uuid4()),
                                            "certificate_sha256": fingerprint, "valid_until_ms": now + 30_000,
                                            "host_collector": False}},
                        "placements": {resource: [{"job_id": job, "resource_id": resource, "project_id": project,
                                                   "source_id": "node", "generation": 1, "from_ms": current - 60_000,
                                                   "store_metrics": True}]},
                        "sessions": {session: {"user_id": user, "permission_version": 1,
                                               "valid_until_ms": now + 30_000, "installation": [],
                                               "projects": {project: ["metrics:read", "history:read"]}}},
                    }
                    policy["placements"].update(synthetic)
                    policy["metrics_access"].update(synthetic_access)
                    policy["senders"].update({source: {
                        "role": "node", "host_id": host, "certificate_sha256": fingerprint,
                        "valid_until_ms": now + 30_000, "host_collector": False,
                    } for source, host in synthetic_hosts.items()})
                    self.respond(policy)

                def respond(self, payload):
                    body = json.dumps(payload).encode()
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

                def log_message(self, *_):
                    pass

            server = ThreadingHTTPServer(("127.0.0.1", 0), Master)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(master_cert, master_key)
            context.load_verify_locations(directory / "ca.crt")
            context.verify_mode = ssl.CERT_REQUIRED
            server.socket = context.wrap_socket(server.socket, server_side=True)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            password = directory / "empty"
            password.touch()
            connection = lambda name: {"endpoint": clickhouse, "database": database,
                                       "username": name, "password_file": str(password)}
            settings = directory / "monitor.json"
            settings.write_text(json.dumps({
                "management_listen": f"127.0.0.1:{management}", "query_listen": f"127.0.0.1:{query}",
                "runtime": {
                    "management_tls": {"ca_certificate": str(directory / "ca.crt"),
                                       "certificate": monitor_cert, "private_key": monitor_key},
                    "master": {"origin": f"https://127.0.0.1:{server.server_port}", "identity": str(identity),
                               "ca_certificate": str(directory / "ca.crt"), "issuer": "fixture",
                               "installation_id": installation},
                    "reader": connection(reader), "writer": connection(writer),
                },
            }))
            executable = os.environ.get("VMOTTER_TEST_MONITOR", "target/debug/vmotter-monitor")
            process = subprocess.Popen([executable, str(settings)])
            try:
                local = f"http://127.0.0.1:{query}"
                internal = f"https://127.0.0.1:{management}"
                node_tls = ssl.create_default_context(cafile=str(directory / "ca.crt"))
                node_tls.load_cert_chain(node_cert, node_key)
                eventually(lambda: request(local + "/readyz/read"), 200)
                eventually(lambda: request(internal + "/readyz/write", context=node_tls), 200)
                assert request(local + "/ingest/v1/batches")[0] == 404
                event_id, batch_id = str(uuid.uuid4()), str(uuid.uuid4())
                payload = {"version": 1, "batches": [{"batch_id": batch_id, "source_id": "node",
                           "kind": "instance_metrics", "resource_id": resource, "generation": 1,
                           "records": [{"event_id": event_id, "sampled_at_ms": current,
                                        "cpu_time_ns": "18446744073709551615"}]}]}
                unregistered_tls = ssl.create_default_context(cafile=str(directory / "ca.crt"))
                unregistered_tls.load_cert_chain(monitor_cert, monitor_key)
                assert request(internal + "/ingest/v1/batches", payload,
                               {"Content-Type": "application/json"}, unregistered_tls)[0] == 401
                oversized = {"padding": "x" * (1024 * 1024)}
                assert request(internal + "/ingest/v1/batches", oversized,
                               {"Content-Type": "application/json"}, node_tls)[0] == 413
                for _ in range(2):
                    status, body = request(internal + "/ingest/v1/batches", payload,
                                           {"Content-Type": "application/json"}, node_tls)
                    assert status == 200 and json.loads(body) == {"accepted": [batch_id]}, (status, body)
                path = f"{local}/monitor/v1/instances/{job}/metrics"
                now = int(time.time())
                claims = {"iss": "fixture", "aud": "vmotter-monitor", "sub": user,
                          "installation_id": installation, "scope_type": "project", "project_id": project,
                          "scopes": ["metrics:read", "history:read"], "session_id": session,
                          "permission_version": 1, "iat": now, "exp": now + 120}
                authorization = {"Authorization": "Bearer " + jwt(jwt_key, claims, directory)}
                assert request(path)[0] == 401
                status, body = request(path, headers=authorization)
                assert status == 200 and json.loads(body)["cpu_time_ns"] == "18446744073709551615", (status, body)
                if os.environ.get("VMOTTER_TEST_PERF") == "1":
                    def timed_query(_):
                        start = time.perf_counter()
                        status, _ = request(path, headers=authorization)
                        return status, (time.perf_counter() - start) * 1_000

                    for concurrency in (1, 20):
                        with ThreadPoolExecutor(max_workers=concurrency) as pool:
                            results = list(pool.map(timed_query, range(100)))
                        latencies = sorted(duration for status, duration in results if status == 200)
                        assert latencies, results
                        print(json.dumps({
                            "concurrency": concurrency,
                            "status_counts": dict(Counter(status for status, _ in results)),
                            "p50_ms": round(latencies[math.ceil(len(latencies) * 0.5) - 1], 2),
                            "p95_ms": round(latencies[math.ceil(len(latencies) * 0.95) - 1], 2),
                        }))
                if os.environ.get("VMOTTER_TEST_HISTORY_PERF") == "1":
                    finish = int(time.time() * 1000) - 5000
                    begin = finish - 86_400_000
                    sql(f"INSERT INTO observation_metrics_v1 "
                        "(installation_id,project_id,resource_id,generation,kind,source_id,event_id,sampled_at_ms,received_at_ms,cpu_time_ns,vcpus) "
                        f"SELECT toUUID('{installation}'),toUUID('{project}'),toUUID('{resource}'),1,'instance_metrics','node',"
                        f"generateUUIDv4(),{begin}+number*5000,{finish},number*2500000000,2 FROM numbers(17280)", database)
                    history_url = f"{local}/monitor/v1/instances/{job}/history?from_ms={begin}&to_ms={finish}"

                    def history_query(_):
                        before = time.perf_counter()
                        status, output = request(history_url, headers=authorization)
                        if status == 200:
                            assert len(json.loads(output)["points"]) <= 3000
                        return status, (time.perf_counter() - before) * 1_000

                    with ThreadPoolExecutor(max_workers=12) as pool:
                        results = list(pool.map(history_query, range(50)))
                    timings = sorted(duration for status, duration in results if status == 200)
                    p95 = round(timings[math.ceil(len(timings)*0.95)-1],2) if timings else None
                    counts = dict(Counter(status for status, _ in results))
                    print(json.dumps({"history_samples": 17280, "status_counts": counts, "p95_ms": p95}), flush=True)
                    assert len(timings) == len(results) and p95 <= 2000, counts
                if duration > 0:
                    def sign():
                        now = int(time.time())
                        return jwt(jwt_key, {**claims, "iat": now, "exp": now + 120}, directory)

                    measure(request, sign, simulated, internal, local, node_tls, duration,
                            hot_target=os.environ.get("VMOTTER_TEST_LOAD_HOT") == "1")
                    now = int(time.time())
                    claims.update({"iat": now, "exp": now + 120})
                    authorization = {"Authorization": "Bearer " + jwt(jwt_key, claims, directory)}
                claims["project_id"] = str(uuid.uuid4())
                assert request(path, headers={"Authorization": "Bearer " + jwt(jwt_key, claims, directory)})[0] == 403
                sql(f"REVOKE INSERT ON {database}.observation_metrics_v1 FROM {writer}")
                assert request(internal + "/readyz/write", context=node_tls)[0] == 503
                assert request(local + "/readyz/read")[0] == 200
                node_binary = os.environ.get("VMOTTER_TEST_NODE")
                if node_binary:
                    collector = directory / "collector"
                    collector.write_text(
                        f"#!{os.sys.executable}\n"
                        "import json, sys, time\n"
                        "lease = json.load(sys.stdin)\n"
                        "resource = lease['instances'][0]\n"
                        "print(json.dumps({'host': None, 'instances': [{**resource, "
                        "'sampled_at_ms': int(time.time() * 1000), 'cpu_time_ns': '41'}]}))\n"
                    )
                    collector.chmod(0o700)
                    node_identity = directory / "node-identity"
                    node_identity.write_bytes(Path(node_cert).read_bytes() + Path(node_key).read_bytes())
                    spool = directory / "spool"
                    spool.mkdir(mode=0o700)
                    node_settings = directory / "node.json"
                    node_settings.write_text(json.dumps({
                        "master_origin": f"https://127.0.0.1:{server.server_port}",
                        "ca_certificate": str(directory / "ca.crt"), "identity": str(node_identity),
                        "collector": str(collector), "state_directory": str(spool),
                    }))
                    node = subprocess.Popen([node_binary, str(node_settings)])
                    try:
                        def queue_record():
                            paths = list(spool.glob("*.batch"))
                            return (200, json.loads(paths[0].read_text())["batches"][0]["records"][0]["event_id"]) if paths else (503, None)

                        queued = eventually(queue_record, 200)
                        sql(f"GRANT INSERT ON {database}.observation_metrics_v1 TO {writer}")
                        def stored():
                            count = int(sql(f"SELECT count() FROM observation_metrics_v1 WHERE event_id = '{queued}'", database))
                            return (200 if count > 0 else 503, count)

                        assert eventually(stored, 200) == 1
                        storage_outage(clickhouse, local, internal, node_tls, spool, queue_record, sql, database)
                        sql(f"REVOKE INSERT ON {database}.observation_metrics_v1 FROM {writer}")
                        revoked_event = eventually(queue_record, 200)
                        storage_revoked.set()

                        def purged():
                            return (200 if not list(spool.glob("*.batch")) else 503, None)

                        eventually(purged, 200)
                        sql(f"GRANT INSERT ON {database}.observation_metrics_v1 TO {writer}")
                        assert int(sql(f"SELECT count() FROM observation_metrics_v1 WHERE event_id = '{revoked_event}'", database)) == 0
                    finally:
                        node.terminate()
                        node.wait(timeout=5)
                force_stale.set()
                body = eventually(lambda: request(path, headers=authorization), 503)
                assert json.loads(body) == {"error": "policy_stale"}
            finally:
                process.terminate()
                process.wait(timeout=5)
                server.shutdown()
                server.server_close()
    finally:
        sql(f"DROP USER IF EXISTS {reader}, {writer}")
        sql(f"DROP DATABASE {database}")


if __name__ == "__main__":
    main()
