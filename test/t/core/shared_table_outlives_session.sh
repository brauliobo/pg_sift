#!/usr/bin/env bash
# The shared table of parallel admission outlives the session that made it: on a server just started a parallel query creates it, its backend ends and leaves no user, and a parallel query of
# another session attaches the same segment and gives the heap's answer.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
done_testing

node_init shared 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start shared || bail "start failed"
sql shared "CREATE EXTENSION pg_sift_test CASCADE;
	CREATE TABLE items (id int, k1 int, val int);
	INSERT INTO items SELECT i, i % 11, i % 90 FROM generate_series(1, 20000) i;
	CREATE INDEX items_col ON items USING sift_col (id, k1, val);
	ANALYZE items" >/dev/null || bail "setup failed"
node_stop shared
node_start shared || bail "restart failed"

Q='SELECT k1, count(*) AS n, sum(val) AS s FROM items GROUP BY k1'
ROWS="SELECT string_agg(r::text, ' ' ORDER BY k1) FROM ($Q) r"
TABLE="SELECT string_agg(handle || ' ' || users, ',') FROM sift._test_dsm_entries(true) WHERE name = 'sift_shm_admit_1'"
# parallel_session: in a session of its own, the backend, whether workers ran and the rows
parallel_session() {
	sql shared "SET max_parallel_workers_per_gather = 2; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0;
		SET sift.max_server_memory_usage = '64MB'; SET sift.agg_force = on; SET enable_seqscan = off; SET sift.test_agg_par_min_rows = 1; SET sift.test_par_workers = 2;
		DO \$\$ DECLARE j jsonb; BEGIN EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) $Q' INTO j;
			PERFORM set_config('t.ran', (jsonb_path_exists(j, 'lax \$.**.\"Workers Launched\" ? (@ > 0)') AND j::text LIKE '%Sift%')::text, false); END \$\$;
		SELECT pg_backend_pid(), current_setting('t.ran'); $ROWS"
}

check "no session has made the table yet" test "$(sql shared "$TABLE")" = ""
want=$(sql shared "SET sift.enable_agg = off; SET sift.enable_col_scan = off; $ROWS")
first=$(parallel_session)
check "the first session ran workers and has the heap's rows" test "${first#*|}" = "true"$'\n'"$want"
check "the first backend is gone" wait_for '[[ $(sql shared "SELECT count(*) = 0 FROM pg_stat_activity WHERE pid = ${first%%|*}") == t ]]' 10
check "no backend maps the table" wait_for '[[ $(sql shared "SELECT count(*) = 1 FROM sift._test_dsm_entries(true) WHERE name = '\''sift_shm_admit_1'\'' AND users = 0") == t ]]' 10
made=$(sql shared "$TABLE")
second=$(parallel_session)
check "the second session is another backend, ran workers and has the heap's rows" test "$([[ ${second%%|*} != "${first%%|*}" ]] && echo "${second#*|}")" = "true"$'\n'"$want"
check "the second backend has let go of the table" wait_for '[[ $(sql shared "SELECT count(*) = 1 FROM sift._test_dsm_entries(true) WHERE name = '\''sift_shm_admit_1'\'' AND users = 0") == t ]]' 10
same_table() { [[ -n $made && $(sql shared "$TABLE") == "$made" ]]; }
check "it attached the table the first session made" same_table
finish
