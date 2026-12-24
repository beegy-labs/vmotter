#!/usr/bin/env python3
"""Read one batch from a local libvirt connection for a Node sender."""

import json
import os
from pathlib import Path
import re
import sys
import time
from uuid import UUID

MAX_INPUT_BYTES = 1024 * 1024
MAX_LEASE_MS = 300_000
MAX_COUNTER = (1 << 64) - 1

INDEXED = re.compile(r"^(net|block)\.[0-9]+\.(.+)$")
DOM_COUNTERS = {
    ("net", "rx.bytes"): "network_rx_bytes",
    ("net", "tx.bytes"): "network_tx_bytes",
    ("block", "rd.bytes"): "disk_read_bytes",
    ("block", "wr.bytes"): "disk_write_bytes",
    ("block", "rd.reqs"): "disk_read_requests",
    ("block", "wr.reqs"): "disk_write_requests",
}


def milliseconds():
    return time.time_ns() // 1_000_000


def read_policy(stream, now_ms):
    raw = stream.read(MAX_INPUT_BYTES + 1)
    if len(raw) > MAX_INPUT_BYTES:
        raise ValueError("collection policy exceeds input limit")
    policy = json.loads(raw)
    issued = policy["issued_at_ms"]
    expires = policy["valid_until_ms"]
    if (
        type(issued) is not int
        or type(expires) is not int
        or not issued <= now_ms < expires <= issued + MAX_LEASE_MS
    ):
        raise ValueError("collection policy lease is invalid")
    mappings = {}
    for resource in policy["instances"]:
        resource_id = UUID(resource["resource_id"])
        generation = resource["generation"]
        if (
            resource_id.int == 0
            or resource_id in mappings
            or type(generation) is not int
            or not 0 < generation <= MAX_COUNTER
        ):
            raise ValueError("invalid or repeated collection resource")
        if type(resource["store_metrics"]) is not bool:
            raise ValueError("invalid storage policy")
        mappings[resource_id] = generation if resource["store_metrics"] else None
    host = policy.get("host")
    host_mapping = None
    if host is not None:
        host_id = UUID(host["resource_id"])
        generation = host["generation"]
        if host_id.int == 0 or type(generation) is not int or not 0 < generation <= MAX_COUNTER:
            raise ValueError("invalid host collection resource")
        if host.get("store_metrics") is True:
            host_mapping = (host_id, generation)
    return (
        expires,
        {key: generation for key, generation in mappings.items() if generation is not None},
        host_mapping,
    )


def counters(stats):
    values = {}
    for key, value in stats.items():
        if type(value) is not int or not 0 <= value <= MAX_COUNTER:
            continue
        if key == "cpu.time":
            values["cpu_time_ns"] = value
            continue
        match = INDEXED.fullmatch(key)
        if match is None:
            continue
        field = DOM_COUNTERS.get(match.groups())
        if field is not None:
            values[field] = min(values.get(field, 0) + value, MAX_COUNTER)
    output = {key: str(value) for key, value in values.items()}
    vcpus = stats.get("vcpu.current")
    if type(vcpus) is int and 0 < vcpus < (1 << 32):
        output["vcpus"] = vcpus
    return output


def collect(connection, stats_groups, active_flag, mappings, valid_until_ms, clock):
    if not mappings:
        return []
    if clock() >= valid_until_ms:
        raise ValueError("collection policy expired")
    result = connection.getAllDomainStats(stats_groups, active_flag)
    sampled_at = clock()
    if sampled_at >= valid_until_ms:
        raise ValueError("collection policy expired during sample")
    output = []
    for domain, stats in result:
        resource_id = UUID(domain.UUIDString())
        generation = mappings.get(resource_id)
        if generation is None:
            continue
        values = counters(stats)
        if values:
            output.append({
                "resource_id": str(resource_id),
                "generation": generation,
                "sampled_at_ms": sampled_at,
                **values,
            })
    return output


def host_counters(proc, clock_ticks, interfaces=Path("/sys/class/net")):
    with (proc / "stat").open() as stat:
        cpu = stat.readline().split()
        cores = sum(bool(re.match(r"^cpu[0-9]+\s", line)) for line in stat)
    if len(cpu) < 9 or cpu[0] != "cpu" or clock_ticks <= 0:
        raise ValueError("invalid host CPU data")
    # guest and guest_nice already contribute to user and nice.
    ticks = [int(value) for value in cpu[1:9]]
    if any(value < 0 for value in ticks):
        raise ValueError("negative host CPU counter")
    # Omit idle and iowait from the cumulative busy time.
    busy = sum(ticks[:3]) + sum(ticks[5:])
    result = {"cpu_time_ns": str(min(busy * 1_000_000_000 // clock_ticks, MAX_COUNTER))}
    if 0 < cores < (1 << 32):
        result["vcpus"] = cores
    memory_fields = {
        "MemTotal:": "host_memory_total_bytes",
        "MemAvailable:": "host_memory_available_bytes",
    }
    with (proc / "meminfo").open() as memory:
        for line in memory:
            parts = line.split()
            if len(parts) == 3 and parts[0] in memory_fields and parts[2] == "kB":
                value = int(parts[1]) * 1024
                if 0 <= value <= MAX_COUNTER:
                    result[memory_fields[parts[0]]] = str(value)
    try:
        devices = [entry for entry in interfaces.iterdir() if (entry / "device").exists()]
        if devices:
            for key in ("rx", "tx"):
                counters = [int((entry / "statistics" / f"{key}_bytes").read_text()) for entry in devices]
                if all(0 <= value <= MAX_COUNTER for value in counters):
                    result[f"network_{key}_bytes"] = str(min(sum(counters), MAX_COUNTER))
    except (OSError, ValueError):
        # An interface can disappear mid-sample. Keep CPU and memory available.
        result.pop("network_rx_bytes", None)
        result.pop("network_tx_bytes", None)
    return result


def main():
    from contextlib import closing

    expiry, mappings, host_mapping = read_policy(sys.stdin.buffer, milliseconds())
    instances = []
    if mappings:
        import libvirt

        groups = (
            libvirt.VIR_DOMAIN_STATS_CPU_TOTAL
            | libvirt.VIR_DOMAIN_STATS_VCPU
            | libvirt.VIR_DOMAIN_STATS_INTERFACE
            | libvirt.VIR_DOMAIN_STATS_BLOCK
        )
        flags = libvirt.VIR_CONNECT_GET_ALL_DOMAINS_STATS_ACTIVE
        with closing(libvirt.openReadOnly("qemu:///system")) as connection:
            instances = collect(connection, groups, flags, mappings, expiry, milliseconds)

    host = None
    if host_mapping is not None:
        resource_id, generation = host_mapping
        host = {
            "resource_id": str(resource_id),
            "generation": generation,
            "sampled_at_ms": milliseconds(),
            **host_counters(Path("/proc"), os.sysconf("SC_CLK_TCK")),
        }
    if milliseconds() >= expiry:
        raise ValueError("collection policy expired during sample")
    print(json.dumps({"instances": instances, "host": host}))


if __name__ == "__main__":
    main()
