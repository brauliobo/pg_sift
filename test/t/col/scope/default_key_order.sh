#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"
# One granule per member in either mode, with all 16 member ranges retained.
MEMBER_ROWS=$(knob SIFT_SCOPE_ORDER_MEMBER_ROWS 8192 2048)
plan 18

node_init order 55 "sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=$MEMBER_ROWS'"
node_start order || bail "start failed"
sql order <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE links (child_id int, parent_id int, PRIMARY KEY (child_id, parent_id));
INSERT INTO links SELECT i, i % 4 FROM generate_series(0, 15) i;
CREATE TABLE events (child_id int, event_date date, other_id int);
CREATE TABLE entries (child_id int);
CREATE INDEX events_order ON events USING sift_col (other_id, child_id, event_date)
	WITH (scope = 'parent_id: child_id -> links(child_id, parent_id)');
CREATE INDEX entries_order ON entries USING sift_col (child_id)
	WITH (scope = 'parent_id: child_id -> links(child_id, parent_id)');
CREATE FUNCTION order_option(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT option_value FROM pg_class, LATERAL pg_options_to_table(reloptions) WHERE oid = idx AND option_name = 'key_order'
$$;
CREATE FUNCTION zone_dump(regclass, text) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_zone_dump';
SQL

order_is() { test "$(sql order "SELECT order_option('$1')")" = "$2"; }
choice_is() { test "$(sql order "SELECT value FROM sift.index_choices('$1') WHERE choice = 'key_order'")" = "$2"; }
keyed="parts are sorted by the key and partitioned by its ranges"
unkeyed="none: parts are in insert order"
expected="auto: child_id, event_date"

check "empty scoped index chooses the member and date" order_is events_order "$expected"
check "empty scoped index without a date chooses the member" order_is entries_order "auto: child_id"
check "choices reports the empty index as keyed" choice_is events_order "$keyed"

sql order "INSERT INTO events SELECT i % 16, date '2026-01-01' + i / 16, i % 257 FROM generate_series(0, $((16 * MEMBER_ROWS - 1))) i" \
	"REINDEX INDEX events_order" >/dev/null || bail "build failed"
check "ordinary reindex retains the chosen order" order_is events_order "$expected"
check "every granule contains exactly one member" test "$(sql order "
	SELECT count(*) > 1 AND bool_and(split_part(zone, ':', 3) = split_part(zone, ':', 4))
	FROM regexp_split_to_table(zone_dump('events_order', 'child_id'), ' ') zone")" = t
pruned() {
	sql order <<SQL
	SET enable_seqscan = off;
	SET enable_indexscan = off;
	SET sift.enable_agg = off;
	SET max_parallel_workers_per_gather = 0;
	SELECT sift._test_f2_scan_counters(true) IS NOT NULL AS reset \gset
	SELECT count(*) = $MEMBER_ROWS AS correct FROM events WHERE child_id = 3 \gset
	SELECT (sift._test_f2_scan_counters(false))[4] BETWEEN 1 AND (SELECT granules FROM sift.status('events_order')) - 1
		AND :'correct'::boolean;
SQL
}
check "member equality reads only the granules in its key range" test "$(pruned)" = t

sql order "DROP INDEX events_order" \
	"CREATE INDEX CONCURRENTLY events_order ON events USING sift_col (other_id, child_id, event_date) WITH (key_order = 'auto', scope = 'parent_id: child_id -> links(child_id, parent_id)')" >/dev/null || bail "concurrent build failed"
check "concurrent auto build chooses the scope member despite higher NDV in other_id" order_is events_order "$expected"
sql order "REINDEX INDEX CONCURRENTLY events_order" >/dev/null || bail "concurrent reindex failed"
check "concurrent reindex retains the scope order" order_is events_order "$expected"
check "concurrent rebuild retains all rows for the member" test "$(sql order "SELECT sift_helpers.f2_same('SELECT * FROM events WHERE child_id = 3', false)")" = same

sql order "ALTER INDEX events_order SET (key_order = 'off')" "REINDEX INDEX events_order" >/dev/null || bail "off rebuild failed"
check "explicit off survives a rebuild" order_is events_order off
check "choices reports the off index as unkeyed" choice_is events_order "$unkeyed"
sql order "ALTER INDEX events_order SET (key_order = 'other_id')" "REINDEX INDEX CONCURRENTLY events_order" >/dev/null || bail "explicit rebuild failed"
check "explicit column survives a concurrent rebuild" order_is events_order other_id
sql order "ALTER INDEX events_order RESET (key_order)" "REINDEX INDEX CONCURRENTLY events_order" >/dev/null || bail "reset rebuild failed"
check "reset restores the scope default on a concurrent rebuild" order_is events_order "$expected"

sql order "CREATE INDEX entries_off ON entries USING sift_col (child_id) WITH (key_order = 'off', scope = 'parent_id: child_id -> links(child_id, parent_id)')" \
	"CREATE INDEX entries_explicit ON entries USING sift_col (child_id) WITH (key_order = 'child_id DESC', scope = 'parent_id: child_id -> links(child_id, parent_id)')" \
	"SET sift.test_create_format1 = on" \
	"CREATE INDEX entries_f1 ON entries USING sift_col (child_id) WITH (scope = 'parent_id: child_id -> links(child_id, parent_id)')" >/dev/null || bail "override setup failed"
check "explicit off wins at create" order_is entries_off off
check "explicit order wins at create" order_is entries_explicit "child_id DESC"
check "format 1 keeps its empty build default" order_is entries_f1 ""
sql order <<'SQL' >/dev/null || bail "table setup failed"
CREATE TABLE entries_native (LIKE events) USING sift_table;
CREATE TABLE entries_unkeyed (LIKE events) USING sift_table;
SELECT sift.table_set_option('entries_native', 'scope', 'parent_id: child_id -> links(child_id, parent_id)');
SELECT sift.table_set_option('entries_unkeyed', 'scope', 'parent_id: child_id -> links(child_id, parent_id)');
SELECT sift.table_set_option('entries_unkeyed', 'key_order', 'off');
INSERT INTO entries_native SELECT * FROM events;
INSERT INTO entries_unkeyed SELECT * FROM events;
SQL
table_parts() {
	sql order "SELECT count(*) > 0 AND bool_and($2) FROM sift._test_f2_partitions('$1') p,
		LATERAL sift._test_f2_parts('$1', p.part_id, p.key_lo) k"
}
check "native table parts are bounded by the scope member" test "$(table_parts entries_native 'k.key_lo >= 0 AND k.key_hi < 16')" = t
check "explicit off keeps native table parts unkeyed" test "$(table_parts entries_unkeyed 'k.key_lo IS NULL AND k.key_hi IS NULL')" = t
finish
