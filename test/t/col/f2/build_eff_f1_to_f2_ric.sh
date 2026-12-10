#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
done_testing
node_init ric 0 "autovacuum = off
sift.async_maintenance = off
deadlock_timeout = '200ms'
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0"
node_start ric || bail "start failed"
D=$(dir ric)
sql ric "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
rows=60000

heap_io() {
	sql ric "SELECT coalesce(heap_blks_hit + heap_blks_read, 0) FROM pg_statio_user_tables WHERE relname = '$1'"
}

gate_waiting() {
	[[ $(sql ric "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND NOT granted") == 1 ]]
}

for mode in plain ctid id; do
	tbl=events_$mode
	idx=${tbl}_idx
	key='PRIMARY KEY'
	opt="WITH (track_changes = '$mode')"
	if [[ $mode == plain ]]; then
		key='NOT NULL'
		opt=
	fi
	sql ric "CREATE TABLE $tbl (id int $key, payload text NOT NULL) WITH (parallel_workers = 2)" \
		"INSERT INTO $tbl SELECT g, md5(g::text) || md5((g * 13)::text) FROM generate_series(1, $rows) g" \
		"VACUUM (FREEZE, ANALYZE) $tbl" "SET sift.test_create_format1 = on" \
		"CREATE INDEX $idx ON $tbl USING sift_col (id, payload) $opt" >/dev/null || bail "$mode setup failed"
	check "$mode starts at Format 1" test "$(sql ric "SELECT major FROM sift.index_format('$idx')")" = 1
	if [[ $mode == plain ]]; then
		sql ric "CREATE INDEX ${tbl}_id ON $tbl (id)" >/dev/null || bail "writer index failed"
		retained=$(sql ric "SET client_min_messages = notice" "SET sift.test_create_format1 = on" \
			"REINDEX INDEX CONCURRENTLY $idx" "SELECT major FROM sift.index_format('$idx')" 2>&1) || bail "Format 1 reindex failed"
		check "REINDEX reports the explicit Format 1 retention" grep -q 'will stay in Format 1' <<<"$retained"
		check "Format 1 is retained with the test setting enabled" test "$(tail -n 1 <<<"$retained")" = 1
	fi
	f1=$(sql ric "SELECT pg_relation_size('$idx')")
	io0=$(heap_io "$tbl")
	sql ric "SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off" \
		"SELECT sum(length(payload)) FROM $tbl" "SELECT pg_stat_force_next_flush()" >/dev/null || bail "$mode heap scan failed"
	io1=$(heap_io "$tbl")

	sess_open ric gate
	sess_say gate "SELECT pg_advisory_lock(x'51F7'::int, 8), pg_advisory_lock(x'51F7'::int, 20); SELECT 'held';"
	wait_for "grep -qx held '$D/gate.out'" 20 || bail "$mode gates failed"
	wal0=$(sql ric "SELECT pg_current_wal_insert_lsn()")
	sess_open ric build
	sess_say build '\set ON_ERROR_STOP on'
	sess_say build "SET application_name = 'build'; SET sift.test_create_format1 = off; SET sift.test_build_gate = on; SET maintenance_work_mem = '48MB'; SET temp_file_limit = 0;"
	sess_say build "REINDEX INDEX CONCURRENTLY $idx;"
	sess_say build "SELECT 'build|' || workers_launched || '|' || ambuild_temp_bytes FROM sift._test_build_stats(); SELECT pg_stat_force_next_flush(); SELECT 'done';"
	wait_for "gate_waiting 8" 20 || bail "$mode build failed: $(tail -12 "$D/build.out")"

	sess_open ric writer
	sess_say writer "BEGIN; SET LOCAL lock_timeout = '2s'; UPDATE $tbl SET payload = 'changed' WHERE id = 1; SELECT 'held';" # timeout-ok: the build is paused before asking for its trigger lock
	wait_for "grep -qx held '$D/writer.out'" 20 || bail "$mode long writer failed"
	sess_say gate "SELECT pg_advisory_unlock(x'51F7'::int, 8);"
	wait_for '[[ $(sess_count ric build "wait_event = '\''virtualxid'\''") == 1 ]]' 20 || bail "$mode build did not wait on the existing writer"
	check "$mode new writer clears the active writer wait" sql ric \
		"SET lock_timeout = '2s'" "UPDATE $tbl SET payload = 'changed' WHERE id = 2" # timeout-ok: waiting on a writer VXID does not block another writer
	if [[ $mode == plain ]]; then
		sess_open ric overlap
		sess_say overlap "BEGIN; UPDATE $tbl SET payload = 'overlap' WHERE id = 4; SELECT 'held';"
		wait_for "grep -qx held '$D/overlap.out'" 20 || bail "overlapping writer failed"
	fi
	sess_say writer "COMMIT;"
	sess_close writer
	rm "$D/writer.out"

	if [[ $mode == plain ]]; then
		wait_for '[[ $(sql ric "SELECT count(*) FROM pg_locks WHERE relation = '\''events_plain'\''::regclass AND mode = '\''ShareRowExclusiveLock'\'' AND NOT granted") == 1 ]]' 20 ||
			bail "the reindex did not hand off to the relation lock queue"
		sess_open ric handoff
		sess_say handoff "SET application_name = 'handoff'; UPDATE $tbl SET payload = 'handoff' WHERE id = 5; SELECT 'done';"
		wait_for '[[ $(sess_count ric handoff "wait_event = '\''relation'\''") == 1 ]]' 20 || bail "the next writer bypassed the trigger lock"
		sess_say overlap "COMMIT;"
		sess_close overlap
	fi

	wait_for "gate_waiting 20" 20 || bail "$mode validation failed: $(tail -12 "$D/build.out")"
	if [[ $mode == plain ]]; then
		check "the queued trigger install completes while the writer stream continues" wait_for "grep -qx done '$D/handoff.out'" 20
		sess_close handoff
	fi

	check "$mode writer clears validation" sql ric \
		"SET lock_timeout = '2s'" "UPDATE $tbl SET payload = 'changed' WHERE id = 3" # timeout-ok: validation holds only a writer-compatible relation lock
	sess_say gate "SELECT pg_advisory_unlock_all();"
	sess_close gate
	wait_for "grep -qx done '$D/build.out'" 20 || bail "$mode swap failed: $(tail -12 "$D/build.out")"
	sess_close build
	IFS='|' read -r _ workers temp < <(grep '^build|' "$D/build.out")
	rm "$D/gate.out" "$D/build.out"

	io2=$(heap_io "$tbl")
	read -r major f2 wal < <(sql ric "SELECT major, pg_relation_size('$idx'), pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$wal0') FROM sift.index_format('$idx')" | tr '|' ' ')
	diag "$mode f1=$f1 f2=$f2 wal=$wal temp=$temp workers=$workers heap_blocks=$((io2 - io1)) one_pass=$((io1 - io0))"
	check "$mode upgrades to Format 2" test "$major" = 2
	check "$mode Format 2 size is at most 110% of Format 1" test "$((10 * f2))" -le "$((11 * f1))"
	check "$mode WAL is at most 150% of index size" test "$((2 * wal))" -le "$((3 * f2))"
	check "$mode parallel build stages without temporary files" test "$workers" -ge 1 -a "$temp" -eq 0
	check "$mode heap I/O is bounded by three passes" test "$((io2 - io1))" -le "$((3 * (io1 - io0)))"
	check "$mode swap preserves the validated tracking proof" test "$(sql ric "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('$idx')")" = t
	check "$mode deep index check reports zero issues" test "$(sql ric "SELECT count(*) FROM sift.check('$idx', true)")" = 0
	sql ric "DELETE FROM $tbl WHERE id % 11 = 0" >/dev/null || bail "$mode delete failed"
	query="SELECT count(*), sum(id) FROM $tbl WHERE id > 0"
	check "$mode reads the replacement index after deletes" grep -Fq "Index: $idx" \
		<<<"$(sql ric "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $query")"
	indexed=$(sql ric "SET sift.agg_force = on" "$query") || bail "$mode index read failed"
	heap=$(sql ric "SET sift.enable_agg = off" "$query") || bail "$mode heap read failed"
	check "$mode replacement answers like the heap after deletes" test "$indexed" = "$heap"
