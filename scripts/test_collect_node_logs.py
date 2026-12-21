import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("node_logs", Path(__file__).with_name("collect-node-logs.py"))
logs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(logs)


class SerialLogs(unittest.TestCase):
    def test_opaque_codes_and_restart_rotation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            console = root / "console.log"
            database = root / "state.sqlite3"
            console.touch()

            def scan(generation):
                with sqlite3.connect(database) as db, logs.open_console(root, console) as file:
                    db.executescript(logs.SCHEMA)
                    logs.spool(db, file, "node", "vm", generation, 1000, 100)
                    return db.execute("SELECT id,code FROM pending ORDER BY rowid").fetchall()

            self.assertEqual(scan(1), [])
            console.write_bytes(b"token=synthetic-credential\nKernel panic: private contents\npartial")
            first = scan(1)
            self.assertEqual([code for _, code in first], ["suppressed", "kernel_panic"])
            self.assertEqual(scan(1), first)
            with console.open("ab") as file:
                file.write(b" password secret\n")
            self.assertEqual(len(scan(1)), 3)
            os.replace(console, root / "retired.log")
            console.write_bytes(b"Booting Linux\n")
            self.assertEqual(scan(1)[-1][1], "boot")
            console.write_bytes(b"failed to start a service with a private name\n")
            last = scan(1)
            self.assertEqual(last[-1][1], "service_failure")
            self.assertEqual(len({ident for ident, _ in last}), 5)
            self.assertNotIn("secret", json.dumps(last))
            self.assertNotIn(b"synthetic-credential", database.read_bytes())
            self.assertEqual(len(scan(2)), 5)
            with console.open("ab") as file:
                file.write(b"Booting Linux again\n")
            self.assertEqual(scan(2)[-1][1], "boot")
            self.assertEqual(len(scan(2)), 6)

    def test_raw_allowlist_drops_token_and_private_key_block(self):
        cases = [
            (b"Booting Linux 6.1\n", "Booting Linux 6.1"),
            (b"password=example-credential\n", None),
            (b"-----BEGIN " + b"PRIVATE KEY-----\n", None),
            (b"masked line inside key block\n", None),
            (b"-----END " + b"PRIVATE KEY-----\n", None),
            (b"generic: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n", None),
            (b"filesystem mounted\n", "filesystem mounted"),
        ]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            console = root / "console.log"
            console.touch()
            with sqlite3.connect(":memory:") as db, logs.open_console(root, console) as source:
                db.executescript(logs.SCHEMA)
                logs.spool(db, source, "node", "vm", 1, 1000, 100, raw=True)
                console.write_bytes(b"".join(line for line, _ in cases))
                logs.spool(db, source, "node", "vm", 1, 1000, 100, raw=True)
                self.assertEqual([row[0] for row in db.execute("SELECT text FROM pending ORDER BY rowid")],
                                 [expected for _, expected in cases])

    def test_full_serial_queue_evicts_oldest_records_in_arrival_order(self):
        with contextlib.closing(sqlite3.connect(":memory:")) as db, patch.object(logs, "MAX_PENDING", 2):
            db.executescript(logs.SCHEMA)
            db.executemany("INSERT INTO pending VALUES(?,?,?,?,?,?)", [
                ("first", "vm", 1, 500, "kernel_panic", "screened text"),
                ("second", "vm", 1, 500, "other", None),
                ("third", "vm", 1, 600, "other", None),
            ])
            warning = io.StringIO()
            with contextlib.redirect_stderr(warning), db:
                logs.trim_serial_overflow(db)
            self.assertEqual(db.execute("SELECT id FROM pending ORDER BY rowid").fetchall(),
                             [("second",), ("third",)])
            self.assertIn("evicted 1 records with timestamps 500 through 500 ms", warning.getvalue())
            self.assertNotIn("screened text", warning.getvalue())

    def test_edge_records_require_active_endpoint_and_a_closed_minute(self):
        import uuid
        balancer = str(uuid.uuid4())
        line = {"MESSAGE": f"service.example.test 10 20 503 {balancer}",
                "__REALTIME_TIMESTAMP": "180005000", "__CURSOR": "stable-cursor"}
        target = {balancer: {"from_minute_ms": 120000, "endpoints": ["service.example.test"]}}
        self.assertEqual(logs.traffic_record(line, target, 240000),
                         ((balancer, "service.example.test", 180000), 10, 20, 1, "stable-cursor"))
        self.assertIs(logs.traffic_record(line, target, 195000), False)
        self.assertIsNone(logs.traffic_record(line, {}, 240000))
        self.assertIsNone(logs.traffic_record({**line, "MESSAGE": f"other.test 10 20 503 {balancer}"}, target, 240000))

    def test_links_and_traversal_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            actual = root / "file"
            actual.touch()
            (root / "console.log").symlink_to(actual)
            with self.assertRaises(OSError), logs.open_console(root, root / "console.log"):
                self.fail("opened a symlink")
            with self.assertRaises(ValueError), logs.open_console(root, root / ".." / "console.log"):
                self.fail("accepted a traversal")


if __name__ == "__main__":
    unittest.main()
