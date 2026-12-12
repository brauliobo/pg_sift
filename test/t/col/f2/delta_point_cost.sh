#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

done_testing
node_init cost 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start cost || bail "start failed"
sql cost <<'SQL' >/dev/null || bail "build events"
CREATE EXTENSION pg_sift;
CREATE TABLE events (id bigint PRIMARY KEY, v int, payload text);
INSERT INTO events SELECT i, 0, 'a' FROM generate_series(1, 8192) i ORDER BY i * 4051 % 8192;
CREATE INDEX events_col ON events USING sift_col (id, v, payload)
 WITH (key_order = 'id', track_changes = 'id');
ANALYZE events;
CREATE TABLE original_slots AS SELECT ctid AS addr FROM events WHERE id <= 2048;
SQL

read_sql="SELECT sum(v) FROM events WHERE id = 8192"
force="SET enable_seqscan = off; SET sift.agg_force = on"
check "point read uses the column index" grep -F events_col <<<"$(sql cost "$force" "EXPLAIN (COSTS OFF) $read_sql")"

point_cost() {
	sql cost <<SQL
SELECT idx_blks_read + idx_blks_hit AS before FROM pg_statio_user_indexes WHERE indexrelname = 'events_col' \gset
BEGIN;
$1
ROLLBACK;
SELECT pg_stat_force_next_flush() AS flushed \gset
SELECT idx_blks_read + idx_blks_hit - :before FROM pg_statio_user_indexes WHERE indexrelname = 'events_col';
SQL
}

write_sql="UPDATE events SET v = v + 1 WHERE id = 8192;"
probe_read="$force; $read_sql \gset"
change="UPDATE events SET payload = repeat(md5(id::text), 32)"
sql cost "$change WHERE id <= 64" || bail "first updates"
small_write=$(point_cost "$write_sql") || bail "first write"
small_read=$(point_cost "$probe_read") || bail "first read"
sql cost "$change WHERE id BETWEEN 65 AND 2048" || bail "more updates"
large_write=$(point_cost "$write_sql") || bail "second write"
large_read=$(point_cost "$probe_read") || bail "second read"

bounded() {
	echo "# $1 index blocks after 64 and 2048 unrelated changes: $2 $3"
	check "$1 touches the column index" test "$2" -gt 0
	check "$1 uses at most twice the blocks with 32 times more unrelated changes" test "$3" -le "$((2 * $2))"
}
bounded UPDATE "$small_write" "$large_write"
bounded SELECT "$small_read" "$large_read"

point="SELECT sum(v), sum(length(payload)) FROM events WHERE id = 32"
heap="SET sift.enable_agg = off; SET sift.enable_scan = off"
parity() {
	local expected actual
	expected=$(sql cost "$heap" "$point") || return
	actual=$(sql cost "$force" "$point") || return
	[[ $expected == "$actual" && $actual == "$1|1024" ]]
}
check "an earlier patch matches the heap" parity 0
sess_open cost old
sess_say old "$force; BEGIN ISOLATION LEVEL REPEATABLE READ; $point;"
wait_for "grep -qx '0|1024' $(dir cost)/old.out" 30 || bail "old snapshot"
sess_open cost writer
move="UPDATE events SET v = v + 1 WHERE id = 32"
sess_say writer "$force; BEGIN; $move; $point; SAVEPOINT undo; $move; $point;"
wait_for "grep -qx '2|1024' $(dir cost)/writer.out" 30 || bail "writer flush"
check "uncommitted moves stay invisible" parity 0
sess_say writer "ROLLBACK TO undo; $point; COMMIT;"
sess_close writer
check "command order and savepoint rollback" diff -u <(printf '%s\n' '1|1024' '2|1024' '1|1024') "$(dir cost)/writer.out"
sql cost "$move" || bail "move again"
check "a repeated move keeps the earlier value patch" parity 2
sess_say old "$point; COMMIT;"
sess_close old
check "the old snapshot still reads the original tuple" diff -u <(printf '%s\n' '0|1024' '0|1024') "$(dir cost)/old.out"
check "the shared cache is optional" test "$(sql cost "$force" "SET sift.enable_shared_cache = off" "SET work_mem = '64kB'" "$point")" = '2|1024'
sql cost "CHECKPOINT" "SET synchronous_commit = on" "$move" >/dev/null || bail "commit before crash"
crash cost
node_start cost || bail "restart after crash"
check "WAL replay restores the moved tuple and its patches" parity 3
sql cost "$move" || bail "move after recovery"
check "the recovered chain accepts another move" parity 4
sql cost "VACUUM events" "INSERT INTO events SELECT i, i, 'b' FROM generate_series(8193, 10240) i" || bail "reuse freed slots"
reused=$(sql cost "SELECT min(id) FROM events WHERE id > 8192 AND ctid IN (SELECT addr FROM original_slots)") || bail "find reused slot"
check "a new row occupies a former address" test -n "$reused"
sql cost "UPDATE events SET v = v + 1 WHERE id = $reused" || bail "update reused address"
check "the new owner receives the update" test "$(sql cost "$force" "SELECT sum(v) FROM events WHERE id = $reused")" = "$((reused + 1))"
check "the earlier owner retains its patches" parity 4
finish
