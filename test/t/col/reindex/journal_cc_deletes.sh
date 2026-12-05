#!/usr/bin/env bash
# tap: pooled
# REINDEX CONCURRENTLY of a connected parent index of Format 2.0: every version a writer ends while the REINDEX waits for an old snapshot reaches the key journal of the copy as well as
# that of the parent, and once the copy is swapped in the child joins the parent as the heap does. A parent whose name is long enough that PostgreSQL cuts the name of its copy
# (<cut>_ccnew) is no other case: the copy is known as the copy of the parent, so it gets the journal too.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init jd 57 "autovacuum = off
sift.test_create_format1 = off"
node_start jd || bail "start failed"
D=$(dir jd)
JOIN="SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1 ORDER BY 1"
waiting() { sql jd "SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'REINDEX INDEX CONCURRENTLY%' AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()" | grep -qx 1; }
ready_copy() { sql jd "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname LIKE '%\_ccnew' AND i.indisready" | grep -qx 1; }

round() {
	local p=$1 rc fds
	sql jd "DROP TABLE IF EXISTS ev, dim" \
		"CREATE TABLE dim (k int PRIMARY KEY, a int, b int)" \
		"INSERT INTO dim SELECT i, i % 7, i % 3 FROM generate_series(0, 999) i" \
		"CREATE TABLE ev (id int PRIMARY KEY, k int, v int)" \
		"INSERT INTO ev SELECT i, i % 1100, i % 11 FROM generate_series(1, 6000) i" \
		"CREATE INDEX $p ON dim USING sift_col (k, a, b)" \
		"CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)')" \
		"VACUUM (FREEZE, ANALYZE) dim, ev" >/dev/null || bail "setup failed"
	rm -f "$D/s.in" "$D/s.out"
	mkfifo "$D/s.in"
	psql -X -At -q -h "$(node_sock jd)" -p "$(port jd)" -U postgres -d "$(node_db jd)" <"$D/s.in" >"$D/s.out" 2>&1 &
	exec {fds}>"$D/s.in"
	echo "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 'snap', count(*) FROM ev;" >&$fds
	wait_for "grep -q '^snap' '$D/s.out'" 30 || bail "the snapshot holder did not start"
	sql jd "REINDEX INDEX CONCURRENTLY $p" >"$D/reindex.out" 2>&1 &
	local reindex=$!
	wait_for "ready_copy && waiting" 60 || bail "the REINDEX of $p did not wait with its copy ready"
	sql jd "DELETE FROM dim WHERE k % 7 = 0" "DELETE FROM dim WHERE k % 11 = 0" >/dev/null || bail "the writers failed"
	echo "COMMIT;" >&$fds
	wait "$reindex"
	rc=$?
	exec {fds}>&-
	check "$p: the REINDEX ends once the old snapshot does" test $rc == 0
	check "$p: the parent stays in format major 2" test "$(sql jd "SELECT format_major FROM sift.status('$p')")" == 2
	check "$p: the journal of the copy has the versions ended while it waited" test "$(sql jd "SELECT records > 0 FROM sift.col_connection_state('$p')")" == t
	check "$p: the child joins the parent as the heap does" test "$(sql jd "SET sift.agg_force = on" "$JOIN")" == "$(sql jd "SET sift.enable_agg = off" "$JOIN")"
}

sql jd "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
round dim_col
round dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x
finish
