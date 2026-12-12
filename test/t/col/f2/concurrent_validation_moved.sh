#!/usr/bin/env bash
# tap: pooled
# A writer whose transaction holds the table before REINDEX CONCURRENTLY marks the copy ready updates rows of the copy's built part after it: the copy takes each update as a column
# delta that moves the row to its new address, and the reindex waits for the writer before its reference snapshot. Validation must find each moved row and not index the new version
# again: a second entry of one address outlives the delete that ends the first, and the heap-free read counts it. The validation waits at gate SIFT_F2_GATE_VALIDATE_MOVED (44),
# between its read of the rows written at an address and its read of the rows moved there, while the rows move on again after the reference snapshot, or are deleted and their
# moves folded into a new part.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
G=7900
done_testing
node_init mv 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start mv || bail "start failed"
D=$(dir mv)
sql mv "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE h (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 70)" \
	"INSERT INTO h SELECT i, i % 10, i, repeat('x', 60) FROM generate_series(1, 2000) i" "CREATE INDEX h_x ON h USING sift_col (id, g, v)" \
	"VACUUM (FREEZE, ANALYZE) h" >/dev/null || bail "setup failed"

Q="SELECT count(*) || ':' || sum(v) FROM h"
ans() { sql mv "SET sift.enable_agg = $([[ $1 == heap ]] && echo off || echo on)" "SET sift.test_no_heapfree = $([[ $1 == checked ]] && echo on || echo off)" "$Q" | tail -n 1; }
one_answer() { out="free $(ans free) checked $(ans checked) heap $(ans heap)"; [[ $(ans free) == $(ans heap) && $(ans checked) == $(ans heap) ]]; }
same_rows() {
	local q="SELECT id, count(*), sum(g), sum(v) FROM h GROUP BY id ORDER BY id" indexed heap plan
	plan=$(sql mv "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $q") || return
	[[ $plan == *"Index: h_x"* ]] || { diag "$plan"; return 1; }
	indexed=$(sql mv "SET sift.agg_force = on" "$q") || return
	heap=$(sql mv "SET sift.enable_agg = off" "SET sift.enable_scan = off" "$q") || return
	[[ $indexed == "$heap" && $(wc -l <<<"$heap") == 2000 ]]
}
gate_waiting() {
	[[ $(sql mv "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 20983 AND objid = $1 AND objsubid = 2 AND NOT granted") == 1 ]]
}
validation_waiting() {
	[[ $(sql mv "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = $((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED))) AND objsubid = 1 AND NOT granted") == 1 ]]
}
waits_for_writer() {
	[[ $(sql mv "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE l.locktype = 'virtualxid' AND NOT l.granted AND a.query LIKE 'REINDEX%'") == 1 ]]
}
inserted() { sed -n 's/.*sift concurrent validation: .*, \([0-9]*\) missing inserted/\1/p' "$D/build.out"; }
delta_pages() { sql mv "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('h_x_ccnew') WHERE what = 'col_delta'"; }
fold() {
	sql mv "SELECT bool_and(done) FROM sift._test_f2_partitions('h_x_ccnew') p,
		sift._test_f2_compact('h_x_ccnew', p.part_id, NULL, ARRAY(SELECT part_gen FROM sift.parts('h_x_ccnew') q WHERE q.part_id = p.part_id))" >/dev/null && [[ $(delta_pages) == 0 ]]
}

