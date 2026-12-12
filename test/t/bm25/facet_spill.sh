#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init facets 2 "sift.async_maintenance = off
sift.format_version = '2.1'
max_parallel_maintenance_workers = 0"
node_start facets || bail "start failed"
sql facets "CREATE EXTENSION pg_sift" \
	"CREATE TABLE docs AS SELECT 'common'::text body, lpad((i % 2048)::text, 4, '0') tag FROM generate_series(1,4096) i" \
	"CREATE INDEX body_idx ON docs USING sift (body)" \
	"CREATE INDEX tag_idx ON docs USING sift (tag) WITH (analyzer = keyword)" \
	"CREATE INDEX tags ON docs USING sift_col (tag)" \
	"VACUUM FREEZE ANALYZE docs" >/dev/null || bail "setup failed"

gate=7910
key=$((gate + $(phase SIFT_TEST_PHASE_FACET_SPILL)))
query="SELECT count(*), sum(count) FROM sift.facets('body_idx','tag_idx','common',NULL,true)"
sess_open facets guard
sess_open facets reader
sess_say guard "SELECT pg_advisory_lock($key); \\echo locked"
wait_for "grep -qx locked $(dir facets)/guard.out" 30 || bail "lock failed"
sess_say reader "\\set VERBOSITY sqlstate"
sess_say reader "SET work_mem = '2MB'; SET sift.test_limits = 'bm25_facet_sort_kb=64'; SET sift.test_phase_gate = $gate;"
sess_say reader "BEGIN; SAVEPOINT before_spill; $query;"
waiter="SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = 0 AND objid = $key AND NOT granted"
wait_for "[[ -n \$(sql facets \"$waiter\") ]]" 30 || bail "facet sort never spilled"
check "spilled facet sort holds a temporary file" test "$(sql facets "SELECT count(*) FROM pg_ls_tmpdir() WHERE name LIKE 'pgsql_tmp' || ($waiter) || '.%'")" -gt 0
sql facets "SELECT pg_cancel_backend(pid) FROM ($waiter) w" >/dev/null || bail "cancel failed"
sess_say reader "ROLLBACK TO before_spill; \\echo rolled_back"
wait_for "grep -qx rolled_back $(dir facets)/reader.out" 30 || bail "rollback failed"
check "cancel interrupts the fold" grep -q 57014 "$(dir facets)/reader.out"
check "rollback releases the spill" test "$(sql facets 'SELECT count(*) FROM pg_ls_tmpdir()')" -eq 0
sess_close guard
sess_say reader "$query; COMMIT;"
sess_close reader
check "the same session can spill and finish" grep -qx '2048|4096' "$(dir facets)/reader.out"
