"""Exercise product Master with isolated PostgreSQL, Monitor and ClickHouse."""

from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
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
    reader, writer = database + "_r", database + "_w"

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

        ch(f"CREATE DATABASE {database}")
        stack.callback(ch, f"DROP DATABASE IF EXISTS {database} SYNC")
        ch(Path(__file__).resolve().parents[1].joinpath("sql/metrics_v1.sql").read_text(), True)
        ch(Path(__file__).resolve().parents[1].joinpath("sql/journal_v1.sql").read_text(), True)
        for user, privilege in [(reader, "SELECT"), (writer, "INSERT")]:
            ch(f"CREATE USER {user} IDENTIFIED WITH no_password")
            stack.callback(ch, f"DROP USER IF EXISTS {user}")
            ch(f"GRANT {privilege} ON {database}.observation_metrics_v1 TO {user}")
            ch(f"GRANT {privilege} ON {database}.observation_journal_v1 TO {user}")

        ca = str(directory / "ca.crt")
        invoke("openssl", "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes",
               "-subj", "/CN=Master runtime fixture CA", "-days", "1", "-keyout", str(directory / "ca.key"), "-out", ca)
        master_key, master_cert = certificate(directory, "master", "serverAuth", 1)
        monitor_key, monitor_cert = certificate(directory, "monitor", "serverAuth,clientAuth", 2)
        node_key, node_cert = certificate(directory, "node", "clientAuth", 3)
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

        def identity(cert):
            return {
                "certificate_sha256": list(hashlib.sha256(ssl.PEM_cert_to_DER_cert(Path(cert).read_text())).digest()),
                "valid_until_ms": int(time.time() * 1000) + 120_000,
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

        master_settings = settings("master.json", {
            "dashboard_hosts": {"console": "console.example.test", "admin": "admin.example.test"},
            "workers": {"node": {"ssh_target": "127.0.0.1", "binary": "/nonexistent/worker",
                                 "storage": "/nonexistent", "images": {"test": "/nonexistent/image"}}},
            "observation_master": {
                "listen": f"127.0.0.1:{master}", "tls": tls(master_cert, master_key), "issuer": "fixture",
                "key_id": "fixture", "signing_key": str(signing), "monitor_origins": [ingest_origin],
                "monitors": [identity(monitor_cert)], "audit_read": True,
                "enrollment": {"ca_certificate": ca, "ca_private_key": str(directory / "ca.key"), "trust_chain": ca},
                "nodes": {"node": {"host_id": host, "identity": identity(node_cert)}},
            },
        })
        static = directory / "static"
        static.mkdir()
        (static / "index.html").touch()
        start(os.environ.get("VMOTTER_TEST_MASTER", "target/debug/vmotter"), "serve",
              "--config", master_settings, "--bind", f"127.0.0.1:{http}", "--dashboard", str(static),
              env={**os.environ, "VMOTTER_ADMIN_TOKEN": admin})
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
                        "reader": connection(reader), "writer": connection(writer), "journal": True},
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

        def set_mode(job_id, mode):
            method = Request(dashboard + "/api/settings/observation/instances/" + job_id,
                             data=json.dumps({"metrics": mode, "history": mode}).encode(), headers=headers, method="PUT")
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
        assert json.loads(request(caps, headers=headers)[1])["features"]["metrics"] == "legacy"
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
        assert request(query_origin + f"/monitor/v1/instances/{job}/history?hours=24", headers=authorization)[0] == 200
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

        audit_items = json.loads(eventually(lambda: journal_rows(audit_url, audit_headers), 200))["items"]
        assert sum(entry["action"] == "instance_observation_policy_changed" for entry in audit_items) == 2
        balancer = str(uuid.uuid4())
        pg(f"INSERT INTO vmotter.load_balancer_identities(id,hostname,project_id) VALUES ('{balancer}','traffic.test','default')")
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
        console = {"Host": "console.example.test", "Origin": "https://console.example.test",
                   "Content-Type": "application/json"}
        # The existing controller login rate limit is shared by its dashboard surfaces.
        login_result = update_json("/api/login", {"username": "fixture-user", "password": password}, "POST", console)
        assert login_result[0] == 200, login_result[:2]
        console["Cookie"] = login_result[2]["Set-Cookie"].split(";")[0]
        profile = json.loads(request(dashboard + "/api/account", headers=console)[1])
        assert profile["project"] == "default" and profile["read_only"] and profile["projects"] == ["default", "other"]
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
        assert request(dashboard + "/api/logout", {}, headers)[0] == 200
        eventually(lambda: request(metrics, headers=authorization), 401)


if __name__ == "__main__":
    main()
