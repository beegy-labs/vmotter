"""Integration fixture with local TLS, an isolated policy server and ClickHouse."""

import base64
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
    raise AssertionError(f"expected status {expected}")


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

            class Master(BaseHTTPRequestHandler):
                def do_GET(self):
                    assert self.path == "/api/internal/monitor/v1/state"
                    now = int(time.time() * 1000)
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
                    body = json.dumps(policy).encode()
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
            management, query = port(), port()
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
                claims["project_id"] = str(uuid.uuid4())
                assert request(path, headers={"Authorization": "Bearer " + jwt(jwt_key, claims, directory)})[0] == 403
                sql(f"REVOKE INSERT ON {database}.observation_metrics_v1 FROM {writer}")
                assert request(internal + "/readyz/write", context=node_tls)[0] == 503
                assert request(local + "/readyz/read")[0] == 200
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