done

sql ric "SET client_min_messages = warning" "CREATE TABLE collision (id int NOT NULL, score int NOT NULL)" \
	"INSERT INTO collision SELECT g, g % 97 FROM generate_series(1, 1000) g" \
	"SET sift.test_create_format1 = on" "CREATE INDEX idx ON collision USING sift_col (id, score) WITH (track_changes = 'off')" \
	"UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'idx'::regclass" \
	"SET sift.test_create_format1 = off" "CREATE INDEX CONCURRENTLY idx_ccnew ON collision USING sift_col (id, score)" \
	"DELETE FROM collision WHERE id % 11 = 0" "VACUUM (FREEZE, ANALYZE) collision" >/dev/null || bail "name collision setup failed"
check "ordinary CIC keeps its trigger and the invalid Format 1 index stays triggerless" test "$(sql ric "
	SELECT string_agg(i.indexrelid::regclass::text || ':' || (SELECT count(*) FROM pg_depend d JOIN pg_trigger t ON t.oid = d.refobjid
		WHERE d.classid = 'pg_class'::regclass AND d.objid = i.indexrelid AND d.refclassid = 'pg_trigger'::regclass AND d.deptype = 'n'), ',' ORDER BY i.indexrelid)
	FROM pg_index i WHERE i.indrelid = 'collision'::regclass")" = idx:0,idx_ccnew:1
