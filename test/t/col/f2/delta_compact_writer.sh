#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test' >&2; exit 0; }

G=7800
done_testing
node_init race 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start race || bail "start failed"
sql race "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

fixture() {
	local version=${1%-legacy} legacy=off
	[[ $1 != *-legacy ]] || legacy=on
	sql race "DROP TABLE IF EXISTS race_rows" "SET sift.format_version = '$version'" "SET sift.test_legacy_part_tail = $legacy" \
		"CREATE TABLE race_rows (id int, v int) WITH (fillfactor = 50)" \
		"INSERT INTO race_rows SELECT i, i FROM generate_series(1, 1024) i" \
		"CREATE INDEX race_idx ON race_rows USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id')" \
		"VACUUM (FREEZE, ANALYZE) race_rows" >/dev/null || return
	[[ $(sql race "SELECT bool_and(desc_f21 = ('$version' = '2.1')) FROM sift._test_f2_part_versions('race_idx')") == t ]]
}

compact() {
	local old new
	old=$(sql race "SELECT max(part_gen) FROM sift.parts('race_idx')") || return
	new=$(sql race "SELECT new_gen FROM sift._test_f2_compact('race_idx', 1, NULL,
		ARRAY(SELECT part_gen FROM sift.parts('race_idx'))) WHERE done") || return
	[[ $new -gt $old && $(sql race "SELECT max(part_gen) FROM sift.parts('race_idx')") == "$new" ]]
}

parity() {
	local query="SELECT id, v FROM race_rows WHERE id BETWEEN 1 AND 1024 ORDER BY id, v" heap indexed
	heap=$(sql race "SET sift.enable_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "$query") || return
	indexed=$(sql race "SET enable_seqscan = off" "$query") || return
	if [[ $indexed != "$heap" || $(wc -l <<<"$indexed") != 1024 ]]; then
		diag "$(diff -u --label heap --label sift_col <(printf '%s\n' "$heap") <(printf '%s\n' "$indexed") | head -15)"
		return 1
	fi
	[[ $(sql race "SELECT v FROM race_rows WHERE id = 42") == 142 && $(sql race "SELECT v FROM race_rows WHERE id = 43") == 43 ]]
}

writer_at() {
	[[ $(sql race "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE a.application_name = 'delta_writer' AND l.locktype = 'advisory' AND NOT l.granted AND l.objid = $((G + $(phase "$1")))") == 1 ]]
}

run_race() {
	local version=$1 isolation=$2 phase=$3 tag="$1/$2/$3" writer_log tails=1
	[[ $version != *-legacy ]] || tails=0
	writer_log="$(dir race)/writer.out"
	fixture "$version" || bail "fixture $tag"
	tap_tx_hold race gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_CD_LOCATE))))"
	if [[ $phase == flush ]]; then
		tap_tx_hold race run "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_COL_DELTA_RUN))))"
	fi
	{
		echo "SET application_name = 'delta_writer'; BEGIN ISOLATION LEVEL $isolation;"
		echo "SAVEPOINT undo; UPDATE race_rows SET v = v + 1000 WHERE id = 43; ROLLBACK TO SAVEPOINT undo;"
		if [[ $phase == stage ]]; then
			echo "SET sift.test_phase_gate = $G;"
		fi
		echo "UPDATE race_rows SET v = v + 100 WHERE id = 42;"
		if [[ $phase == flush ]]; then
			echo "SET sift.test_phase_gate = $G;"
		fi
		echo "COMMIT;"
	} | sql race >"$writer_log" 2>&1 &
	local writer=$!
	if [[ $phase == flush ]]; then
		wait_for 'writer_at SIFT_F2_GATE_COL_DELTA_RUN' 20 || bail "flush batch $tag: $(cat "$writer_log")"
		compact || bail "first replacement $tag"
		tap_tx_release run
	fi
	wait_for 'writer_at SIFT_F2_GATE_CD_LOCATE' 20 || bail "writer gate $tag: $(cat "$writer_log")"
	check "$tag publishes a replacement while the writer waits" compact
	tap_tx_release gate
	wait "$writer" || bail "commit $tag: $(cat "$writer_log")"
	check "$tag commits the update as a column delta" test \
		"$(sql race "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('race_idx') WHERE what = 'col_delta'")" = 1
	check "$tag uses the requested tail layout" test \
		"$(sql race "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('race_idx') WHERE what = 'part_tail'")" = "$tails"
	check "$tag has exact heap/index parity after COMMIT" parity
	sql race "VACUUM race_rows" >/dev/null || bail "vacuum $tag"
	check "$tag has exact heap/index parity after VACUUM" parity
	check "$tag passes sift.check" test "$(sql race "SELECT count(*) FROM sift.check('race_idx', true)")" = 0
}

locate_probes race
for n in 0 1 4 16 compact; do
	fixture 2.1 || bail "writer setup"
	log="$(dir race)/writer.out"
	locate_hold race SIFT_F2_GATE_LOCATE_PUBLISHED "$log"
	sql race "SET sift.test_phase_gate = $G" "SET client_min_messages = DEBUG1" \
		"UPDATE race_rows SET v = v + 100 WHERE id = 42 RETURNING id, v" "SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins('race_idx')" >"$log" 2>&1 &
	writer=$!
	if [[ $n == compact ]]; then
		wait_for 'locate_waiting race $locate_first' 30 || bail "writer missed publication gate"
		check "replace the candidate before the first recheck" compact
		locate_publish race race_idx 1 "$log" compact
	else
		locate_publish race race_idx "$n" "$log"
	fi
	wait "$writer" || bail "writer: $(tail -20 "$log")"
	if [[ $n == compact ]]; then
		locate_check "$log" "writer $n" 0
	else
		locate_check "$log" "writer $n" 1 1 0
	fi
	check "writer $n keeps each row once" parity
done

locate_cancel race race_idx SIFT_F2_GATE_LOCATE_PUBLISHED "UPDATE race_rows SET v = v + 1 WHERE id = 42 RETURNING id, v" '42|143'
check "rolled back writer leaves the original row intact" parity

for version in 2.1 2.0 2.0-legacy; do
	for isolation in 'READ COMMITTED' 'REPEATABLE READ' SERIALIZABLE; do
		for phase in stage flush; do
			run_race "$version" "$isolation" "$phase"
		done
	done
done
finish
