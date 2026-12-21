"""Timed synthetic VM workload for the isolated Monitor runtime fixture."""

from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
import math
import threading
import time
import uuid


def fleet():
    return [
        [(str(uuid.uuid4()), str(uuid.uuid4())) for _ in range(20)]
        for _ in range(100)
    ]


def measure(request, sign, nodes, management, query, context, seconds, hot_target=False):
    start = time.monotonic()
    counters = defaultdict(Counter)
    latencies = defaultdict(list)
    sample_ages = []
    missing_samples = 0
    lock = threading.Lock()
    capacity = {kind: threading.BoundedSemaphore(400) for kind in ("write", "read")}

    def timed(kind, cohort, url, **options):
        nonlocal missing_samples
        began = time.perf_counter()
        sample_age = None
        try:
            status, body = request(url, **options)
            if kind == "read" and status == 200 and time.monotonic() - start >= 15:
                sample_time = (json.loads(body) or {}).get("sampled_at_ms")
                sample_age = time.time() * 1000 - int(sample_time) if sample_time is not None else math.inf
        except OSError:
            status = "transport_error"
        except Exception as error:
            # Worker futures are not collected. Count unexpected response or
            # client errors so the summary cannot silently omit these requests.
            status = f"client_error_{type(error).__name__}"
        finally:
            capacity[kind].release()
        with lock:
            key = (kind, cohort)
            counters[key][status] += 1
            if status == 200:
                latencies[key].append(1000 * (time.perf_counter() - began))
            if sample_age == math.inf:
                missing_samples += 1
            elif sample_age is not None:
                sample_ages.append(sample_age)

    def submit(pool, kind, cohort, url, **options):
        if capacity[kind].acquire(blocking=False):
            pool.submit(timed, kind, cohort, url, **options)
        else:
            with lock:
                counters[kind, cohort]["client_overflow"] += 1

    destinations = [(index, job) for index, resources in enumerate(nodes) for job, _ in resources]
    authorization = {}
    renewed = 0
    next_write = next_read = start
    next_report = start + 60
    writer = reader = 0
    with ThreadPoolExecutor(max_workers=20) as writes, ThreadPoolExecutor(max_workers=32) as reads:
        while (now := time.monotonic()) < start + seconds:
            elapsed = now - start
            clients = 1 if elapsed < 30 else 100 if elapsed < 60 else 500
            if now >= renewed:
                authorization = {"Authorization": "Bearer " + sign()}
                renewed = now + 90
            if now >= next_write:
                node_index = writer % len(nodes)
                source = "synthetic-" + str(node_index)
                stamp = int(time.time() * 1000)
                data = {"version": 1, "batches": [{
                    "batch_id": str(uuid.uuid4()), "source_id": source,
                    "kind": "instance_metrics", "resource_id": resource, "generation": 1,
                    "records": [{"event_id": str(uuid.uuid4()), "sampled_at_ms": stamp,
                                 "cpu_time_ns": str(stamp * 1_000_000), "vcpus": 2}],
                } for _, resource in nodes[node_index]]}
                submit(writes, "write", 100, management + "/ingest/v1/batches",
                       data=data, headers={"Content-Type": "application/json"}, context=context)
                writer += 1
                next_write = max(next_write + 5 / len(nodes), now)
            if now >= next_read:
                _, job = destinations[0 if hot_target else reader % len(destinations)]
                submit(reads, "read", clients, query + f"/monitor/v1/instances/{job}/metrics",
                       headers=authorization)
                reader += 1
                next_read = max(next_read + 5 / clients, now)
            if now >= next_report:
                with lock:
                    print(json.dumps({"elapsed_seconds": int(elapsed), "status_counts": {
                        f"{kind}_{cohort}": dict(statuses) for (kind, cohort), statuses in counters.items()
                    }}), flush=True)
                next_report += 60
            time.sleep(max(0, min(next_write, next_read) - time.monotonic()))
    summary = []
    for (kind, cohort), statuses in sorted(counters.items()):
        samples = sorted(latencies[kind, cohort])
        summary.append({
            "kind": kind, "cohort": cohort, "status_counts": statuses,
            "p50_ms": round(samples[math.ceil(len(samples) * 0.50) - 1], 2) if samples else None,
            "p95_ms": round(samples[math.ceil(len(samples) * 0.95) - 1], 2) if samples else None,
        })
    ages = sorted(sample_ages)
    age_p95 = round(ages[math.ceil(len(ages) * 0.95) - 1], 2) if ages else None
    print(json.dumps({"elapsed_seconds": int(time.monotonic() - start), "groups": summary,
                      "targets": "single" if hot_target else "distributed",
                      "visible_sample_age_p95_ms": age_p95, "missing_samples_after_warmup": missing_samples}),
          flush=True)
    assert summary and all(group["status_counts"].get(200, 0) > 0 for group in summary)
    assert all(group["status_counts"].get(200, 0) == group["status_counts"].total() for group in summary), summary
    assert all(group["p95_ms"] <= 500 for group in summary if group["kind"] == "read"), summary
    if seconds >= 30:
        assert age_p95 is not None and age_p95 <= 10_000 and missing_samples == 0