check "ordinary CIC stays consistent after deletes beside an invalid index" test "$(sql ric "SELECT count(*) FROM sift.check('idx_ccnew', true)")" = 0
query="SELECT count(*), sum(score) FROM collision WHERE id < 800"
plan_ccnew=$(sql ric "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $query") || bail "ordinary CIC explain failed"
check "ordinary CIC reads idx_ccnew after deletes" grep -Fxq '  Index: idx_ccnew' <<<"$plan_ccnew"
indexed=$(sql ric "SET sift.agg_force = on" "$query") || bail "ordinary CIC index read failed"
heap=$(sql ric "SET sift.enable_agg = off" "$query") || bail "ordinary CIC heap read failed"
check "ordinary CIC answers like the heap after deletes" test -n "$indexed" -a -n "$heap" -a "$indexed" = "$heap"

sql ric "CREATE INDEX collision_score ON collision USING sift_col (score, id)" \
	"SET track_activities = off" "REINDEX TABLE CONCURRENTLY collision" >/dev/null || bail "multi-index reindex failed"
check "a table reindex pairs each copy with its own source with activity tracking disabled" test "$(sql ric "
	SELECT count(*) FROM pg_index i
	CROSS JOIN LATERAL sift.col_tracking(i.indexrelid) t
	WHERE i.indrelid = 'collision'::regclass AND i.indisvalid AND t.triggers")" = 2

sql ric "CREATE TABLE parents (id int PRIMARY KEY, score int)" \
	"CREATE TABLE children (id int PRIMARY KEY, parent_id int REFERENCES parents)" \
	"INSERT INTO parents SELECT g, g FROM generate_series(1, 1000) g" \
	"INSERT INTO children SELECT id, id FROM parents" \
	"CREATE INDEX parents_col ON parents USING sift_col (id, score)" >/dev/null || bail "parent journal setup failed"

parent_journal_waiting() {
	[[ $(sql ric "SELECT count(*) FROM pg_locks WHERE relation = 'parents'::regclass AND mode = 'ShareLock' AND NOT granted") == 1 ]]
}

sess_open ric parent
sess_say parent "BEGIN; UPDATE parents SET score = 0 WHERE id = 1; SELECT 'held';"
wait_for "grep -qx held '$D/parent.out'" 20 || bail "the parent writer did not start"
sess_open ric create_child
sess_say create_child '\set ON_ERROR_STOP on'
sess_say create_child '\set VERBOSITY verbose'
sess_say create_child "CREATE INDEX children_col ON children USING sift_col (id, parent_id) WITH (connect = 'parent_id -> parents(id)');"
sess_say create_child "SELECT 'done';"
wait_for "parent_journal_waiting || grep -q '^ERROR:' '$D/create_child.out'" 20 || bail "the child build did not reach the parent journal"
check "ordinary connected CREATE INDEX waits for the parent writer" parent_journal_waiting
sess_say parent "UPDATE children SET parent_id = 2 WHERE id = 1;"
sess_say parent '\echo writer :SQLSTATE'
wait_for "grep -q '^writer ' '$D/parent.out'" 20 || bail "the writer could not reach the child"
check "the parent writer can update the child while CREATE INDEX waits" grep -qx 'writer 00000' "$D/parent.out"
sess_say parent "COMMIT; SELECT 'committed';"
sess_close parent
check "the parent and child updates commit" test "$(sql ric "SELECT score, parent_id FROM parents JOIN children USING (id) WHERE id = 1")" = '0|2'
wait_for "grep -Eq '^(done$|ERROR:)' '$D/create_child.out'" 20 || bail "the child build did not finish"
check "ordinary connected CREATE INDEX succeeds once the parent writer commits" grep -qx done "$D/create_child.out"
sess_close create_child
rm "$D/parent.out"

