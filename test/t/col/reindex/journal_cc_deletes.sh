#!/usr/bin/env bash
# tap: pooled
# REINDEX CONCURRENTLY of a connected parent index of Format 2.0: every version a writer ends while the REINDEX waits for an old snapshot reaches the key journal of the copy as well as
# that of the parent, and once the copy is swapped in the child joins the parent as the heap does. A parent whose name is long enough that PostgreSQL cuts the name of its copy
# (<cut>_ccnew) is no other case: the copy is known as the copy of the parent, so it gets the journal too, and it is complete once swapped in. A copy that a cancelled REINDEX left
# behind (ready, not valid) hears the writes as well, and the next REINDEX (its copy is <name>_ccnew1) is no other case either. A parent that a write finds damaged while the
# REINDEX waits leaves service, and its triggers still tell the versions the writers end to the copy.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 19
node_init jd 57 "autovacuum = off
sift.test_create_format1 = off
sift.on_corruption = quarantine"
node_start jd || bail "start failed"
D=$(dir jd)
JOIN="SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1 ORDER BY 1"
waiting() { sql jd "SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'REINDEX INDEX CONCURRENTLY%' AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()" | grep -qx 1; }
ready_copy() { sql jd "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname ~ '_ccnew[0-9]*$' AND i.indisready" | grep -qx "$1"; }

setup() {
	sql jd "DROP TABLE IF EXISTS ev, dim" \
		"CREATE TABLE dim (k int PRIMARY KEY, a int, b int) WITH (fillfactor = 50)" \
		"INSERT INTO dim SELECT i, i % 7, i % 3 FROM generate_series(0, 999) i" \
		"CREATE TABLE ev (id int PRIMARY KEY, k int, v int)" \
		"INSERT INTO ev SELECT i, i % 1100, i % 11 FROM generate_series(1, 6000) i" \
		"CREATE INDEX $1 ON dim USING sift_col (k, a)" \
		"CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)')" \
		"VACUUM (FREEZE, ANALYZE) dim, ev" >/dev/null || bail "setup failed"
}

# holds a snapshot while REINDEX INDEX CONCURRENTLY $1 waits for it with copies ready ($2 of them), runs the writers, then $3: commit or cancel the REINDEX, or damage
# block 0 of the parent and have a write find it before the writers, then commit
reindex_waiting() {
	local p=$1 copies=$2 end=$3 fds reindex
	rm -f "$D/s.in" "$D/s.out"
	mkfifo "$D/s.in"
	psql -X -At -q -h "$(node_sock jd)" -p "$(port jd)" -U postgres -d "$(node_db jd)" <"$D/s.in" >"$D/s.out" 2>&1 &
	exec {fds}>"$D/s.in"
	echo "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 'snap', count(*) FROM ev;" >&$fds
	wait_for "grep -q '^snap' '$D/s.out'" 30 || bail "the snapshot holder did not start"
	sql jd "REINDEX INDEX CONCURRENTLY $p" >"$D/reindex.out" 2>&1 &
	reindex=$!
	wait_for "ready_copy $copies && waiting" 60 || bail "the REINDEX of $p did not wait with its copy ready"
	if [[ $end == quarantine ]]; then
		sql jd "SELECT sift._test_poke('$p', 0, 24, 0, 4)" "UPDATE dim SET b = b WHERE k = 1" >/dev/null 2>&1
		check "$p: a write finds the parent damaged and it leaves service while the REINDEX waits" \
			test "$(sql jd "SELECT count(*) FROM sift.quarantine WHERE index = '$p'::regclass")" == 1
	fi
	sql jd "DELETE FROM dim WHERE k % 7 = 0" "UPDATE dim SET b = b + 1 WHERE k % 11 = 0" "UPDATE dim SET a = a + 1 WHERE k % 13 = 0" \
		"DELETE FROM dim WHERE k % 17 = 0" >/dev/null || bail "the writers failed"
	[[ $end == cancel ]] && sql jd "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE 'REINDEX INDEX CONCURRENTLY%' AND pid <> pg_backend_pid()" >/dev/null
	echo "COMMIT;" >&$fds
	wait "$reindex"
	RC=$?
	exec {fds}>&-
}

swapped() {
	local p=$1
	check "$p: the REINDEX ends once the old snapshot does" test $RC == 0
	check "$p: the parent stays in format major 2" test "$(sql jd "SELECT format_major FROM sift.status('$p')")" == 2
	check "$p: the journal of the copy has the versions ended while it waited, and it is complete" \
		test "$(sql jd "SELECT records > 0, stamp FROM sift.col_connection_state('$p')")" == "t|ok"
	sql jd "UPDATE dim SET b = b + 1 WHERE k % 19 = 0" "UPDATE dim SET a = a + 1 WHERE k % 23 = 0" "DELETE FROM dim WHERE k % 29 = 0" >/dev/null || bail "the writers failed"
	check "$p: the child joins the parent as the heap does" test "$(sql jd "SET sift.agg_force = on" "$JOIN")" == "$(sql jd "SET sift.enable_agg = off" "$JOIN")"
}

sql jd "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
for p in dim_col dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x; do
	setup $p
	reindex_waiting $p 1 commit
	swapped $p
done
setup dim_col
reindex_waiting dim_col 1 cancel
check "a cancelled REINDEX leaves its copy ready and not valid" test "$(sql jd "SELECT indisready, indisvalid FROM pg_index WHERE indexrelid = 'dim_col_ccnew'::regclass")" == "t|f"
reindex_waiting dim_col 2 commit
swapped dim_col
setup dim_col
reindex_waiting dim_col 1 quarantine
check "dim_col: the journal of the copy has the versions the writers ended while the parent was out of service" \
	test "$(sql jd "SELECT records >= 1000 - (SELECT count(*) FROM dim) FROM sift.col_connection_state('dim_col')")" == t
swapped dim_col
finish
