#!/usr/bin/env bash
# REINDEX and CREATE INDEX CONCURRENTLY of a sift_col index must record each delete, update and insert of a writer that overlaps a build
# step, in the index that ends with the name. The hard one: a writer whose track_changes trigger resolves its index before the swap of
# REINDEX CONCURRENTLY and looks for the copy after it sees the copy valid; it must still feed it until PostgreSQL waits for that writer.
# PostgreSQL built with injection points only: scripts/build/pg-assert.sh --inject.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points (scripts/build/pg-assert.sh --inject)"; exit 0; }

plan 20
node_init n 1 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start n || bail "start failed"
D=$(dir n)
sql n "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION injection_points" \
	"CREATE TABLE h (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL)" \
	"INSERT INTO h SELECT i, i % 10, i FROM generate_series(1, 2000) i" \
	"CREATE INDEX h_x ON h USING sift_col (id, g, v)" "VACUUM (FREEZE, ANALYZE) h" >/dev/null || bail "setup failed"
said() { wait_for "grep -q '^$2\$' $D/$1.out" 60 || bail "the session $1 did not reach $2: $(tail -n 3 "$D/$1.out")"; }
waits() { wait_for "[[ \$(sql n \"SELECT count(*) FROM pg_stat_activity WHERE wait_event = '$1'\") == 1 ]]" 60 || bail "nobody waits at $1"; }
phase() { wait_for "[[ \$(sql n \"SELECT count(*) FROM pg_stat_progress_create_index WHERE phase = '$1'\") == 1 ]]" 60 || bail "the build did not reach $1"; }
build_locked() { wait_for "[[ \$(sql n \"SELECT count(*) FROM pg_stat_activity WHERE query ~ '^(REINDEX|CREATE INDEX)' AND wait_event_type = 'Lock'\") == 1 ]]" 60 || bail "the build does not wait"; }
wake() { sql n "SELECT injection_points_wakeup('$1')" >/dev/null; }
agree() {
	local heap agg chk free
	heap=$(sql n "SET sift.enable_agg = off" "SELECT count(*) FROM h" | tail -n 1)
	agg=$(sql n "SET sift.enable_agg = on" "SET sift.test_no_heapfree = off" "SELECT count(*) FROM h" | tail -n 1)
	chk=$(sql n "SELECT * FROM sift.check('h_x', true)")
	free=$(sql n "SELECT heap_free FROM sift.col_tracking('h_x')")
	out="heap=$heap agg=$agg heap_free=$free check=$chk"
	[[ $heap == "$agg" && $free == t && -z $chk ]]
}
# start CMD POINT...: REINDEX (reindex) or a drop and CREATE INDEX CONCURRENTLY (create) of h_x in the session r, stopped at the
# first POINT; each later one stops it again
start() {
	local stmt="REINDEX INDEX CONCURRENTLY h_x" point attach=""
	[[ $1 == create ]] && { sql n "DROP INDEX h_x" >/dev/null; stmt="CREATE INDEX CONCURRENTLY h_x ON h USING sift_col (id, g, v)"; }
	for point in "${@:2}"; do attach+="SELECT injection_points_attach('$point', 'wait'); "; done
	sess_open n r
	sess_say r "SELECT injection_points_set_local(); $attach" "$stmt; \\echo built"
	waits "$2"
}
built() { said r built; sess_close r; }
# cancel: cancels the reindex of the session r and closes it
cancel() {
	sql n "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query ~ '^REINDEX'" >/dev/null
	wait_for "grep -q 'canceling statement' $D/r.out" 60 || bail "the reindex was not cancelled"
	sess_close r || true
}
recorded() { sql n "SELECT dirty_rows FROM sift.status('$1')"; }

id=100
for cmd in reindex create; do
	start $cmd sift-col-index-build-done
	sql n "DELETE FROM h WHERE id = $((id += 1))" "UPDATE h SET g = g + 1 WHERE id = $((id += 1))" >/dev/null
	wake sift-col-index-build-done
	built
	check "$cmd: a delete and an update committed between the build scan and ready" agree

	start $cmd sift-col-index-build-done sift-col-validate
	sql n "INSERT INTO h VALUES ($((7000 + id)), 1, 1)" "INSERT INTO h VALUES ($((8000 + id)), 1, 1)" >/dev/null
	wake sift-col-index-build-done
	waits sift-col-validate
	sql n "DELETE FROM h WHERE id = $((7000 + id))" "UPDATE h SET g = g + 1 WHERE id = $((8000 + id))" >/dev/null
	wake sift-col-validate
	built
	check "$cmd: a row that validation has yet to add, deleted and updated before it is added" agree

	start $cmd sift-col-index-build-done
	sess_open n w
	sess_say w "BEGIN; DELETE FROM h WHERE id = $((id += 1)); \\echo deleted"
	said w deleted
	wake sift-col-index-build-done
	build_locked
	sess_say w "COMMIT; \\echo committed"
	said w committed
	sess_close w
	built
	check "$cmd: a delete before the index is ready, committed after it" agree

	start $cmd sift-col-validate
	sess_open n w
	sess_say w "BEGIN; DELETE FROM h WHERE id = $((id += 1)); \\echo deleted"
	said w deleted
	wake sift-col-validate
	# REINDEX waits for w before it marks the old index dead; CREATE INDEX has nothing to wait for and ends
	wait_for "grep -q '^built\$' $D/r.out || [[ \$(sql n \"SELECT count(*) FROM pg_stat_activity WHERE query ~ '^REINDEX' AND wait_event_type = 'Lock'\") == 1 ]]" 60 ||
		bail "the build neither ended nor waits"
	sess_say w "COMMIT; \\echo committed"
	said w committed
	sess_close w
	built
	check "$cmd: a delete open while validation runs" agree

	start $cmd sift-col-validate-done
	sql n "DELETE FROM h WHERE id = $((id += 1))" >/dev/null
	wake sift-col-validate-done
	built
	check "$cmd: a delete between validation and the end of the build" agree