sess_open ric parent
sess_say parent "BEGIN; UPDATE parents SET score = 2 WHERE id = 1; SELECT 'held';"
wait_for "grep -qx held '$D/parent.out'" 20 || bail "the parent writer did not restart"
check "child REINDEX CONCURRENTLY finishes while a parent writer holds the table" sql ric \
	"SET lock_timeout = '2s'" "REINDEX INDEX CONCURRENTLY children_col" # timeout-ok: a ready parent journal needs no lock that conflicts with the writer
sess_say parent "ROLLBACK;"
sess_close parent
rm "$D/parent.out"

sql ric "ALTER TABLE parents DISABLE TRIGGER ALL" >/dev/null || bail "disabling parent triggers failed"
sess_open ric parent
sess_say parent "BEGIN; UPDATE parents SET score = 0 WHERE id = 1; SELECT 'held';"
wait_for "grep -qx held '$D/parent.out'" 20 || bail "the parent writer did not start"
err=$(sql ric "SET lock_timeout = '2s'" "REINDEX INDEX CONCURRENTLY children_col" 2>&1) # timeout-ok: a missing journal must fail while a parent writer remains open
check "child reindex rejects the invalid parent journal while a parent writer holds the table" grep -q 'has no current key journal' <<<"$err"
check "the original child index remains valid" test "$(sql ric "SELECT indisvalid FROM pg_index WHERE indexrelid = 'children_col'::regclass")" = t
sess_say parent "ROLLBACK;"
sess_close parent

sql ric "CREATE TABLE left_side (id int PRIMARY KEY, peer int)" "CREATE TABLE right_side (id int PRIMARY KEY, peer int)" \
	"INSERT INTO left_side VALUES (1, 1)" "INSERT INTO right_side VALUES (1, 1)" \
	"CREATE INDEX left_base ON left_side USING sift_col (id)" "CREATE INDEX right_base ON right_side USING sift_col (id)" >/dev/null || bail "reciprocal CIC setup failed"
sess_open ric writers
sess_say writers "BEGIN; LOCK TABLE left_side, right_side IN ROW EXCLUSIVE MODE; SELECT 'held';"
wait_for "grep -qx held '$D/writers.out'" 20 || bail "the reciprocal CIC writers did not start"
for pair in 'left_side right_side' 'right_side left_side'; do
	read -r child target <<<"$pair"
	sess_open ric "$child"
	sess_say "$child" "SET application_name = '$child'; SET statement_timeout = '15s';" # timeout-ok: a reciprocal lock conflict must end before the statement deadline
	sess_say "$child" "CREATE INDEX CONCURRENTLY ${child}_connected ON $child USING sift_col (id, peer) WITH (connect = 'peer -> $target(id)');"
	sess_say "$child" '\echo cic :SQLSTATE'
done
reciprocal_waiting() {
	[[ $(sql ric "SELECT count(*) FROM pg_stat_activity WHERE application_name IN ('left_side', 'right_side') AND wait_event = 'virtualxid'") == 2 ]]
}
wait_for reciprocal_waiting 10 || bail "both reciprocal builds must hold their child locks before the writers commit"
sess_say writers "COMMIT;"
sess_close writers
for child in left_side right_side; do
	wait_for "grep -q '^cic ' '$D/$child.out'" 20 || bail "$child CIC did not finish"
	sess_close "$child"
	check "$child reciprocal CIC succeeds or reports 55P03" grep -Exq 'cic (00000|55P03)' "$D/$child.out"
done
check "the reciprocal builds exercised a conditional lock conflict" grep -qx 'cic 55P03' "$D/left_side.out" "$D/right_side.out"
sql ric "CREATE TABLE first_side (id int PRIMARY KEY, peer int)" "CREATE TABLE second_side (id int PRIMARY KEY, peer int)" \
	"INSERT INTO first_side VALUES (1, 1)" "INSERT INTO second_side VALUES (1, 1)" \
	"CREATE INDEX first_base ON first_side USING sift_col (id)" "CREATE INDEX second_base ON second_side USING sift_col (id)" >/dev/null || bail "reciprocal build setup failed"

