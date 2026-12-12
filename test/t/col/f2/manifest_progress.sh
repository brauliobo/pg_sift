#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init progress 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 0
log_error_verbosity = verbose"
node_start progress || bail "start failed"
d=$(dir progress)
writers=6
steps=500
parts=$((writers * steps))
sql progress <<SQL >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE events (id bigint PRIMARY KEY, day date NOT NULL, v int NOT NULL);
CREATE INDEX events_col ON events USING sift_col (day, id, v)
 WITH (key_order = 'id', track_changes = 'id') WHERE v > 0;
SELECT sift._test_f2_split_many('events_col', 1, NULL, $parts - 1, 4);
INSERT INTO events SELECT i, date '2025-01-01' + i, i % 2 FROM generate_series(1, 4 * $parts) i;
SELECT sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col');
ANALYZE events;
CREATE SEQUENCE reads;
CREATE TABLE samples (event text, completed boolean);
SQL
query="SELECT count(*) FROM events WHERE v > 0 AND day = date '2025-01-03'"
check "readers use the column index" grep -F events_col <<<"$(sql progress 'SET enable_seqscan = off' 'SET sift.agg_force = on' "EXPLAIN (COSTS OFF) $query")"
tap_tx_hold progress horizon "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT pg_current_snapshot()"
cat >"$d/writer.sql" <<SQL
UPDATE events SET v = 1 WHERE id = 4 * (:client_id + :i * $writers) + 2;
\if :i % 10 = 0
INSERT INTO samples SELECT wait_event, is_called FROM pg_stat_activity, reads WHERE application_name = 'reader' AND state = 'active';
\endif
\set i :i + 1
SQL
echo "$query; SELECT nextval('reads');" >"$d/reader.sql"
clients() {
	local role=$1
	PGAPPNAME=$role pgbench -n -h "$(node_sock progress)" -p "$(port progress)" -U postgres -c "$2" -j 2 -t "$3" -D i=0 \
		-f "$d/$role.sql" postgres >"$d/$role.out" 2>&1
}
PGOPTIONS="-c sift.test_limits=l0_slab_flush_rows=1" clients writer "$writers" "$steps" &
writer=$!
wait_for '[[ $(sql progress "SELECT v FROM events WHERE id = 2") == 1 ]]' 30 || bail "writers did not start"
PGOPTIONS="-c enable_seqscan=off -c sift.agg_force=on" clients reader 2 12 &
reader=$!
for role in reader writer; do
	pid=$reader
	[[ $role == reader ]] || pid=$writer
	wait "$pid" || bail "$(cat "$d/$role.out")"
	check "$role transactions complete without failures" grep -q 'number of failed transactions: 0 ' "$d/$role.out"
done
tap_tx_release horizon
check "readers overlapped the updates" test "$(sql progress 'SELECT count(*) FROM samples')" -gt 0
check "readers finish while updates continue" test "$(sql progress "SELECT bool_or(completed) FROM samples")" = t
check "no reader sleeps between manifest attempts" test "$(sql progress "SELECT count(*) FROM samples WHERE event = 'SiftMaintenanceNap'")" = 0
check "no serialization failures" test "$(grep -c '40001:' "$d/postgres.log")" = 0
check "all updates visible through the column index" test "$(sql progress 'SET enable_seqscan = off' 'SET sift.agg_force = on' 'SELECT count(*) FROM events WHERE v > 0')" = "$((3 * parts))"
finish