done

# swap STMT [cancel]: STMT stops in the trigger after it resolved the index of the trigger; the swap commits, then STMT goes on. The open
# xid of o becomes the xmin of the reference snapshot and ends before w starts, so the wait for older snapshots does not wait for w. With
# cancel the reindex is cancelled after the swap, while it waits for w, and leaves the retired index behind as h_x_ccold.
swap() {
	sess_open n o
	sess_say o "BEGIN; SELECT txid_current() > 0; \\echo held"
	said o held
	start reindex sift-col-validate
	sess_say o "COMMIT; \\echo ended"
	said o ended
	sess_close o
	sess_open n w
	sess_say w "SELECT injection_points_set_local(); SELECT injection_points_attach('sift-col-track-origin', 'wait');" "$1; \\echo wrote"
	waits sift-col-track-origin
	wake sift-col-validate
	phase "waiting for readers before marking dead"
	[[ ${2:-} != cancel ]] || cancel
	wake sift-col-track-origin
	said w wrote
	sess_close w
	[[ ${2:-} == cancel ]] || built
}
swap "DELETE FROM h WHERE id = $((id += 1))"
check "reindex: a delete whose trigger looks for the copy after the swap reaches the new index" agree
swap "UPDATE h SET g = g + 1 WHERE id = $((id += 1))"
check "reindex: an update whose trigger looks for the copy after the swap replaces the row in the new index" agree

# A transaction that wrote before the swap and writes again and ends after it; its pending writes keep the index they were made for.
start reindex sift-col-validate-done
sess_open n w
sess_say w "BEGIN; DELETE FROM h WHERE id = $((id += 1)); INSERT INTO h VALUES (5001, 1, 1); UPDATE h SET g = g + 1 WHERE id = $((id += 1)); \\echo wrote"
said w wrote
wake sift-col-validate-done
phase "waiting for readers before marking dead"
sess_say w "DELETE FROM h WHERE id = $((id += 1)); INSERT INTO h VALUES (5002, 2, 2); DELETE FROM h WHERE id = 5001; COMMIT; \\echo committed"
said w committed
sess_close w
built
check "reindex: a transaction that writes before and after the swap and commits after it" agree

swap "DELETE FROM h WHERE id = $((id += 1))" cancel
sql n "DELETE FROM h WHERE id = $((id += 1))" "UPDATE h SET g = g + 1 WHERE id = $((id += 1))" "INSERT INTO h VALUES (5003, 3, 3)" >/dev/null
check "reindex cancelled after the swap: the index that took the name records the writes, the retired one is still there" \
	test "$(agree && echo y)|$(sql n "SELECT indisvalid FROM pg_index WHERE indexrelid = 'h_x_ccold'::regclass")" == "y|f"
# h_x_ccold had the name by an earlier reindex, so it carries the same mark as h_x and the trigger of h_x writes to both
sql n "VACUUM h" "DELETE FROM h WHERE id = $((id += 1))" >/dev/null
check "... one delete is recorded once" test "$(recorded h_x)" == 1
sql n "REINDEX INDEX CONCURRENTLY h_x" "DROP INDEX h_x_ccold" "DELETE FROM h WHERE id = $((id += 1))" "INSERT INTO h VALUES (5004, 4, 4)" >/dev/null ||
	bail "the reindex after the cancel failed"
check "... a reindex after it and the drop of the retired index keep the writes after them" agree

# A reindex cancelled before the swap leaves h_x_ccnew. PostgreSQL inserts into it once it is ready, and so do deletes from then on.
for point in sift-col-index-build-done:f sift-col-validate:t; do
	IFS=: read -r at ready <<<"$point"
	start reindex "$at"
	cancel
	sql n "VACUUM h" "DELETE FROM h WHERE id = $((id += 1))" >/dev/null
	check "reindex cancelled at $at: one delete is recorded once" test "$(recorded h_x)" == 1
	sql n "UPDATE h SET g = g + 1 WHERE id = $((id += 1))" "INSERT INTO h VALUES ($((6000 + id)), 1, 1)" >/dev/null ||
		bail "writes fail with h_x_ccnew"
	check "... h_x_ccnew is ready=$ready, and h_x agrees after more writes" test \
		"$(sql n "SELECT indisready FROM pg_index WHERE indexrelid = 'h_x_ccnew'::regclass")|$(agree && echo y)" == "$ready|y"
	sql n "DROP INDEX h_x_ccnew" >/dev/null || bail "h_x_ccnew cannot be dropped"
done
finish
