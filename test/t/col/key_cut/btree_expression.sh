#!/usr/bin/env bash
# A build by workers that reads the heap through a btree computes the expressions of the index in every range of the keys, also in the ranges after the first one.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init be 24 "sift.test_create_format1 = on
sift.col_build_source = auto
autovacuum = off
max_worker_processes = 16
max_parallel_workers = 8"
node_start be || bail "start failed"
sql be "CREATE EXTENSION pg_sift" \
	"CREATE TABLE orders (id int, created_at int, note text) WITH (autovacuum_enabled = off)" \
	"INSERT INTO orders SELECT g, g, 'note ' || g % 50 FROM generate_series(1, 40000) g" \
	"CREATE INDEX orders_created_at ON orders (created_at)" \
	"VACUUM (FREEZE, ANALYZE) orders" >/dev/null || bail "setup failed"
BUILT=$(sql be "SET sift.async_maintenance = off" "SET sift.test_col_segment_kb = 1500" "SET sift.test_col_unit_rows = 1200" "SET maintenance_work_mem = '512MB'" \
	"SET min_parallel_table_scan_size = 0" "SET max_parallel_maintenance_workers = 2" "SET sift.test_col_build_btree = 1" \
	"CREATE INDEX orders_idx ON orders USING sift_col (id, created_at, upper(note)) WITH (key_cut = 'created_at')" \
	"SELECT current_setting('sift.test_col_pick_reads')::int > 0 AND current_setting('sift.test_col_spill_bytes')::int = 0, current_setting('sift.test_col_workers')::int > 0" 2>&1 | tail -1)
check "the build ends and reads through the btree, by workers" test "$BUILT" = "t|t"
check "the server did not restart" test "$(sql be "SELECT count(*) FROM orders" 2>&1 | tail -1)" = 40000
check "the index verifies" tap_verified be orders_idx
notes() { sql be "LOAD 'pg_sift'" "SET sift.enable_agg = $1" "SET enable_seqscan = $2" "SELECT string_agg(x::text, ',') FROM (SELECT upper(note), count(*) FROM orders GROUP BY 1 ORDER BY 1) x" 2>&1 | tail -1; }
check "the computed column holds the values of the table" test "$(notes on off)" = "$(notes off on)"
[[ $BUILT == "t|t" ]] || printf '# %s\n' "$BUILT"
finish
