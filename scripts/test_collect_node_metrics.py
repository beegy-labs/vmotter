import importlib.util
import io
import json
import tempfile
from pathlib import Path
import unittest
from unittest.mock import Mock
from uuid import UUID

spec = importlib.util.spec_from_file_location(
    "collect_node_metrics", Path(__file__).with_name("collect-node-metrics.py")
)
collector = importlib.util.module_from_spec(spec)
spec.loader.exec_module(collector)


class CollectionTests(unittest.TestCase):
    def test_only_allowed_domain_uuid_leaves_single_batch_call(self):
        allowed = UUID(int=1)
        disabled = UUID(int=2)
        policy = io.BytesIO(json.dumps({
            "issued_at_ms": 10,
            "valid_until_ms": 30,
            "instances": [
                {"resource_id": str(allowed), "generation": 3, "store_metrics": True},
                {"resource_id": str(disabled), "generation": 4, "store_metrics": False},
            ],
        }).encode())
        expiry, mappings, host_mapping = collector.read_policy(policy, 20)
        self.assertIsNone(host_mapping)
        first, second, other = (Mock(UUIDString=Mock(return_value=str(UUID(int=i)))) for i in (1, 2, 3))
        connection = Mock()
        connection.getAllDomainStats.return_value = [
            (first, {"cpu.time": 2**64 - 1, "net.0.rx.bytes": 2, "net.1.rx.bytes": 3}),
            (second, {"cpu.time": 12}),
            (other, {"cpu.time": 23}),
        ]
        self.assertEqual(collector.collect(connection, 15, 1, mappings, expiry, lambda: 20), [{
            "resource_id": str(allowed),
            "generation": 3,
            "sampled_at_ms": 20,
            "cpu_time_ns": str(2**64 - 1),
            "network_rx_bytes": "5",
        }])
        connection.getAllDomainStats.assert_called_once_with(15, 1)

    def test_host_keeps_guest_cpu_from_being_counted_twice(self):
        with tempfile.TemporaryDirectory() as location:
            proc = Path(location)
            (proc / "stat").write_text("cpu 100 2 10 900 12 1 1 0 20 3\ncpu0 50\ncpu1 50\n")
            (proc / "meminfo").write_text("MemTotal: 1024 kB\nMemAvailable: 512 kB\n")
            interfaces = proc / "net-devices"
            for name, rx, tx, device in [("eno1", 100, 500, True), ("eno2", 25, 40, True), ("br0", 125, 540, False)]:
                interface = interfaces / name
                statistics = interface / "statistics"
                statistics.mkdir(parents=True)
                if device:
                    (interface / "device").mkdir()
                (statistics / "rx_bytes").write_text(str(rx))
                (statistics / "tx_bytes").write_text(str(tx))
            self.assertEqual(collector.host_counters(proc, 100, interfaces), {
                "cpu_time_ns": "1140000000",
                "vcpus": 2,
                "host_memory_total_bytes": "1048576",
                "host_memory_available_bytes": "524288",
                "network_rx_bytes": "125",
                "network_tx_bytes": "540",
            })

    def test_expiry_during_sampling_discards_whole_result(self):
        clock = Mock(side_effect=[20, 30])
        connection = Mock()
        with self.assertRaisesRegex(ValueError, "expired during sample"):
            collector.collect(connection, 15, 1, {UUID(int=1): 3}, 30, clock)
        connection.getAllDomainStats.assert_called_once()


if __name__ == "__main__":
    unittest.main()
