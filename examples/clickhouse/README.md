# Instance usage history

Run `scripts/extract-sql.sh clickhouse/instance_samples.sql | clickhouse-client --multiquery` from the repository root as a ClickHouse administrator. Give the controller account SELECT and INSERT on vmotter.instance_samples.

Add the following top-level settings to the controller JSON.

```json
{
  "instance_history": {
    "endpoint": "https://clickhouse.example.net:8443",
    "netrc": "/etc/vmotter/clickhouse.netrc",
    "instances": ["e53c4415-967b-4b4a-a8ef-ac739f758844"]
  }
}
```

Use the libvirt VM UUID for each pilot instance. Keep the netrc file readable only by the controller account. The worker binary must return sample timestamps. The controller needs curl and a trusted certificate for the HTTPS endpoint. Loopback HTTP is also supported for local testing.

Each selected VM is sampled every 30 seconds. ClickHouse retains raw samples for two days. Retries keep the original timestamp and history queries read deduplicated rows. The controller keeps up to 360 pending samples in memory and reports overflow in its service log. Restarting the controller discards pending samples. The VM API continues to work when ClickHouse cannot be reached.

Open Usage history in the instance or worker detail to see the sample count and the 12 most recent recorded rows in the selected window.

## Load balancer traffic

Run `scripts/extract-sql.sh clickhouse/load_balancer_samples.sql | clickhouse-client --multiquery` and grant the controller account SELECT and INSERT on vmotter.load_balancer_samples. Set `"load_balancers": true` in instance_history. The controller and the ingress Edge agent must support traffic windows. The instances array can be omitted when collecting only load balancer history.

The history shows the most recent 12 fully observed minute buckets in the selected period. Minute buckets without observed traffic and truncated buckets are omitted. Live counters continue to show the latest rolling minute. PostgreSQL keeps unacknowledged and recently acknowledged windows for up to one hour. ClickHouse retains archived buckets for two days.
