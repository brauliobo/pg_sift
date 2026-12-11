#!/usr/bin/env bash
# tap: pooled
# Two running queries on a host with at least 16 CPUs leave maintenance at full speed even when max_parallel_workers is two.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 2
node_init pc 2 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
max_parallel_workers = 2"
node_start pc || bail "start failed"
sql pc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "SELECT sift._test_pacer_reset()" "CREATE TABLE t (id int) USING sift_table" \
	"INSERT INTO t SELECT g FROM generate_series(1, 1000) g" >/dev/null || bail "setup failed"
sql pc "SELECT sift._test_maint_enqueue('t'::regclass::oid, 3)" >/dev/null
wait_for "[[ \$(sql pc 'SELECT count(*) FROM sift_internal.maint_queue()') == 0 ]]" 30 ||
	bail "the worker that samples the pacer did not run: $(sql pc 'SELECT job, phase, last_skip, last_sqlstate FROM sift_internal.maint_queue()')"

for i in $(seq 2); do sql pc "SELECT pg_sleep(6)" >/dev/null & done
wait_for "[[ \$(sql pc \"SELECT count(*) FROM pg_stat_activity WHERE query = 'SELECT pg_sleep(6)' AND state = 'active'\") == 2 ]]" 10 || bail "the two queries did not start"
modes=$(for _ in $(seq 8); do sql pc "SELECT pacer_mode FROM sift_internal.maint_pacer()"; sleep 0.3; done | sort -u | paste -sd' ' -)
wait
out=$modes
scales 8 "two running queries leave maintenance at full speed ($modes)" eval '[[ $modes == full ]]'
check "the pacer is full again once they end" wait_for "[[ \$(sql pc 'SELECT pacer_mode FROM sift_internal.maint_pacer()') == full ]]" 10
finish