# reindex IDS DURING: the writer moves the rows IDS between ready and the reference snapshot; DURING runs while the validation waits between its two reads of an address
reindex() {
	sess_open mv gates
	sess_say gates "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock($((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED)))); SELECT 'locked';"
	wait_for "grep -qx locked '$D/gates.out'" 20 || bail "gate lock"
	sess_open mv build
	if [[ ${3:-} == cancel ]]; then
		sess_say build "\set VERBOSITY verbose"
	else
		sess_say build "\set ON_ERROR_STOP on"
	fi
	sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET sift.test_phase_gate = $G; SET client_min_messages = DEBUG1; REINDEX INDEX CONCURRENTLY h_x; SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins(coalesce(to_regclass('h_x_ccnew'), 'h_x'::regclass)); SELECT 'built';"
	wait_for "gate_waiting 8" 20 || bail "the build did not reach its gate: $(tail -20 "$D/build.out")"
	sess_open mv writer
	sess_say writer "BEGIN; UPDATE h SET v = v WHERE false; SELECT 'holding';"
	wait_for "grep -qx holding '$D/writer.out'" 20 || bail "the writer did not take the table: $(cat "$D/writer.out")"
	sess_say gates "SELECT pg_advisory_unlock(20983, 8);"
	wait_for waits_for_writer 30 || bail "the reindex did not wait for the writer after the copy became ready: $(tail -20 "$D/build.out")"
	sess_say writer "UPDATE h SET v = v + 1 WHERE id IN ($1); COMMIT; SELECT 'updated';"
	wait_for "grep -qx updated '$D/writer.out'" 20 || bail "the writer failed: $(cat "$D/writer.out")"
	sess_close writer
	wait_for validation_waiting 30 || bail "the validation did not reach its gate: $(grep -E "validation|ERROR|built" "$D/build.out" | tr "\n" " ") pages=$(delta_pages) locks=$(sql mv "SELECT string_agg(locktype || objid::text || granted::text, ',') FROM pg_locks WHERE locktype = 'advisory'")"
	[[ -z $2 ]] || eval "$2"
	sess_say gates "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_VALIDATE_MOVED))));"
	sess_close gates
	if [[ ${3:-} == cancel ]]; then
		locate_cancel_waiter mv "$D/build.out"
		sess_say build "\set ON_ERROR_STOP on"
		sess_say build "RESET sift.test_phase_gate; RESET sift.test_build_gate; DROP INDEX h_x_ccnew;"
		sess_say build "BEGIN; SAVEPOINT undo; UPDATE h SET v = v + 1 WHERE id = 4; ROLLBACK TO undo; COMMIT;"
		sess_say build "REINDEX INDEX CONCURRENTLY h_x; SELECT 'reused';"
	elif [[ ${3:-} == fold ]]; then
		locate_publish mv h_x_ccnew 1 "$D/build.out" fold
	elif [[ -n ${3:-} ]]; then
		locate_publish mv h_x_ccnew "$3" "$D/build.out"
	fi
	sess_close build
}

locate_probes mv
for n in 0 1 4 16 fold; do
	locate_hold mv SIFT_F2_GATE_LOCATE_MISS
	reindex "4" "" "$n"
	locate_check "$D/build.out" "validation $n"
	check "validation $n inserts no duplicate" test "$(inserted)" = 0
	check "validation $n keeps exactly the heap rows" same_rows
done

locate_hold mv SIFT_F2_GATE_LOCATE_MISS
before=$(sql mv "SELECT v FROM h WHERE id = 4")
reindex "4" "" cancel
check "canceled validation releases references and pins" grep -qx 'refs=0|pins=0' "$D/build.out"
check "the same session reindexes after rollback" grep -qx reused "$D/build.out"
check "only the concurrent writer committed" test "$(sql mv "SELECT v FROM h WHERE id = 4")" = "$((before + 1))"
check "no stale index or duplicate after cancellation" same_rows

reindex "5, 777, 1500" ""
check "REINDEX CONCURRENTLY completes after the writer" grep -qx built "$D/build.out"
check "... the validation indexes no moved row again ($(inserted))" test "$(inserted)" == 0
check "... the heap-free read, the checked read and the heap give one answer" one_answer
sql mv "DELETE FROM h WHERE id IN (5, 777, 1500)" >/dev/null
check "... and after the moved rows are deleted" one_answer

hop() { sql mv "UPDATE h SET v = v + 1 WHERE id IN (6, 778, 1501)" >/dev/null || bail "the second update failed"; }
reindex "6, 778, 1501" hop
check "rows moved on after the reference snapshot: the REINDEX completes" grep -qx built "$D/build.out"
check "... the validation finds them at the address the snapshot sees ($(inserted))" test "$(inserted)" == 0
check "... one answer" one_answer
sql mv "DELETE FROM h WHERE id IN (6, 778, 1501)" >/dev/null
check "... and after they are deleted" one_answer

delete_fold() {
	sql mv "DELETE FROM h WHERE id IN (7, 779, 1502)" >/dev/null || bail "the delete failed"
	check "the moves are folded into a new part while the validation waits" fold
}
reindex "7, 779, 1502" delete_fold
check "rows deleted after the reference snapshot and folded: the REINDEX completes" grep -qx built "$D/build.out"
check "... the validation finds them, deleted, where the fold wrote them ($(inserted))" test "$(inserted)" == 0
check "... one answer" one_answer
sql mv "UPDATE h SET v = v + 1 WHERE id IN (8, 780, 1503)" >/dev/null
check "... and after more updates" one_answer
check "the index passes its check" test "$(sql mv "SELECT count(*) FROM sift.check('h_x', true)")" = 0
check "the heap-free read has every row once" test "$(sql mv "SET sift.agg_force = on" "SELECT count(*) - count(DISTINCT id) FROM h")" = 0
finish
