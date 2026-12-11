#!/usr/bin/env bash
# The first write of a sift_table after a start may run in parallel mode (CREATE TABLE AS, REFRESH MATERIALIZED VIEW): the orphan counts are mapped when the file of the
# table is made, before the plan enters parallel mode (table/f2/vm/orphan_count.c), so the write finds them.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init vc 1 "shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
autovacuum = off
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vc || bail "start failed"
par=("SET parallel_setup_cost = 0" "SET parallel_tuple_cost = 0" "SET min_parallel_table_scan_size = 0" "SET max_parallel_workers_per_gather = 2")
sql vc "CREATE EXTENSION pg_sift" "CREATE TABLE src AS SELECT g AS id, g AS v FROM generate_series(1, 200000) g" "ANALYZE src" >/dev/null || bail setup
out=$(sql vc "${par[@]}" "EXPLAIN (COSTS OFF) CREATE TABLE dst USING sift_table AS SELECT * FROM src WHERE v % 2 = 0" \
	"CREATE TABLE dst USING sift_table AS SELECT * FROM src WHERE v % 2 = 0" "SELECT count(*) FROM dst" 2>&1)
check "the plan is parallel" grep -q Gather <<<"$out"
check "a parallel CREATE TABLE AS into sift_table as the first write succeeds" grep -qx 100000 <<<"$out"

node_stop vc
node_start vc || bail "restart failed"
sql vc "CREATE MATERIALIZED VIEW mv USING sift_table AS SELECT * FROM src WITH NO DATA" >/dev/null || bail "matview failed"
out=$(sql vc "${par[@]}" "REFRESH MATERIALIZED VIEW mv" "SELECT count(*) FROM mv" 2>&1)
check "a parallel REFRESH MATERIALIZED VIEW as the first write succeeds" grep -qx 200000 <<<"$out"
sql vc "DELETE FROM dst WHERE id <= 1000" "VACUUM dst" >/dev/null
check "the table written in parallel mode takes DML and VACUUM" test "$(sql vc "SELECT count(*) FROM dst")" = 99500
finish
