#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init cost 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start cost || bail "start failed"
sql cost <<'SQL' >/dev/null || bail "build events"
CREATE EXTENSION pg_sift;
CREATE TABLE events (id bigint PRIMARY KEY, v int, payload text);
INSERT INTO events SELECT i, 0, 'a' FROM generate_series(1, 8192) i;
CREATE INDEX events_col ON events USING sift_col (id, v, payload)
 WITH (key_order = 'id', track_changes = 'id');
ANALYZE events;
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
finish
