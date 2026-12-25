#!/bin/sh
# Runs against a disposable local ClickHouse. Requires curl and Python 3.
set -eu
endpoint=${VMOTTER_TEST_CLICKHOUSE:?set the disposable loopback ClickHouse HTTP endpoint}
case "$endpoint" in http://127.0.0.1:[0-9]*) ;; *) exit 2 ;; esac
case "${endpoint#http://127.0.0.1:}" in *[!0-9]*) exit 2 ;; esac

repo=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
extract() {
    "$repo/scripts/extract-sql.sh" "clickhouse/$1"
}
database="observation_test_$$"
query() {
    curl --silent --show-error --fail-with-body --max-time 10 "$@"
}
query "$endpoint" --data "CREATE DATABASE $database"
trap 'query "$endpoint" --data "DROP DATABASE $database" >/dev/null' EXIT
query "$endpoint/?database=$database" --data-binary "$(extract metrics_v1.sql)"
query "$endpoint/?database=$database" --data 'SYSTEM STOP MERGES observation_metrics_v1'
installation=00000000-0000-4000-8000-000000000001
project=00000000-0000-4000-8000-000000000002
other_project=00000000-0000-4000-8000-000000000003
resource=00000000-0000-4000-8000-000000000004
event=00000000-0000-4000-8000-000000000005
sampled=$(python3 -c 'import time; print(time.time_ns() // 1_000_000 - 1000)')
next=$((sampled + 5000))
insert() {
    query "$endpoint/?database=$database" --data "INSERT INTO observation_metrics_v1
        (installation_id,project_id,resource_id,generation,kind,source_id,event_id,sampled_at_ms,received_at_ms,cpu_time_ns)
        VALUES ('$installation','$1','$resource',1,'instance_metrics','synthetic-node','$event',$2,$3,$4)"
}
insert "$project" "$sampled" "$sampled" 18446744073709551615
insert "$project" "$sampled" "$((sampled + 1))" 18446744073709551615
insert "$other_project" "$sampled" "$sampled" 1
insert "$project" "$next" "$next" 2
read_range() {
    query "$endpoint/?database=$database&param_installation_id=$installation&param_project_id=$project&param_resource_id=$resource&param_generations=%5B1%5D&param_kind=instance_metrics&param_from_ms=$sampled&param_to_ms=$next"     --data-binary "$(extract metrics_range_v1.sql)"
}
result=$(read_range)
printf '%s\n' "$result" | python3 -c '
import json, sys
rows = [json.loads(line) for line in sys.stdin]
assert len(rows) == 1, rows
assert rows[0]["cpu_time_ns"] == "18446744073709551615"
assert rows[0]["network_rx_bytes"] is None
assert rows[0]["sampled_at_ms"] == rows[0]["first_received_at_ms"]
'

insert "$project" "$sampled" "$sampled" 42
result=$(read_range)
test -z "$result"
query "$endpoint/?database=$database" --data 'SYSTEM START MERGES observation_metrics_v1'
query "$endpoint/?database=$database" --data 'OPTIMIZE TABLE observation_metrics_v1 FINAL'
result=$(read_range)
test -z "$result"
query "$endpoint/?database=$database" --data "TRUNCATE TABLE observation_metrics_v1"
insert "$project" "$sampled" "$sampled" 42
event=00000000-0000-4000-8000-000000000006
insert "$project" "$sampled" "$sampled" 42
result=$(read_range)
test -z "$result"

if [ "${1:-}" = "--rust" ]; then
    reader="observation_reader_$$"
    writer="observation_writer_$$"
    password_file=$(mktemp)
    cleanup() {
        query "$endpoint" --data "DROP USER IF EXISTS $reader, $writer" >/dev/null
        query "$endpoint" --data "DROP DATABASE $database" >/dev/null
        rm -f -- "$password_file"
    }
    trap cleanup EXIT
    query "$endpoint" --data "CREATE USER $reader IDENTIFIED WITH no_password HOST LOCAL"
    query "$endpoint" --data "CREATE USER $writer IDENTIFIED WITH no_password HOST LOCAL"
    query "$endpoint" --data "GRANT SELECT ON $database.observation_metrics_v1 TO $reader"
    query "$endpoint" --data "GRANT INSERT ON $database.observation_metrics_v1 TO $writer"
    extract journal_v1.sql | awk '{ sub(/, '\''installation_metric'\''/, ""); print } /;$/ { exit }' |
        query "$endpoint/?database=$database" --data-binary @-
    while IFS= read -r statement; do
        query "$endpoint/?database=$database" --data "$statement"
    done <<SQL
$(extract journal_installation_metrics.sql | tr '\n' ' ' | tr ';' '\n' | sed '/^[[:space:]]*$/d')
SQL
    query "$endpoint" --data "GRANT SELECT ON $database.observation_journal_v1 TO $reader"
    query "$endpoint" --data "GRANT INSERT ON $database.observation_journal_v1 TO $writer"
    VMOTTER_TEST_CLICKHOUSE_DB="$database" \
    VMOTTER_TEST_CLICKHOUSE_READER="$reader" \
    VMOTTER_TEST_CLICKHOUSE_WRITER="$writer" \
    VMOTTER_TEST_CLICKHOUSE_PASSWORD_FILE="$password_file" \
        cargo test --locked -p vmotter-monitor --test storage -- --ignored
fi
