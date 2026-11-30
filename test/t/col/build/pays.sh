#!/usr/bin/env bash
# tap: pooled
# When a parallel build pays (col/f1/build_par.c, build_pays). Without key_cut the participants' segments are the index and the scan is shared; with key_cut their segments overlap
# and the merge that follows rewrites every row, in slices that each read every input again: that does not pay (1,000,000 rows of 13 columns, 4 workers: 3.8 s against 3.2 s alone),
# so a key_cut index is built by one process (no worker launched), unless the test option sift.test_col_parallel_always asks for the participants (the tests of their merge).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6
# Format 1: the parallel build of col/f1/build_par.c and its choice (build_pays); Format 2 builds in src/col/f2/build
# Scale input and cut 2:1, keeping at least three partitions for the merge workers.
ROWS=$(knob SIFT_BUILD_SLICE_ROWS 240000 120000)
PART_KB=$(knob SIFT_BUILD_SLICE_PART_KB 256 128)
node_init mc 22 "sift.test_create_format1 = on
autovacuum = off
max_worker_processes = 16
max_parallel_workers = 8"
node_start mc || bail "start failed"
# one key of 240,000 distinct values, uniform and not in the order of the heap
sql mc "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE t (id int, ts bigint, v int, pad text) WITH (fillfactor = 20, autovacuum_enabled = off)" \
	"INSERT INTO t SELECT g, hashint8extended(g, 1) & 4294967295, g % 100, repeat('x', 60) FROM generate_series(1, $ROWS) g" \
	"VACUUM (FREEZE, ANALYZE) t" "ALTER TABLE t SET (parallel_workers = 4)" >/dev/null || bail "setup failed"
OPTS="SET max_parallel_maintenance_workers = 4"
SMALL="SET min_parallel_table_scan_size = 0"
PAYS="SET sift.test_col_parallel_always = off"   # the tests of the participants build small tables in parallel whatever it costs
# the workers launched and the slices of the merge of a build with the options in $2 ($1: SET statements)
built() { sql mc "DROP INDEX IF EXISTS t_idx" "$OPTS" "$SMALL" "$PAYS" "SET sift.test_col_segment_kb = 64" "$1" "CREATE INDEX t_idx ON t USING sift_col (ts, v) WITH (key_cut = $2)" "SHOW sift.test_col_workers" "SHOW sift.test_col_merge_slices" | tail -n 2 | tr '\n' ' '; }
check "key_cut, a merge that one process makes (no partitions): the build is made by one" test "$(built "SET sift.test_col_partition_kb = 0" "'ts'")" == "0 0 "
check "no key_cut: the participants build it" test "$(built "SET sift.test_col_partition_kb = 0" "'off'" | cut -d' ' -f1)" -ge 1
check "key_cut, a merge in 3 slices or more: the build is made by one" test "$(built "SET sift.test_col_partition_kb = $PART_KB" "'ts'")" == "0 0 "
check "... with the test option the participants build it and merge it in the slices" test "$(built "SET sift.test_col_partition_kb = $PART_KB; SET sift.test_col_parallel_always = on" "'ts'" | cut -d' ' -f2)" -ge 3
out=$(sql mc "SELECT sift.col_verify('t_idx', true)" 2>&1)
check "the index verifies" test -z "$out"
check "it answers as the heap does" test "$(sql mc "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM t WHERE ts < 1000000000")" == "$(sql mc "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SELECT count(*), sum(v) FROM t WHERE ts < 1000000000")"
finish
