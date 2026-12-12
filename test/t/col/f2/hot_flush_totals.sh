#!/usr/bin/env bash
# The L0 totals the manifest publishes for a hot directory (sift._test_f2_l0_totals) are those of a walk of its chain: the seal publishes exactly the slab it seals, though a writer
# appends while it commits; the publication counts the appends after the seal; and recovery from an immediate stop before or after the publication keeps totals that match the walk.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP needs Format 2 and pg_sift_test'
	exit 0
fi

plan 15
node_init main 1 "shared_preload_libraries = 'pg_sift'
sift.test_limits = 'f2_granule_rows=64'
maintenance_work_mem = '4MB'
sift.async_maintenance = off"
node_start main || bail "start failed"
sql main "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "create extension failed"
D=$(dir main)

stop_immediate() {
	pg_ctl -D "$D/data" -m immediate -w stop >/dev/null || bail "immediate stop failed"
}

append_rows() {
	sql main <<SQL
SET sift.test_dsm_fail = 'l0_shard_0';
SELECT format('INSERT INTO events SELECT g, g FROM generate_series(%s,%s) g', i, i+63)
FROM generate_series($1, $2, 64) i \gexec
SQL
}

# totals [COLS]: published_pages published_rows walked_pages walked_rows sealed_pages sealed_rows of the hot directory of events_idx
totals() {
	sql main "SELECT concat_ws(' ', ${1:-published_pages, published_rows, walked_pages, walked_rows, sealed_pages, sealed_rows}) FROM sift._test_f2_l0_totals('events_idx')"
}

gate_waits() { [[ $(sql main "SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = 'advisory' AND objid = $1") -ge 1 ]]; }

appender_settled() {
	! kill -0 "$1" 2>/dev/null || [[ $(sql main "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE 'INSERT INTO events%'") -gt 0 ]]
}

for n in 512 2048; do
	out=$(sql main <<'SQL'
DROP TABLE IF EXISTS events;
CREATE TABLE events (id int PRIMARY KEY, quantity int);
INSERT INTO events SELECT -g, g FROM generate_series(1,256) g;
CREATE INDEX events_idx ON events USING sift_col (id,quantity) WITH (track_changes='id');
SELECT sift._test_f2_l0_hot_promote('events_idx', true);
SQL
	) || bail "fixture failed"
	check "$n: the index has a hot directory" test "$out" = t
	append_rows 1 "$n" || bail "initial append failed"
	tap_tx_hold main seal_gate "SELECT pg_advisory_lock($((8500 + $(phase SIFT_F2_GATE_HOT_SEAL))))"
	tap_tx_hold main flush_gate "SELECT pg_advisory_lock($((8500 + $(phase SIFT_F2_GATE_HOT_FLUSH))))"
	sql main "SET sift.test_phase_gate = 8500" "SELECT sift._test_f2_slab_flush('events_idx', 1, NULL)" >"$D/flush.out" &
	flush=$!
	wait_for "gate_waits $((8500 + $(phase SIFT_F2_GATE_HOT_SEAL)))" 60 || bail "flush did not reach its seal commit"
	append_rows "$((n + 1))" "$((n + 64))" >/dev/null &
	racer=$!
	wait_for "appender_settled $racer" 10
	tap_tx_release seal_gate
	wait "$racer" || bail "append racing the seal failed"
	wait_for "gate_waits $((8500 + $(phase SIFT_F2_GATE_HOT_FLUSH)))" 60 || bail "flush did not reach its flush gate"
	read -r pp pr wp wr sp sr <<<"$(totals)"
	check "$n: the seal publishes the rows of the slab it seals, not those appended as it commits ($pr published, $sr sealed, $wr walked)" \
		test "$pr" = "$sr" -a "$sr" = "$n" -a "$wr" = "$((n + 64))"
	append_rows "$((n + 65))" "$((2 * n))" || bail "append after seal failed"
	if (( n == 512 )); then
		tap_tx_release flush_gate
		wait "$flush" || bail "publish failed"
		check "$n: flush published the replacement" grep -qx t "$D/flush.out"
		read -r pp pr wp wr sp sr <<<"$(totals)"
		check "$n: the publication counts the appends after the seal, which the replacement keeps ($pp $pr published, $wp $wr walked)" \
			test "$pp $pr" = "$wp $wr" -a "$pr" = "$n" -a "$sp $sr" = "0 0"
		published="$pp $pr"
		# The publication writes WAL without an xid; a committed xid flushes it before the crash.
		sql main "SELECT pg_current_xact_id()" >/dev/null || bail "WAL flush failed"
		stop_immediate
	else
		published=$(totals "published_pages, published_rows")
		stop_immediate
		tap_tx_release flush_gate
		if wait "$flush"; then not_ok "$n: immediate stop interrupts publication"; else ok "$n: immediate stop interrupts publication"; fi
	fi
	node_start main || bail "restart failed"
	read -r pp pr wp wr sp sr <<<"$(totals)"
	if (( n == 512 )); then
		check "$n: recovery keeps the published totals, equal to the walk ($pp $pr published, $wp $wr walked)" \
			test "$pp $pr" = "$published" -a "$pp $pr" = "$wp $wr"
	else
		check "$n: recovery keeps the sealed totals, equal to the walk of the sealed slab ($pp $pr published, $sr sealed, $wr walked)" \
			test "$pp $pr" = "$published" -a "$pr" = "$sr" -a "$wr" = "$((2 * n))"
	fi
	check "$n: recovered slab flushes and passes the heap check" test \
		"$(sql main "SELECT sift._test_f2_slab_flush('events_idx', 1, NULL)" "SELECT count(*) FROM sift.check('events_idx', true)" | paste -sd ' ')" = 't 0'
	out=$(sql main <<'SQL'
SET enable_seqscan = off;
SET sift.enable_col_scan = on;
EXPLAIN (COSTS OFF) SELECT id, quantity FROM events WHERE quantity > 0;
CREATE TEMP TABLE indexed AS SELECT id, quantity FROM events WHERE quantity > 0;
SET enable_seqscan = on;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE heap AS SELECT id, quantity FROM events WHERE quantity > 0;
SELECT count(*) FROM ((TABLE indexed EXCEPT ALL TABLE heap) UNION ALL (TABLE heap EXCEPT ALL TABLE indexed)) d;
SQL
	) || bail "comparison failed"
	check "$n: the plan uses the Sift index" grep -q 'Scan .*events_idx' <<<"$out"
	check "$n: Sift index and heap have identical rows" test "${out##*$'\n'}" = 0
done

finish