relation_waiting() {
	[[ $(sql ric "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE a.application_name = '$1' AND NOT l.granted AND l.relation IN ($2)") == 1 ]]
}

for side in first_side second_side; do
	sess_open ric "${side}_gate"
	sess_say "${side}_gate" "BEGIN; LOCK TABLE $side IN ROW EXCLUSIVE MODE; SELECT 'held';"
	wait_for "grep -qx held '$D/${side}_gate.out'" 20 || bail "$side writer did not start"
done
for pair in 'first_side second_side' 'second_side first_side'; do
	read -r child target <<<"$pair"
	sess_open ric "$child"
	sess_say "$child" "SET application_name = '$child';"
	sess_say "$child" "CREATE INDEX ${child}_connected ON $child USING sift_col (id, peer) WITH (connect = 'peer -> $target(id)');"
	sess_say "$child" '\echo build :SQLSTATE'
	wait_for "relation_waiting '$child' \"'first_side'::regclass, 'second_side'::regclass\"" 20 || bail "$child build did not queue"
done
sess_say first_side_gate "COMMIT;"
sess_close first_side_gate
wait_for "relation_waiting second_side \"'second_side'::regclass\"" 20 || bail "second build did not reach its child lock"
sess_say second_side_gate "COMMIT;"
sess_close second_side_gate
for side in first_side second_side; do
	wait_for "grep -q '^build ' '$D/$side.out'" 20 || bail "$side build did not finish"
	sess_close "$side"
	diag "$side $(grep '^build ' "$D/$side.out")"
done
check "reciprocal ordinary CREATE INDEX returns 55P03 for the blocked build" grep -qx 'build 55P03' "$D/first_side.out"
check "the other ordinary CREATE INDEX succeeds" grep -qx 'build 00000' "$D/second_side.out"
check "the blocked reciprocal build reports a retry hint" grep -Fxq 'HINT:  Run the statement again.' "$D/first_side.out"

sql ric "CREATE TABLE source_rows (id int PRIMARY KEY, value int)" "CREATE TABLE linked_rows (id int PRIMARY KEY, source_id int)" \
	"INSERT INTO source_rows VALUES (1, 1)" "INSERT INTO linked_rows VALUES (1, 1)" \
	"CREATE INDEX source_base ON source_rows USING sift_col (id)" >/dev/null || bail "child lock setup failed"
sess_open ric locked_child
sess_say locked_child "BEGIN; LOCK TABLE linked_rows IN SHARE MODE; SELECT 'held';"
wait_for "grep -qx held '$D/locked_child.out'" 20 || bail "child SHARE lock was not granted"
sess_open ric source_writer
sess_say source_writer "SET application_name = 'source_writer'; BEGIN; UPDATE source_rows SET value = 2 WHERE id = 1;"
sess_say source_writer "UPDATE linked_rows SET source_id = 1 WHERE id = 1;"
sess_say source_writer '\echo writer :SQLSTATE'
wait_for "relation_waiting source_writer \"'linked_rows'::regclass\"" 20 || bail "source writer did not reach the child lock"
sess_say locked_child "CREATE INDEX linked_col ON linked_rows USING sift_col (id, source_id) WITH (connect = 'source_id -> source_rows(id)');"
sess_say locked_child '\echo build :SQLSTATE'
sess_say locked_child "ROLLBACK;"
wait_for "grep -q '^build ' '$D/locked_child.out'" 20 || bail "build with the pre-held child SHARE lock did not finish"
wait_for "grep -q '^writer ' '$D/source_writer.out'" 20 || bail "source writer did not finish"
diag "locked child $(grep '^build ' "$D/locked_child.out"), source $(grep '^writer ' "$D/source_writer.out")"
check "ordinary CREATE INDEX with the child already locked in SHARE mode returns 55P03" grep -qx 'build 55P03' "$D/locked_child.out"
check "the source writer can update the child after the build fails" grep -qx 'writer 00000' "$D/source_writer.out"
check "the build with the child already locked reports a retry hint" grep -Fxq 'HINT:  Run the statement again.' "$D/locked_child.out"
sess_say source_writer "COMMIT;"
sess_close source_writer
sess_close locked_child
check "ordinary and reciprocal connected builds cause zero deadlocks" test "$(grep -c 'deadlock detected' "$D/postgres.log" || true)" = 0
finish
