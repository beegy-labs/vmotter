#!/usr/bin/env python3
"""Run the monitoring playbook with a VMOtter deployment manifest."""
import ipaddress
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def main():
    directory = Path(__file__).resolve().parent
    manifest = json.loads(Path(sys.argv[1]).read_text())
    variables = Path(os.environ["VMOTTER_MONITORING_VARS"]).resolve(strict=True)
    identity = Path(os.environ["VMOTTER_MONITORING_SSH_KEY"]).resolve(strict=True)
    machines = manifest["machines"]
    with tempfile.TemporaryDirectory(prefix="vmotter-monitoring-") as temporary:
        root = Path(temporary)
        known_hosts = root / "known_hosts"
        inventory = {"all": {"children": {
            "monitoring_storage": {"hosts": {}},
            "monitoring_gateways": {"hosts": {}},
        }}}
        for expected_slot, machine in enumerate(machines, start=1):
            if machine["slot"] != expected_slot:
                raise ValueError("unexpected monitoring slot order")
            address = str(ipaddress.IPv4Address(machine["address"]))
            hostname = machine["hostname"]
            if not re.fullmatch(r"[a-z0-9-]+(?:\.[a-z0-9-]+)+", hostname):
                raise ValueError("invalid monitoring guest hostname")
            if not re.fullmatch(r"ssh-ed25519 [A-Za-z0-9+/]+={0,2}", machine["ssh_host_key"]):
                raise ValueError("invalid monitoring guest public key")
            with known_hosts.open("a") as output:
                output.write(f'{address} {machine["ssh_host_key"]}\n')
            inventory["all"]["children"]["monitoring_gateways"]["hosts"][f"gateway-{expected_slot}"] = {
                "ansible_host": address,
                "monitoring_slot": expected_slot,
                "monitoring_hostname": hostname,
            }
        if machines:
            inventory["all"]["children"]["monitoring_storage"]["hosts"]["gateway-1"] = {}
        inventory["all"]["vars"] = {
            "ansible_user": "ubuntu",
            "ansible_ssh_private_key_file": str(identity),
            "ansible_ssh_common_args": (
                f"-o UserKnownHostsFile={known_hosts} -o StrictHostKeyChecking=yes "
                "-o IdentitiesOnly=yes"
            ),
        }
        inventory_path = root / "inventory.json"
        inventory_path.write_text(json.dumps(inventory))
        extra = []
        if "logs" in manifest:
            policy = manifest["logs"]
            if (type(policy["enabled"]) is not bool or type(policy["days"]) is not int
                    or not 1 <= policy["days"] <= 30):
                raise ValueError("invalid log policy")
            extra = ["-e", json.dumps({
                "vmotter_log_policy": policy,
                "vmotter_keep_log_ttl": manifest.get("keep_log_ttl", False),
            })]
        playbook = [
            "ansible-playbook", "-i", str(inventory_path), "-e", f"@{variables}", *extra,
            str(directory / "configure.yml"),
        ]
        if "logs" not in manifest or not manifest.get("logs_only"):
            return subprocess.call(playbook)

        verified = subprocess.call([*playbook, "--tags", "log_policy_preflight"])
        if verified:
            return verified

        snapshot = root / "collector-configs"
        snapshot.mkdir(mode=0o700)
        playbook.extend(["-e", json.dumps({"vmotter_log_policy_snapshot_dir": str(snapshot)})])
        saved = subprocess.call([*playbook, "--tags", "log_policy_snapshot"])
        if saved:
            return saved

        applied = subprocess.call([*playbook, "--tags", "log_policy"])
        if applied:
            restored = subprocess.call([*playbook, "--tags", "log_policy_restore"])
            if restored:
                print("Failed to restore the previous Collector configuration.", file=sys.stderr)
        return applied


if __name__ == "__main__":
    sys.exit(main())
