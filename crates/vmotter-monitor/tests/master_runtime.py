"""Exercise product Master with isolated PostgreSQL, Monitor and ClickHouse."""

from contextlib import ExitStack
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import urlencode, urlsplit
from urllib.request import Request, urlopen
import uuid

from runtime import certificate, eventually, invoke, port, request


def main():
    postgres = os.environ["VMOTTER_DATABASE_URL"]
    assert "host=/" in postgres and "dbname=mon_" in postgres, "use a disposable PostgreSQL Unix socket database"
    clickhouse = os.environ["VMOTTER_TEST_CLICKHOUSE"]
    parsed = urlsplit(clickhouse)
    assert parsed.scheme == "http" and parsed.hostname == "127.0.0.1", "use disposable loopback ClickHouse"
    database = "master_test_" + uuid.uuid4().hex
    reader, writer, legacy_reader = database + "_r", database + "_w", database + "_legacy"

    def pg(statement):
        return invoke("psql", "-XAt", "-v", "ON_ERROR_STOP=1", postgres, "-c", statement).decode().strip()

    def ch(statement, selected=False):
        url = clickhouse + ("/?database=" + database if selected else "")
        with urlopen(Request(url, data=statement.encode()), timeout=5):
            pass

    assert pg("SELECT to_regnamespace('vmotter') IS NULL") == "t"
    with ExitStack() as stack:
        directory = Path(stack.enter_context(tempfile.TemporaryDirectory()))

        def start(*args, env=None):
            process = subprocess.Popen(args, env=env)

            def stop():
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
            stack.callback(stop)
            return process, stop

        ch(f"CREATE DATABASE {database}")
        stack.callback(ch, f"DROP DATABASE IF EXISTS {database} SYNC")
        ch(Path(__file__).resolve().parents[1].joinpath("sql/metrics_v1.sql").read_text(), True)
        journal_schema = Path(__file__).resolve().parents[1].joinpath("sql/journal_v1.sql").read_text()
        for statement in journal_schema.split(";"):
            if statement.strip():
                ch(statement, True)
        ch(Path(__file__).resolve().parents[1].joinpath("sql/logs_v1.sql").read_text(), True)
        for user, privilege in [(reader, "SELECT"), (writer, "INSERT")]:
            ch(f"CREATE USER {user} IDENTIFIED WITH no_password")
            stack.callback(ch, f"DROP USER IF EXISTS {user}")
            ch(f"GRANT {privilege} ON {database}.observation_metrics_v1 TO {user}")
            ch(f"GRANT {privilege} ON {database}.observation_journal_v1 TO {user}")
            ch(f"GRANT {privilege} ON {database}.observation_journal_checkpoint_v1 TO {user}")
            ch(f"GRANT {privilege} ON {database}.observation_traffic_fragments_v1 TO {user}")
            ch(f"GRANT {privilege} ON {database}.observation_serial_logs_v1 TO {user}")

        legacy_schema = Path(__file__).resolve().parents[3].joinpath("examples/clickhouse/instance_samples.sql").read_text()
        legacy_table = legacy_schema.split("CREATE TABLE IF NOT EXISTS vmotter.instance_samples", 1)[1].split(";", 1)[0]
        ch("CREATE TABLE IF NOT EXISTS instance_samples" + legacy_table, True)
        ch(f"CREATE USER {legacy_reader} IDENTIFIED WITH no_password")
        stack.callback(ch, f"DROP USER IF EXISTS {legacy_reader}")
        ch(f"GRANT SELECT ON {database}.instance_samples TO {legacy_reader}")

        ca = str(directory / "ca.crt")
        invoke("openssl", "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes",
               "-subj", "/CN=Master runtime fixture CA", "-days", "1", "-keyout", str(directory / "ca.key"), "-out", ca)
        master_key, master_cert = certificate(directory, "master", "serverAuth", 1)
        monitor_key, monitor_cert = certificate(directory, "monitor", "serverAuth,clientAuth", 2)
        node_key, node_cert = certificate(directory, "node", "clientAuth", 3)
        replicas = []
        if os.environ.get("VMOTTER_TEST_SCALE") == "1":
            for index in range(2):
                replica_key, replica_cert = certificate(directory, f"replica-{index}", "serverAuth,clientAuth", 4 + index)
                replica_identity = directory / f"replica-{index}-identity"
                replica_identity.write_bytes(Path(replica_cert).read_bytes() + Path(replica_key).read_bytes())
                replicas.append((replica_key, replica_cert, replica_identity))

        monitor_identity = directory / "monitor-identity"
        monitor_identity.write_bytes(Path(monitor_cert).read_bytes() + Path(monitor_key).read_bytes())
        signing = directory / "signing.der"
        invoke("openssl", "genpkey", "-algorithm", "Ed25519", "-outform", "DER", "-out", str(signing))
        host, job, resource, foreign_job, foreign_resource = (str(uuid.uuid4()) for _ in range(5))
        http, master, ingest, query = (port() for _ in range(4))
        dashboard = f"http://127.0.0.1:{http}"
        master_origin = f"https://127.0.0.1:{master}"
        ingest_origin = f"https://127.0.0.1:{ingest}"
        query_origin = f"http://127.0.0.1:{query}"
        admin = uuid.uuid4().hex
        edge_token = uuid.uuid4().hex

        def identity(cert):
            return {
                "certificate_sha256": list(hashlib.sha256(ssl.PEM_cert_to_DER_cert(Path(cert).read_text())).digest()),
                "valid_until_ms": int(time.time() * 1000) + 3_600_000,
            }

        def settings(name, content):
            path = directory / name
            path.write_text(json.dumps(content))
            return str(path)

        def tls(cert, key):
            return {"ca_certificate": ca, "certificate": cert, "private_key": key}

        def client(cert, key):
            context = ssl.create_default_context(cafile=ca)
            context.load_cert_chain(cert, key)
            return context

        authority = directory / "fixture-authority"
        authority.write_text(f"""#!{os.sys.executable}
from datetime import datetime, timezone
import json
sampled = datetime.now(timezone.utc).isoformat()
print(json.dumps({{"nodes": [
    {{"name":"fixture-master","uid":"fixture-master","master":True,"ready":True,"sampled":sampled,
      "cpu":4,"usedCpu":1000000000,"memory":8000,"usedMemory":2000,"rx":6000,"tx":9000}},
    {{"name":"fixture-worker","uid":"fixture-worker","master":False,"ready":True,"sampled":sampled,
      "cpu":2,"usedCpu":300000000,"memory":4000,"usedMemory":1000,"rx":2000,"tx":4000}}
], "pods":[]}}))
""")
        authority.chmod(0o700)
        master_settings = settings("master.json", {
            "dashboard_hosts": {"console": "console.example.test", "admin": "admin.example.test"},
            "instance_history": {"endpoint": clickhouse, "instances": [resource]},
            "admin_clusters": {"fixture": {"kubectl": "/usr/bin/false", "kubeconfig": "/nonexistent",
                "node_pool": "fixture", "join": {"admission_command": str(authority),
                    "endpoint": "fixture.example.test:6443", "ca_sha256": "0" * 64}}},
            "workers": {"node": {"ssh_target": "127.0.0.1", "binary": "/nonexistent/worker",
                                 "storage": "/nonexistent", "images": {"test": "/nonexistent/image"}}},
            "observation_master": {
                "listen": f"127.0.0.1:{master}", "tls": tls(master_cert, master_key), "issuer": "fixture",
                "key_id": "fixture", "signing_key": str(signing), "monitor_origins": [ingest_origin],
                "monitors": [identity(monitor_cert)] + [identity(cert) for _, cert, _ in replicas], "audit_read": True, "raw_log_read": True,
                "enrollment": {"ca_certificate": ca, "ca_private_key": str(directory / "ca.key"), "trust_chain": ca},
                "nodes": {"node": {"host_id": host, "identity": identity(node_cert)}},
            },
        })
        if browser := os.environ.get("VMOTTER_TEST_BROWSER_DRIVER"):
            static = Path(os.environ["VMOTTER_TEST_DASHBOARD"])
            assert static.joinpath("index.html").is_file()
        else:
            static = directory / "static"
            static.mkdir()
            (static / "index.html").touch()
        requests_file = directory / "legacy-metrics-calls"
        fake_ssh = directory / "ssh"
        fake_ssh.write_text(f"""#!{os.sys.executable}
import json, sys, time
if 'instance-metrics' in ' '.join(sys.argv):
    with open({str(requests_file)!r}, "a") as calls:
        print("read", file=calls)
    print(json.dumps({{"sampled_at_ms": int(time.time() * 1000), "cpu_time_ns": 41, "vcpus": 2}}))
else:
    sys.exit(1)
""")
        fake_ssh.chmod(0o700)
        def run_master():
            return start(os.environ.get("VMOTTER_TEST_MASTER", "target/debug/vmotter"), "serve",
                         "--config", master_settings, "--bind", f"127.0.0.1:{http}", "--dashboard", str(static),
                         env={**os.environ, "VMOTTER_ADMIN_TOKEN": admin, "VMOTTER_EDGE_TOKEN": edge_token,
                              "PATH": str(directory) + os.pathsep + os.environ["PATH"]})

        _, stop_master = run_master()
        eventually(lambda: request(dashboard + "/ui/config"), 200)
        pg(f"DELETE FROM vmotter.fleet_host_events; UPDATE vmotter.fleet_hosts SET id='{host}' WHERE worker_name='node'")
        pg("INSERT INTO vmotter.projects(id,owner) VALUES ('other','fixture')")
        for job_id, vm_id, project, label in [(job, resource, "default", "fixture-vm"),
                                              (foreign_job, foreign_resource, "other", "other-vm")]:
            resource_json = json.dumps({"id": vm_id})
            pg(f"INSERT INTO vmotter.jobs(id, request_id, host, name, image, status, result, project_id, private_dns_label, public_dns_label) "
               f"VALUES ('{job_id}', '{job_id}', 'node', '{label}', 'test', 'succeeded', '{resource_json}', '{project}', '{label}', '{label}')")
        installation = pg("SELECT id FROM vmotter.fleet_installation WHERE singleton")
        password = directory / "empty"
        password.touch()

        def connection(name):
            return {"endpoint": clickhouse, "database": database, "username": name, "password_file": str(password)}

        start(os.environ.get("VMOTTER_TEST_MONITOR", "target/debug/vmotter-monitor"), settings("monitor.json", {
            "management_listen": f"127.0.0.1:{ingest}", "query_listen": f"127.0.0.1:{query}",
            "runtime": {"management_tls": tls(monitor_cert, monitor_key),
                        "master": {"origin": master_origin, "identity": str(monitor_identity),
                                   "ca_certificate": ca, "issuer": "fixture", "installation_id": installation},
                        "reader": connection(reader), "writer": connection(writer), "legacy_reader": connection(legacy_reader), "journal": True, "logs": True},
        }))
        node_tls = client(node_cert, node_key)
        monitor_tls = client(monitor_cert, monitor_key)
        lease = master_origin + "/api/internal/monitor/v1/config"
        state = master_origin + "/api/internal/monitor/v1/state"
        assert request(state, context=node_tls)[0] == 403
        eventually(lambda: request(state, context=monitor_tls), 200)
        assert request(lease, context=monitor_tls)[0] == 403
        assert json.loads(eventually(lambda: request(lease, context=node_tls), 200))["instances"] == []

        login = Request(dashboard + "/api/login", data=json.dumps({"username": "admin", "password": admin}).encode(),
                        headers={"Content-Type": "application/json", "Origin": dashboard})
        with urlopen(login, timeout=5) as result:
            cookie = result.headers["Set-Cookie"].split(";")[0]
        headers = {"Content-Type": "application/json", "Origin": dashboard, "Cookie": cookie}

        def set_mode(job_id, mode, serial=None, raw=None, store=None):
            method = Request(dashboard + "/api/settings/observation/instances/" + job_id,
                             data=json.dumps({"metrics": mode, "history": mode, "serial_logs": serial, "raw_serial_logs": raw, "store_metrics": store}).encode(), headers=headers, method="PUT")
            with urlopen(method, timeout=5) as result:
                assert result.status == 204

        grant = json.loads(eventually(lambda: request(dashboard + "/api/settings/observation/registrations",
            {"host_id": host, "role": "monitor"}, headers), 201))
        no_certificate = ssl.create_default_context(cafile=ca)
        assert request(state, context=no_certificate)[0] == 401

        def csr(name):
            key = str(directory / (name + ".key"))
            pem = invoke("openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes",
                         "-keyout", key, "-subj", "/CN=untrusted-csr-subject").decode()
            return key, pem

        enrollment_url = master_origin + "/api/internal/monitor/v1/enroll"
        renewal_url = master_origin + "/api/internal/monitor/v1/renew"
        enrollment_key, first_csr = csr("enrolled")
        renewal_key, next_csr = csr("renewed")
        payload = {key: grant[key] for key in ("registration_id", "registration_token")}
        payload["csr"] = first_csr
        json_headers = {"Content-Type": "application/json"}
        enrolled = json.loads(eventually(lambda: request(enrollment_url, payload, json_headers, no_certificate), 200))
        assert request(enrollment_url, {**payload, "csr": next_csr}, json_headers, no_certificate)[0] == 403
        assert json.loads(request(enrollment_url, payload, json_headers, no_certificate)[1]) == enrolled
        enrolled_cert = directory / "enrolled.crt"
        enrolled_cert.write_text(enrolled["certificate"])
        enrolled_tls = client(enrolled_cert, enrollment_key)
        assert request(state, context=enrolled_tls)[0] == 200
        renewed = json.loads(eventually(lambda: request(renewal_url, {"csr": next_csr}, json_headers, enrolled_tls), 200))
        assert json.loads(request(renewal_url, {"csr": next_csr}, json_headers, enrolled_tls)[1]) == renewed
        assert request(state, context=enrolled_tls)[0] == 403
        renewed_cert = directory / "renewed.crt"
        renewed_cert.write_text(renewed["certificate"])
        renewed_tls = client(renewed_cert, renewal_key)
        assert request(state, context=renewed_tls)[0] == 200
        with urlopen(Request(dashboard + "/api/settings/observation/registrations/" + grant["registration_id"],
                             headers=headers, method="DELETE"), timeout=5) as result:
            assert result.status == 204
        assert request(state, context=renewed_tls)[0] == 403
        assert request(renewal_url, {"csr": next_csr}, json_headers, renewed_tls)[0] == 403

        caps = dashboard + "/api/monitor-capabilities?resource_id=" + job
        backup_url = dashboard + "/api/monitor/backup-status"
        backup_status, backup_report = request(backup_url, headers=headers)
        assert backup_status == 200 and set(json.loads(backup_report)) == {"clickhouse", "postgres", "restore"}
        assert request(backup_url)[0] == 401
        assert json.loads(request(caps, headers=headers)[1])["features"]["metrics"] == "legacy"
        legacy_url = dashboard + f"/api/instances/{job}/metrics"
        legacy = json.loads(eventually(lambda: request(legacy_url, headers=headers), 200))
        assert legacy["cpu_time_ns"] == 41
        set_mode(job, "shadow")
        assert json.loads(request(caps, headers=headers)[1])["features"]["metrics"] == "shadow"
        assert request(legacy_url, headers=headers)[0] == 200
        shadow_token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"project_id": "default", "scopes": ["metrics:read"]}, headers), 200))
        shadow_metrics = query_origin + f"/monitor/v1/instances/{job}/metrics"
        shadow_auth = {"Authorization": "Bearer " + shadow_token["access_token"]}
        eventually(lambda: request(shadow_metrics, headers=shadow_auth), 404)
        legacy_start = int(pg(f"SELECT from_ms FROM vmotter.observation_history_routes WHERE job_id='{job}' AND legacy"))
        for stamp, cpu in [(legacy_start + 100, 1000), (legacy_start + 1100, 500001000)]:
            ch(f"INSERT INTO instance_samples (project_id,vm_id,sampled_at_ms,cpu_time_ns,vcpus) "
               f"VALUES ('default','{resource}',{stamp},{cpu},2),"
               f"('other','{resource}',{stamp},{cpu * 2000},2)", True)
        time.sleep(max(0, (legacy_start + 1200 - int(time.time()*1000))/1000))
        set_mode(job, "monitor")
        set_mode(foreign_job, "monitor")
        assert json.loads(request(caps, headers=headers)[1])["features"]["metrics"] == "monitor"
        assert request(dashboard + f"/api/instances/{job}/metrics", headers=headers)[0] == 404
        request_token = {"project_id": "default", "scopes": ["metrics:read", "history:read"]}
        assert request(dashboard + "/api/monitor-token", request_token, {**headers, "Origin": "https://other.example.test"})[0] == 403
        token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token", request_token, headers), 200))
        authorization = {"Authorization": "Bearer " + token["access_token"]}
        metrics = query_origin + f"/monitor/v1/instances/{job}/metrics"
        body = eventually(lambda: request(metrics, headers=authorization), 200)
        assert json.loads(body) is None
        active = json.loads(request(lease, context=node_tls)[1])
        placement = next(item for item in active["instances"] if item["resource_id"] == resource)
        batch_id = str(uuid.uuid4())
        batch = {"version": 1, "batches": [{
            "batch_id": batch_id, "source_id": host, "kind": "instance_metrics", "resource_id": resource,
            "generation": placement["generation"], "records": [{
                "event_id": str(uuid.uuid4()), "sampled_at_ms": int(time.time() * 1000),
                "cpu_time_ns": "9007199254740993", "vcpus": 2,
            }],
        }]}
        assert request(ingest_origin + "/ingest/v1/batches", batch, {"Content-Type": "application/json"}, node_tls)[0] == 200
        assert json.loads(request(metrics, headers=authorization)[1])["cpu_time_ns"] == "9007199254740993"
        assert request(query_origin + f"/monitor/v1/instances/{foreign_job}/metrics", headers=authorization)[0] == 404
        assert len(requests_file.read_text().splitlines()) > 0
        reads_before = requests_file.read_text()
        assert request(metrics, headers=authorization)[0] == 200
        assert requests_file.read_text() == reads_before
        set_mode(job, "legacy", store=True)
        eventually(lambda: request(metrics, headers=authorization), 404)
        assert request(legacy_url, headers=headers)[0] == 200
        set_mode(job, "monitor")
        assert json.loads(eventually(lambda: request(metrics, headers=authorization), 200))["cpu_time_ns"] == "9007199254740993"
        if replicas:
            stops = []
            replica_addresses = []
            for index, (replica_key, replica_cert, replica_identity) in enumerate(replicas):
                management_port, query_port = port(), port()
                _, stop = start(os.environ.get("VMOTTER_TEST_MONITOR", "target/debug/vmotter-monitor"),
                    settings(f"replica-{index}.json", {
                        "management_listen": f"127.0.0.1:{management_port}", "query_listen": f"127.0.0.1:{query_port}",
                        "runtime": {"management_tls": tls(replica_cert, replica_key),
                                    "master": {"origin": master_origin, "identity": str(replica_identity),
                                               "ca_certificate": ca, "issuer": "fixture", "installation_id": installation},
                                    "reader": connection(reader), "writer": connection(writer)},
                    }))
                stops.append(stop)
                replica_query = f"http://127.0.0.1:{query_port}/monitor/v1/instances/{job}/metrics"
                assert json.loads(eventually(lambda: request(replica_query, headers=authorization), 200))["cpu_time_ns"] == "9007199254740993"
                replica_addresses.append(f"https://127.0.0.1:{management_port}")
            assert request(replica_addresses[-1] + "/ingest/v1/batches", batch, {"Content-Type": "application/json"}, node_tls)[0] == 200
            for stop in stops:
                stop()
            assert json.loads(request(metrics, headers=authorization)[1])["cpu_time_ns"] == "9007199254740993"
            print("verified Monitor 1 -> 3 -> 1 on shared ClickHouse", flush=True)
        if browser:
            newer = {**batch, "batches": [{**batch["batches"][0], "batch_id": str(uuid.uuid4()), "records": [
                {"event_id": str(uuid.uuid4()), "sampled_at_ms": int(time.time()*1000),
                 "cpu_time_ns": "9007204254740993", "vcpus": 2},
            ]}]}
            assert request(ingest_origin + "/ingest/v1/batches", newer, {"Content-Type":"application/json"}, node_tls)[0] == 200
            class BrowserProxy(BaseHTTPRequestHandler):
                def forward(self):
                    monitor = self.path.startswith("/monitor/v1/")
                    upstream = (query_origin if monitor else dashboard) + self.path
                    headers = {key: value for key, value in self.headers.items()
                               if key.lower() not in ({"connection", "cookie"} if monitor else {"connection"})}
                    data = self.rfile.read(int(self.headers.get("Content-Length", "0"))) if self.command != "GET" else None
                    message = Request(upstream, data=data, headers=headers, method=self.command)
                    try:
                        response = urlopen(message, timeout=10)
                    except HTTPError as error:
                        response = error
                    with response:
                        body = response.read()
                        self.send_response(response.code)
                        for key in ("Cache-Control", "Content-Type", "Set-Cookie"):
                            if key in response.headers:
                                self.send_header(key, response.headers[key])
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)

                do_GET = do_POST = do_PUT = forward

                def log_message(self, *_):
                    pass

            proxy = ThreadingHTTPServer(("127.0.0.1", 0), BrowserProxy)
            proxy_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            proxy_context.load_cert_chain(master_cert, master_key)
            proxy.socket = proxy_context.wrap_socket(proxy.socket, server_side=True)
            thread = threading.Thread(target=proxy.serve_forever, daemon=True)
            thread.start()
            try:
                proxy_origin = f"https://127.0.0.1:{proxy.server_port}"
                cli = [os.environ.get("VMOTTER_TEST_MASTER", "target/debug/vmotter"),
                       "monitor-metrics", job, "--origin", proxy_origin]
                secret = token["access_token"].encode()
                untrusted = subprocess.run(cli, input=secret, capture_output=True)
                assert untrusted.returncode and b"panicked" not in untrusted.stderr
                latest = json.loads(invoke(*cli, "--ca-certificate", ca, data=secret))
                assert latest["cpu_time_ns"].isdigit(), latest
                history = json.loads(invoke(*cli, "--ca-certificate", ca, "--history-hours", "24", data=secret))
                assert history["points"], history
                subprocess.run(["node", browser], input=json.dumps({
                    "dashboard": proxy_origin, "cookie": cookie, "job": job,
                }).encode(), check=True)
            finally:
                proxy.shutdown()
                proxy.server_close()
            set_mode(job, "monitor")
        history_url = query_origin + f"/monitor/v1/instances/{job}/history?hours=24"
        history = json.loads(eventually(lambda: request(history_url, headers=authorization), 200))
        assert any(point["cpu_percent"] is not None and 24 <= point["cpu_percent"] <= 26
                   for point in history["points"]), "legacy history was missing or crossed project ownership"
        audit = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"scope_type": "installation", "scopes": ["audit:read"]}, headers), 200))
        audit_headers = {"Authorization": "Bearer " + audit["access_token"]}
        assert request(metrics, headers=audit_headers)[0] == 403
        audit_url = query_origin + "/monitor/v1/audit"

        def journal_rows(url, auth, key="items"):
            status, body = request(url, headers=auth)
            if status == 200 and not json.loads(body)[key]:
                return 202, body
            return status, body

        expected_audit = int(pg("SELECT count(*) FROM vmotter.observation_journal WHERE action='instance_observation_policy_changed'"))

        def complete_audit():
            status, body = request(audit_url, headers=audit_headers)
            if status == 200 and sum(entry["action"] == "instance_observation_policy_changed"
                                     for entry in json.loads(body)["items"]) != expected_audit:
                return 202, body
            return status, body

        assert expected_audit > 0
        audited = json.loads(eventually(complete_audit, 200))["items"]
        assert any(entry["data"] and json.loads(entry["data"]).get("actor_id")
                   and json.loads(entry["data"]).get("after", {}).get("metrics") == "monitor"
                   for entry in audited if entry["action"] == "instance_observation_policy_changed")
        balancer = str(uuid.uuid4())
        pg(f"INSERT INTO vmotter.load_balancer_identities(id,hostname,project_id) VALUES ('{balancer}','traffic.test','default')")
        mode_request = Request(dashboard + "/api/settings/observation/load-balancers/" + balancer,
                               data=b'{"traffic":"monitor"}', headers=headers, method="PUT")
        with urlopen(mode_request, timeout=5) as result:
            assert result.status == 204
        minute = int(time.time()) // 60 * 60 - 60
        counters = json.dumps({"requests": 11, "errors_5xx": 2, "received_bytes": 900, "sent_bytes": 721})
        pg(f"INSERT INTO vmotter.load_balancer_samples_pending(project_id,load_balancer_id,hostname,window_start,counters) "
           f"VALUES ('default','{balancer}','traffic.test',{minute},'{counters}')")
        traffic = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"project_id": "default", "scopes": ["traffic:read"]}, headers), 200))
        traffic_headers = {"Authorization": "Bearer " + traffic["access_token"]}
        traffic_url = query_origin + f"/monitor/v1/load-balancers/{balancer}/traffic"
        windows = json.loads(eventually(lambda: journal_rows(traffic_url, traffic_headers, "windows"), 200))["windows"]
        assert int(windows[0]["requests"]) == 11 and int(windows[0]["errors_5xx"]) == 2
        assert request(audit_url, headers=traffic_headers)[0] == 403
        def update_json(url, payload, method="PUT", credentials=headers):
            message = Request(dashboard + url, data=json.dumps(payload).encode(), headers=credentials, method=method)
            try:
                with urlopen(message, timeout=5) as result:
                    return result.status, result.read(), result.headers
            except HTTPError as error:
                return error.code, error.read(), error.headers

        users_api = "/api/users"
        password = uuid.uuid4().hex
        created = update_json(users_api, {"username": "fixture-user", "password": password}, "POST")
        assert created[0] == 201, created[:2]
        user = json.loads(created[1])
        identity_path = users_api + "/" + user["id"]
        first_project = "/api/projects/default/members/" + user["id"]
        second_project = "/api/projects/other/members/" + user["id"]
        membership = update_json(first_project, {"version": user["version"], "role": "viewer"})
        assert membership[0] == 200, membership[:2]
        assert update_json(second_project, {"version": user["version"], "role": "operator"})[0] == 409
        membership_version = json.loads(membership[1])["version"]
        membership = update_json(second_project, {"version": membership_version, "role": "operator"})
        assert membership[0] == 200, membership[:2]
        actor = pg(f"SELECT data->>'actor_id' FROM vmotter.observation_journal "
                   f"WHERE action='user_created' AND resource_id='{user['id']}'")
        uuid.UUID(actor)
        assert pg(f"SELECT count(*) FROM vmotter.observation_journal WHERE action='project_membership_changed' "
                  f"AND resource_id='{user['id']}' AND project_id IS NOT NULL "
                  f"AND data->>'actor_id'='{actor}' AND data#>>'{{before,role}}' IS NULL") == "2"
        console = {"Host": "console.example.test", "Origin": "https://console.example.test",
                   "Content-Type": "application/json"}
        # The existing controller login rate limit is shared by its dashboard surfaces.
        login_result = update_json("/api/login", {"username": "fixture-user", "password": password}, "POST", console)
        assert login_result[0] == 200, login_result[:2]
        console["Cookie"] = login_result[2]["Set-Cookie"].split(";")[0]
        profile = json.loads(request(dashboard + "/api/account", headers=console)[1])
        assert profile["project"] == "default" and profile["read_only"] and profile["projects"] == ["default", "other"]
        assert request(backup_url, headers=console)[0] == 404
        assert update_json("/api/jobs", {}, "POST", console)[0] == 403
        assert update_json("/api/monitor-token", {"project_id": "other", "scopes": ["metrics:read"]}, "POST", console)[0] == 404
        project_token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"project_id": "default", "scopes": ["metrics:read"]}, console), 200))
        project_auth = {"Authorization": "Bearer " + project_token["access_token"]}
        eventually(lambda: request(metrics, headers=project_auth), 200)
        switched = update_json("/api/account/project", {"project_id": "other"}, "POST", console)
        assert switched[0] == 200, switched[:2]
        assert request(dashboard + "/api/account", headers=console)[0] == 401
        console["Cookie"] = switched[2]["Set-Cookie"].split(";")[0]
        profile = json.loads(request(dashboard + "/api/account", headers=console)[1])
        assert profile["project"] == "other" and not profile["read_only"]
        eventually(lambda: request(metrics, headers=project_auth), 401)
        updated = update_json(identity_path, {"version": json.loads(membership[1])["version"],
                              "enabled": False}, "PATCH")
        assert updated[0] == 200, updated[:2]
        assert request(dashboard + "/api/account", headers=console)[0] == 401
        created_admin = update_json(users_api, {"username": "fixture-owner", "password": password,
                                                  "installation_role": "admin"}, "POST")
        assert created_admin[0] == 201, created_admin[:2]
        owner = json.loads(created_admin[1])
        assert update_json(users_api + "/" + owner["id"], {"version": owner["version"], "enabled": False}, "PATCH")[0] == 409
        set_mode(job, "disabled", True)
        logs_grant = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"project_id": "default", "scopes": ["logs:read"]}, headers), 200))
        logs_headers = {"Authorization": "Bearer " + logs_grant["access_token"]}
        logs_url = query_origin + f"/monitor/v1/instances/{job}/logs"
        eventually(lambda: request(logs_url, headers=logs_headers), 200)
        lease_state = json.loads(request(lease, context=node_tls)[1])
        serial = next(item for item in lease_state["serial_logs"] if item["resource_id"] == resource)
        assert all(item["resource_id"] != resource for item in lease_state["instances"])
        entry = {"event_id": str(uuid.uuid4()), "observed_at_ms": int(time.time() * 1000), "code": "kernel_panic"}
        serial_batch = {"version": 1, "source_id": host, "resource_id": resource,
                        "generation": serial["generation"], "records": [entry]}
        ingest_headers = {**json_headers, "X-VMotter-Policy-Revision": str(lease_state["revision"])}
        invalid_batch = {**serial_batch, "records": [{**entry, "code": "synthetic-credential-text"}]}
        assert request(ingest_origin + "/ingest/v1/serial", invalid_batch, ingest_headers, node_tls)[0] == 400
        for _ in range(2):
            assert request(ingest_origin + "/ingest/v1/serial", serial_batch, ingest_headers, node_tls)[0] == 200
        assert json.loads(eventually(lambda: journal_rows(logs_url, logs_headers), 200))["items"] == [entry]
        set_mode(job, "disabled", True, True)
        raw_token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"project_id": "default", "scopes": ["logs:raw"]}, headers), 200))
        raw_headers = {"Authorization": "Bearer " + raw_token["access_token"]}
        previous_generation = serial["generation"]

        def raw_lease():
            status, body = request(lease, context=node_tls)
            if status == 200:
                result = json.loads(body)
                generation = next(item["generation"] for item in result["serial_logs"] if item["resource_id"] == resource)
                if resource not in result["raw_serial_logs"] or generation == previous_generation:
                    return 202, body
            return status, body

        raw_state = json.loads(eventually(raw_lease, 200))
        generation = next(item["generation"] for item in raw_state["serial_logs"] if item["resource_id"] == resource)
        entry = {"event_id": str(uuid.uuid4()), "observed_at_ms": int(time.time() * 1000),
                 "code": "boot", "text": "Booting Linux 6.1"}
        raw_ingest = {**serial_batch, "generation": generation, "records": [entry]}
        raw_ingest_headers = {**json_headers, "X-VMotter-Policy-Revision": str(raw_state["revision"])}
        assert request(ingest_origin + "/ingest/v1/serial",
                       {**raw_ingest, "records": [{**entry, "text": "password=synthetic-credential"}]},
                       raw_ingest_headers, node_tls)[0] in (400, 503)
        eventually(lambda: request(ingest_origin + "/ingest/v1/serial", raw_ingest, raw_ingest_headers, node_tls), 200)
        bounds = {"raw": "true", "from_ms": entry["observed_at_ms"] - 60_000,
                  "to_ms": int(time.time() * 1000) + 1, "request_id": str(uuid.uuid4())}
        time.sleep(0.05)
        raw_url = logs_url + "?" + urlencode(bounds)
        assert request(raw_url, headers=logs_headers)[0] == 403
        original = json.loads(eventually(lambda: request(raw_url, headers=raw_headers), 200))
        assert original["items"] == [entry]
        assert json.loads(request(raw_url, headers=raw_headers)[1]) == original
        assert pg("SELECT count(*) FROM vmotter.observation_audit_access") == "1"
        assert request(logs_url + "?" + urlencode({**bounds, "export": "true"}), headers=raw_headers)[0] == 409
        pg("ALTER TABLE vmotter.observation_audit_access ADD CONSTRAINT fixture_denied CHECK (false) NOT VALID")
        blocked = request(logs_url + "?" + urlencode({**bounds, "request_id": str(uuid.uuid4())}), headers=raw_headers)
        assert blocked[0] == 503 and b"Booting Linux" not in blocked[1], blocked
        pg("ALTER TABLE vmotter.observation_audit_access DROP CONSTRAINT fixture_denied")
        set_mode(job, "disabled", False)
        eventually(lambda: request(logs_url, headers=logs_headers), 404)
        fleet_id = pg(f"INSERT INTO vmotter.fleet_host_events(host_id,actor,source,action,details) "
                      f"VALUES('{host}','fixture-admin','console','registered','{{}}') RETURNING id").splitlines()[0]
        fleet_grant = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"scope_type": "installation", "scopes": ["events:read"]}, headers), 200))
        fleet_headers = {"Authorization": "Bearer " + fleet_grant["access_token"]}
        fleet_url = query_origin + f"/monitor/v1/fleet/events?event={fleet_id}"
        fleet_rows = json.loads(eventually(lambda: journal_rows(fleet_url, fleet_headers, "rows"), 200))["rows"]
        assert [row["actor"] for row in fleet_rows] == ["fixture-admin"]
        assert request(fleet_url, headers=logs_headers)[0] == 403

        edge_grant = json.loads(eventually(lambda: request(dashboard + "/api/settings/observation/registrations",
            {"host_id": host, "role": "edge"}, headers), 201))
        edge_pem = directory / "edge-observer.pem"
        result = invoke(os.sys.executable, "scripts/observation-identity.py", "enroll",
            "--origin", master_origin, "--ca", ca, "--identity", str(edge_pem),
            "--registration-id", edge_grant["registration_id"], data=edge_grant["registration_token"].encode())
        source = json.loads(result)["source_id"]
        edge_context = client(edge_pem, edge_pem)

        def edge_lease():
            status, body = request(lease, context=edge_context)
            if status == 200 and not json.loads(body).get("service"):
                return 202, body
            return status, body

        eventually(edge_lease, 200)
        previous_edge_context = edge_context
        replacement = json.loads(invoke(os.sys.executable, "scripts/observation-identity.py", "renew",
            "--origin", master_origin, "--ca", ca, "--identity", str(edge_pem)))
        assert replacement["source_id"] == source
        edge_context = client(edge_pem, edge_pem)
        edge_policy = json.loads(eventually(edge_lease, 200))
        eventually(lambda: request(lease, context=previous_edge_context), 503)
        assert edge_policy["source_id"] == source and edge_policy["instances"] == []
        service_id = edge_policy["service"]["resource_id"]
        data = {"version": 1, "source_id": source, "resource_id": service_id, "generation": 1,
                "records": [{"event_id": str(uuid.uuid4()), "observed_at_ms": int(time.time()*1000),
                             "code": "service_failure"}]}
        edge_metadata = {**json_headers, "X-VMotter-Policy-Revision": str(edge_policy["revision"])}
        eventually(lambda: request(ingest_origin + "/ingest/v1/service-logs", data, edge_metadata, edge_context), 200)
        service_token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
            {"scope_type": "installation", "scopes": ["logs:read", "metrics:read"]}, headers), 200))
        service_headers = {"Authorization": "Bearer " + service_token["access_token"]}
        service_url = query_origin + f"/monitor/v1/services/{service_id}/logs"
        assert json.loads(eventually(lambda: journal_rows(service_url, service_headers), 200))["items"] == data["records"]
        assert json.loads(request(service_url + "?hours=6", headers=service_headers)[1])["items"] == data["records"]
        assert request(service_url + "?hours=25", headers=service_headers)[0] == 400
        edge_report_headers = {**json_headers, "Host": "admin.example.test", "Authorization": "Bearer " + edge_token}
        edge_generation = int(pg("SELECT generation FROM vmotter.edge_policy WHERE id"))
        assert request(dashboard + "/edge/status", {"generation": edge_generation, "applied": True,
            "http_routes": 0, "tcp_routes": 0, "edge_bytes": {"host": "fixture-edge",
            "rx": 120, "tx": 240, "seconds": 30}}, edge_report_headers)[0] == 204
        stored_url = query_origin + "/monitor/v1/installation/history?kind=edge&hours=6"
        saved = json.loads(eventually(lambda: journal_rows(stored_url, service_headers, "rows"), 200))["rows"]
        assert json.loads(saved[0]["payload"])["rx"] == 120
        assert isinstance(saved[0]["sampled_at_ms"], int)
        vks_url = query_origin + "/monitor/v1/installation/history?kind=vks&hours=24&cluster=fixture"
        nodes = json.loads(eventually(lambda: journal_rows(vks_url, service_headers, "rows"), 200))["rows"]
        assert {json.loads(row["payload"])["role"] for row in nodes} == {"master", "worker"}
        assert request(stored_url, headers=logs_headers)[0] == 403
        assert request(service_url, headers=logs_headers)[0] == 403
        event = {"event_id": str(uuid.uuid4()), "sampled_at_ms": int(time.time()*1000), "service_errors": "3"}
        envelope = {"version": 1, "batches": [{"source_id": source, "batch_id": str(uuid.uuid4()),
                     "resource_id": service_id, "generation": 1, "kind": "service_metrics", "records": [event]}]}
        assert request(ingest_origin + "/ingest/v1/batches", envelope, edge_metadata, edge_context)[0] == 200
        service_metrics = query_origin + f"/monitor/v1/services/{service_id}/metrics"
        assert json.loads(request(service_metrics, headers=service_headers)[1])["current"]["service_errors"] == "3"
        # Exercise two authenticated Edge identities and a replay of a durable fragment.
        another_host = str(uuid.uuid4())
        pg(f"INSERT INTO vmotter.fleet_hosts(id,worker_name) VALUES('{another_host}','other-edge')")
        another_grant = json.loads(eventually(lambda: request(dashboard + "/api/settings/observation/registrations",
            {"host_id": another_host, "role": "edge"}, headers), 201))
        another_pem = directory / "another-edge.pem"
        second = json.loads(invoke(os.sys.executable, "scripts/observation-identity.py", "enroll",
            "--origin", master_origin, "--ca", ca, "--identity", str(another_pem),
            "--registration-id", another_grant["registration_id"], data=another_grant["registration_token"].encode()))
        another_context = client(another_pem, another_pem)
        direct = update_json("/api/settings/observation/load-balancers/" + balancer,
                             {"traffic": "monitor", "direct_edge": True})
        assert direct[0] == 204, direct[:2]
        pg(f"UPDATE vmotter.observation_balancer_policy SET direct_since_ms={minute*1000} WHERE balancer_id='{balancer}'")
        for index, (sender, context) in enumerate([(source, edge_context), (second["source_id"], another_context)]):
            def transport_policy():
                code, body = request(lease, context=context)
                if code == 200 and balancer not in json.loads(body)["traffic_endpoints"]:
                    return 202, body
                return code, body
            latest = json.loads(eventually(transport_policy, 200))
            edge_headers = {**json_headers, "X-VMotter-Policy-Revision": str(latest["revision"])}
            fragment = {"event_id": str(uuid.uuid4()), "balancer_id": balancer, "hostname": "traffic.test",
                        "minute_ms": minute*1000, "requests": str(3 + index), "errors_5xx": str(index),
                        "received_bytes": "100", "sent_bytes": "50"}
            traffic_payload = {"version": 1, "source_id": sender, "records": [fragment]}
            endpoint = ingest_origin + "/ingest/v1/traffic"
            eventually(lambda: request(endpoint, traffic_payload, edge_headers, context), 200)
            assert request(endpoint, traffic_payload, edge_headers, context)[0] == 200
            assert request(endpoint, {**traffic_payload, "records": [{**fragment, "hostname": "unowned.example.test"}]},
                           edge_headers, context)[0] == 403
        result = json.loads(eventually(lambda: journal_rows(traffic_url, traffic_headers, "windows"), 200))
        assert result["expected_edges"] == 2
        assert int(result["windows"][0]["requests"]) == 7 and int(result["windows"][0]["observed_edges"]) == 2
        balancer_policy = "/api/settings/observation/load-balancers/" + balancer
        for mode, direct_edge in [("legacy", False), ("monitor", False), ("monitor", True)]:
            assert update_json(balancer_policy, {"traffic": mode, "direct_edge": direct_edge})[0] == 204
            if mode == "legacy":
                eventually(lambda: request(traffic_url, headers=traffic_headers), 404)
                continue

            def preserved_direct_history():
                status, body = journal_rows(traffic_url, traffic_headers, "windows")
                if status == 200:
                    rows = json.loads(body)["windows"]
                    if len(rows) != 1 or int(rows[0]["requests"]) != 7:
                        return 202, body
                return status, body

            eventually(preserved_direct_history, 200)
        cursor = int(pg("SELECT coalesce(max(id),0) FROM vmotter.observation_journal"))
        ids = pg(f"""WITH inserted AS (
            INSERT INTO vmotter.observation_journal(kind,resource_id,action,data)
            SELECT 'audit','{resource}','fixture_journal_paging',jsonb_build_object('value',repeat('x',4096))
            FROM generate_series(1,125)
            RETURNING id
        ) SELECT id FROM inserted ORDER BY id""").splitlines()
        expected_ids = sorted(int(value) for value in ids)
        copied_ids = []
        journal_url = master_origin + "/api/internal/monitor/v1/journal"
        while len(copied_ids) < len(expected_ids):
            body = eventually(lambda: request(journal_url + f"?after={cursor}", context=monitor_tls), 200)
            assert len(body) <= 256 * 1024
            page = json.loads(body)
            assert page and page[0]["id"] > cursor
            copied_ids.extend(item["id"] for item in page if item["action"] == "fixture_journal_paging")
            cursor = page[-1]["id"]
        assert copied_ids == expected_ids
        assert request(dashboard + "/api/logout", {}, headers)[0] == 200
        eventually(lambda: request(metrics, headers=authorization), 401)

        # Startup replays the schema against a journal that already contains installation metrics.
        saved_metric = int(pg("SELECT max(id) FROM vmotter.observation_journal WHERE kind='installation_metric'"))
        stop_master()
        _, stop_master = run_master()
        eventually(lambda: request(dashboard + "/ui/config"), 200)
        assert pg(f"SELECT kind FROM vmotter.observation_journal WHERE id={saved_metric}") == "installation_metric"

        if os.getenv("VMOTTER_TEST_MASTER_OUTAGE") == "1":
            with urlopen(login, timeout=5) as result:
                headers["Cookie"] = result.headers["Set-Cookie"].split(";")[0]
            set_mode(job, "monitor", False, False)
            live_token = json.loads(eventually(lambda: request(dashboard + "/api/monitor-token",
                {"project_id": "default", "scopes": ["metrics:read"]}, headers), 200))
            live_auth = {"Authorization": "Bearer " + live_token["access_token"]}
            eventually(lambda: request(metrics, headers=live_auth), 200)
            node_identity = directory / "node-outage.pem"
            node_identity.write_bytes(Path(node_cert).read_bytes() + Path(node_key).read_bytes())
            node_identity.chmod(0o600)
            node_state = directory / "node-outage-spool"
            node_state.mkdir()
            observed = directory / "node-outage-collections"
            observed.touch()
            collector = directory / "node-outage-collector"
            collector.write_text(f"""#!{os.sys.executable}
import json, sys, time
lease = json.load(sys.stdin)
stamp = int(time.time() * 1000)
with open({str(observed)!r}, "a") as calls:
    print(stamp, file=calls)
print(json.dumps({{"instances": [{{"resource_id": p["resource_id"], "generation": p["generation"],
    "sampled_at_ms": stamp, "cpu_time_ns": str(stamp * 1000000), "vcpus": 2}}
    for p in lease["instances"]], "host": None}}))
""")
            collector.chmod(0o700)
            start(os.environ.get("VMOTTER_TEST_NODE", "target/debug/vmotter-node-observer"),
                  settings("node-outage.json", {"master_origin": master_origin, "ca_certificate": ca,
                      "identity": str(node_identity), "collector": str(collector),
                      "state_directory": str(node_state)}))
            eventually(lambda: (200 if observed.stat().st_size else 202, b""), 200)
            stop_master()
            stopped_at = time.monotonic()
            time.sleep(31)
            stale = json.loads(eventually(lambda: request(metrics, headers=live_auth), 503))
            assert stale["error"] == "policy_stale", stale
            time.sleep(max(0, 302 - (time.monotonic() - stopped_at)))
            collected = observed.read_text().splitlines()
            assert len(collected) > 2, collected
            time.sleep(10)
            assert collected == observed.read_text().splitlines(), "Node collected after lease expiry"
            run_master()
            eventually(lambda: request(state, context=monitor_tls), 200)
            eventually(lambda: (200 if len(observed.read_text().splitlines()) > len(collected) else 202, b""), 200)
            print(json.dumps({"master_outage_seconds": round(time.monotonic() - stopped_at, 2),
                              "collections_before_lease_expiry": len(collected),
                              "lease_expiry_blocked_collection": True, "collection_resumed": True}), flush=True)


if __name__ == "__main__":
    main()
