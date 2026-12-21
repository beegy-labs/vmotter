-- Keep deduplication independent of background merges. Conflicting payloads
-- and competing event IDs at the same timestamp must never contribute to rates.
SELECT
    generation,
    sampled_at_ms,
    min(received_at_ms) AS first_received_at_ms,
    min(source_event_id) AS event_id,
    tupleElement(min(sample), 1) AS cpu_time_ns,
    tupleElement(min(sample), 2) AS vcpus,
    tupleElement(min(sample), 3) AS network_rx_bytes,
    tupleElement(min(sample), 4) AS network_tx_bytes,
    tupleElement(min(sample), 5) AS disk_read_bytes,
    tupleElement(min(sample), 6) AS disk_write_bytes,
    tupleElement(min(sample), 7) AS disk_read_requests,
    tupleElement(min(sample), 8) AS disk_write_requests,
    tupleElement(min(sample), 9) AS host_memory_total_bytes,
    tupleElement(min(sample), 10) AS host_memory_available_bytes,
    tupleElement(min(sample), 11) AS service_errors
FROM
(
    SELECT
        generation, sampled_at_ms, event_id AS source_event_id, received_at_ms,
        tuple(cpu_time_ns, vcpus, network_rx_bytes, network_tx_bytes,
              disk_read_bytes, disk_write_bytes, disk_read_requests, disk_write_requests, host_memory_total_bytes, host_memory_available_bytes, service_errors) AS sample
    FROM observation_metrics_v1
    WHERE installation_id = {installation_id:UUID}
      AND project_id = {project_id:UUID}
      AND kind = {kind:String}
      AND resource_id = {resource_id:UUID}
      AND generation IN {generations:Array(UInt64)}
      AND sampled_at_ms >= {from_ms:UInt64}
      AND sampled_at_ms < {to_ms:UInt64}
)
GROUP BY generation, sampled_at_ms
HAVING uniqExact(source_event_id) = 1 AND uniqExact(sample) = 1
ORDER BY sampled_at_ms, event_id
SETTINGS max_threads = 1,
         max_execution_time = 2,
         max_rows_to_read = 1000000,
         max_result_rows = 86402,
         output_format_json_quote_64bit_integers = 1
FORMAT JSONEachRow
