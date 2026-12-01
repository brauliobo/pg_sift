#!/usr/bin/env bash
# tap: pooled
# The two copies of a key reach different parallel scans and are compared by the leader.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP unique column indexes require Format 2'; exit 0; fi

plan 6
node_init ub 0 "max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0"
node_start ub || bail "start failed"
sql ub "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE t (id int, pad text) WITH (parallel_workers = 2)" \
	"INSERT INTO t SELECT g, md5(g::text) FROM generate_series(1, 40000) g" "ANALYZE t" \
	"CREATE FUNCTION build_key(n int) RETURNS int LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS \$\$
	BEGIN
		IF n IN (1, 40000) THEN
			PERFORM pg_advisory_lock(n);
			PERFORM pg_advisory_unlock(n);
			RETURN 0;
		END IF;
		RETURN n;
	END \$\$" >/dev/null || bail "setup failed"

build=$(sql ub "SET sift.test_col_workers = 0" "CREATE UNIQUE INDEX CONCURRENTLY t_good ON t USING sift_col (id)" \
	"SELECT current_setting('sift.test_col_workers')::int > 0 AND indisvalid FROM pg_index WHERE indexrelid = 't_good'::regclass") || bail "concurrent build failed"
check "a concurrent UNIQUE build uses workers and publishes a valid index" test "$build" = t
check "the index holds every row" test "$(sql ub "SELECT sum(rows) FROM sift.parts('t_good') WHERE kind = 'immutable'")" = 40000

sess_open ub gate
sess_say gate "SELECT pg_advisory_lock(1), pg_advisory_lock(40000); SELECT 'held';"
wait_for "grep -qx held $(dir ub)/gate.out" 30 || bail "gates not held"
sess_open ub build
sess_say build "\set VERBOSITY verbose"
sess_say build "CREATE UNIQUE INDEX t_bad ON t USING sift_col (build_key(id)); SELECT 'finished';"
blocked() {
	sql ub "SELECT count(DISTINCT pid) FROM pg_locks WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
		AND locktype = 'advisory' AND NOT granted AND classid = 0 AND objid IN (1, 40000)"
}
wait_for '[[ $(blocked) == 2 ]]' 30
check "different participants scan the two rows of the duplicate key" test "$(blocked)" = 2
sess_say gate "SELECT pg_advisory_unlock_all();"
sess_close gate
wait_for "grep -qx finished $(dir ub)/build.out" 30 || bail "build did not finish"
sess_close build
check "the final merge raises unique_violation" grep -q '23505' "$(dir ub)/build.out"
check "the rejected build leaves no index" test "$(sql ub "SELECT to_regclass('t_bad') IS NULL")" = t
check "the valid index still rejects duplicated inserts" test "$(sql ub "INSERT INTO t VALUES (1)" 2>&1 | grep -c 'duplicate key')" = 1
finish
