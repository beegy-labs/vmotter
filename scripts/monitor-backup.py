#!/usr/bin/env python3
"""Run native ClickHouse backups or restore VMOtter tables into a rehearsal database."""

import argparse
from datetime import datetime, timezone
import fcntl
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from uuid import uuid4


TABLES = (
    "observation_metrics_v1",
    "observation_journal_v1",
    "observation_journal_checkpoint_v1",
    "observation_traffic_fragments_v1",
)
IDENTIFIER = re.compile(r"[a-zA-Z_][a-zA-Z_0-9]*\Z")
BACKUP_NAME = re.compile(r"(full|incremental)-[0-9]{8}T[0-9]{6}Z-[a-f0-9]{12}\Z")


def identifier(value):
    if not IDENTIFIER.fullmatch(value):
        raise ValueError("invalid ClickHouse identifier")
    return value


def backup_name(value):
    if not BACKUP_NAME.fullmatch(value):
        raise ValueError("invalid backup name")
    return value


def run_query(config, sql):
    result = subprocess.run(
        ["clickhouse-client", "--config-file", config["client_config"]],
        input=sql, text=True, stdout=subprocess.PIPE, check=True, timeout=55 * 60,
    )
    return result.stdout


def destination(disk, name):
    return f"Disk('{identifier(disk)}', '{backup_name(name)}')"


def read_state(directory, engine):
    path = directory / f"{engine}.json"
    return json.loads(path.read_text()) if path.exists() else {}


def write_state(directory, engine, state):
    try:
        with tempfile.NamedTemporaryFile(dir=directory, mode="w", delete=False) as temporary:
            path = Path(temporary.name)
            json.dump(state, temporary)
            temporary.flush()
        path.replace(directory / f"{engine}.json")
    finally:
        if "path" in locals():
            path.unlink(missing_ok=True)


def take_backup(config, state, now):
    day = now.strftime("%Y%m%d")
    full = state.get("full")
    base = full if full and full.startswith(f"full-{day}T") else None
    kind = "incremental" if base else "full"
    name = f"{kind}-{now:%Y%m%dT%H%M%SZ}-{uuid4().hex[:12]}"
    database = identifier(config["database"])
    disk = config["disk"]
    tables = ", ".join(f"TABLE {database}.{table}" for table in TABLES)
    sql = f"BACKUP {tables} TO {destination(disk, name)}"
    if base:
        sql += f" SETTINGS base_backup = {destination(disk, base)}"
    response = run_query(config, sql + " FORMAT TabSeparated")
    if response.rstrip().split("\t")[-1] != "BACKUP_CREATED":
        raise ValueError("ClickHouse did not confirm backup completion")
    return {"last_backup": name, "full": base or name, "last_completed_at": datetime.now(timezone.utc).isoformat(),
            "capture_started_at": now.isoformat(), "status": "ok"}


def restore(config, name, target):
    target = identifier(target)
    source = identifier(config["database"])
    if not target.startswith("vmotter_restore_") or target == source:
        raise ValueError("use a fresh vmotter_restore_ database in the rehearsal cluster")
    backup = destination(config["disk"], name)
    # DB creation fails if a previous restore used this database. Never merge
    # data or remove a database after a failed restore.
    run_query(config, f"CREATE DATABASE {target}")
    tables = ", ".join(f"TABLE {source}.{table} AS {target}.{table}" for table in TABLES)
    result = run_query(config, f"RESTORE {tables} FROM {backup} FORMAT TabSeparated")
    if result.rstrip().split("\t")[-1] != "RESTORED":
        raise ValueError("ClickHouse did not confirm restore completion")
    print(result.strip())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("backup", "status", "restore", "postgres-backup"))
    parser.add_argument("--config", type=Path)
    parser.add_argument("--backup")
    parser.add_argument("--target")
    options = parser.parse_args()
    if options.operation == "postgres-backup":
        directory = Path("/var/lib/vmotter/postgres-backup")
        started = datetime.now(timezone.utc).isoformat()
        try:
            subprocess.run(
                ["/usr/bin/pgbackrest", "--stanza=vmotter", "--type=full", "backup"],
                check=True,
            )
        except (OSError, subprocess.SubprocessError):
            previous = read_state(directory, "postgres")
            write_state(directory, "postgres", {**previous, "status": "failed", "failed_at": started})
            raise
        write_state(directory, "postgres", {
            "status": "ok", "capture_started_at": started,
            "last_completed_at": datetime.now(timezone.utc).isoformat(),
        })
        return
    if options.config is None:
        parser.error("ClickHouse operations require --config")
    config = json.loads(options.config.read_text())
    if options.operation == "restore":
        if not options.backup or not options.target:
            parser.error("restore requires --backup and --target")
        restore(config, options.backup, options.target)
        return
    directory = Path(config["state_directory"])
    if options.operation == "status":
        print(json.dumps(read_state(directory, "clickhouse")))
        return
    with (directory / "clickhouse.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = read_state(directory, "clickhouse")
        now = datetime.now(timezone.utc)
        try:
            updated = take_backup(config, state, now)
        except (OSError, subprocess.SubprocessError, ValueError):
            write_state(directory, "clickhouse", {**state, "status": "failed", "failed_at": now.isoformat()})
            raise
        write_state(directory, "clickhouse", updated)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        sys.exit(f"Monitor backup operation failed ({type(error).__name__})")
