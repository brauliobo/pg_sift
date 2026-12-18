#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test' >&2; exit 0; }

G=7800
done_testing
node_init race 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0"
node_start race || bail "start failed"
sql race "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

fixture() {
	sql race <<'SQL' >/dev/null || bail "fixture setup failed"
DROP TABLE IF EXISTS race_rows;
CREATE TABLE race_rows (id int PRIMARY KEY, v int, k int) USING sift_table;
INSERT INTO race_rows SELECT i, i, i % 10 FROM generate_series(1, 10000) i;
VACUUM (FREEZE) race_rows;
UPDATE race_rows SET v = v + 100 WHERE id % 3 = 0;
DELETE FROM race_rows WHERE id BETWEEN 8001 AND 8003;
SQL
}

gen() { sql race "SELECT max(part_gen) FROM sift.parts('race_rows')"; }
pending() { sql race "SELECT sift._test_f2_pending('race_rows', 1, NULL)"; }
reader_log="$(dir race)/reader.out"
row_value() { sql race "SET enable_seqscan = off" "SELECT id, v FROM race_rows WHERE id = 42"; }
run_race() {
	local tag=$1 phase=$2 expected=$3 old reader
	shift 3
	fixture
	if [[ $phase == SIFT_F2_GATE_BITMAP_VIEW ]]; then
		check "bitmap starts with a pending delete chain" test "$(pending)" = 'recs=3 pages=1'
	elif [[ $phase == SIFT_F2_GATE_CD_WRITERS || $phase == SIFT_F2_GATE_CD_LOG ]]; then
		sql race "UPDATE race_rows SET v = v + 1" "UPDATE race_rows SET v = v + 1" >/dev/null || bail "populate indexed column deltas"
		check "row lock starts with indexed column deltas" test \
			"$(sql race "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('race_rows') WHERE what = 'col_delta'")" -gt 4
	fi
	old=$(gen) || bail "read original generation"
	tap_tx_hold race gate "SELECT pg_advisory_lock($((G + $(phase "$phase"))))"
	sql race "SET sift.test_phase_gate = $G" "$@" >"$reader_log" 2>&1 &
	reader=$!
	tap_tx_wait_blocked race || bail "$tag gate: $(cat "$reader_log")"
	sql race "VACUUM (FREEZE) race_rows" >/dev/null || bail "compact while $tag waits"
	if [[ $phase == SIFT_F2_GATE_BITMAP_VIEW ]]; then
		check "bitmap resumes after the delete chain was folded" test "$(pending)" = 'recs=0 pages=0'
	fi
	check "$tag: VACUUM publishes a replacement" test "$(gen)" -gt "$old"
	tap_tx_release gate
	check "$tag completes after compaction" wait "$reader"
	check "$tag sees the exact row versions" test "$(cat "$reader_log")" = "$expected"
	[[ $(cat "$reader_log") == "$expected" ]] || diag "$(cat "$reader_log")"
	check "$tag: sift.check is clean" test "$(sql race "SELECT count(*) FROM sift.check('race_rows', true)")" = 0
}

seq_rows=$'7998|8098\n7999|7999\n8000|8000'
agg_rows=$(sql race "SELECT count(*), sum(i + CASE WHEN i % 3 = 0 THEN 100 ELSE 0 END)
	FROM generate_series(1, 10000) i WHERE i NOT BETWEEN 8001 AND 8003") || bail "aggregate oracle"

run_race visibility SIFT_F2_GATE_LOCATE_VISIBLE '42|142|2' "SET enable_seqscan = off" "SELECT id, v, k FROM race_rows WHERE id = 42"
run_race point SIFT_F2_GATE_CD_FETCH '42|142|2' "BEGIN ISOLATION LEVEL REPEATABLE READ" "SET enable_seqscan = off" \
	"SELECT id, v, k FROM race_rows WHERE id = 42" "COMMIT"
run_race bitmap SIFT_F2_GATE_BITMAP_VIEW "$seq_rows" "BEGIN ISOLATION LEVEL SERIALIZABLE" \
	"SET enable_seqscan = off" "SET enable_indexscan = off" "SET enable_indexonlyscan = off" \
	"SELECT id, v FROM race_rows WHERE id BETWEEN 7998 AND 8003 ORDER BY id" "COMMIT"
run_race update SIFT_F2_GATE_LOCKED_FETCH '42|143' "BEGIN" "UPDATE race_rows SET v = v + 1 WHERE id = 42 RETURNING id, v" "COMMIT"
check "the locked update is visible after commit" test "$(row_value)" = '42|143'
sql race "VACUUM (FREEZE) race_rows" >/dev/null || bail "compact the committed update"
check "the locked update is visible after vacuum" test "$(row_value)" = '42|143'
run_race sequential SIFT_F2_GATE_SCAN_VIEW "$seq_rows" "BEGIN ISOLATION LEVEL REPEATABLE READ" "SET sift.enable_agg = off" \
	"SET enable_indexscan = off" "SET enable_indexonlyscan = off" "SET enable_bitmapscan = off" \
	"SELECT id, v FROM race_rows WHERE id BETWEEN 7998 AND 8003 ORDER BY id" "COMMIT"
run_race aggregate SIFT_F2_GATE_SCAN_VIEW "$agg_rows" "BEGIN ISOLATION LEVEL SERIALIZABLE" "SET sift.agg_force = on" \
	"SELECT count(*), sum(v) FROM race_rows" "COMMIT"
run_race lock SIFT_F2_GATE_ROW_STATE '42|142' "BEGIN ISOLATION LEVEL SERIALIZABLE" "SET enable_seqscan = off" \
	"SELECT id, v FROM race_rows WHERE id = 42 FOR UPDATE" "COMMIT"
run_race 'indexed lock' SIFT_F2_GATE_CD_WRITERS '42|144' "SET enable_seqscan = off" "SET sift.backend_cache_kb = 0" \
	"SELECT id, v FROM race_rows WHERE id = 42 FOR UPDATE"
cached_lock="SELECT id, v FROM race_rows WHERE id = 42 FOR UPDATE"
run_race 'cold cached indexed lock' SIFT_F2_GATE_CD_LOG $'42|144\nt' "SET enable_seqscan = off" "SET sift.backend_cache_kb = 32768" \
	"$cached_lock" "SELECT sift._test_chain_cache_pages() > 0"
run_race 'warm cached indexed lock' SIFT_F2_GATE_CD_LOG $'42|144\n42|144\nt' "RESET sift.test_phase_gate" \
	"SET enable_seqscan = off" "SET sift.backend_cache_kb = 32768" "$cached_lock" \
	"CREATE TEMP TABLE cache_warm AS SELECT sift._test_chain_cache_pages() AS pages" \
	"SET sift.test_phase_gate = $G" "$cached_lock" \
	"SELECT pages > 0 AND pages = sift._test_chain_cache_pages() FROM cache_warm"

sql race <<'SQL' >/dev/null || bail "delete fold fixture setup failed"
DROP TABLE race_rows;
CREATE TABLE race_rows (id int PRIMARY KEY, v int, k int) USING sift_table;
INSERT INTO race_rows SELECT i, i, i % 10 FROM generate_series(1, 10000) i;
VACUUM (FREEZE) race_rows;
DELETE FROM race_rows WHERE id = 8001;
SQL
old=$(gen) || bail "read the generation before the delete fold"
check "point fetch starts with a pending delete" test "$(pending)" = 'recs=1 pages=1'
tap_tx_hold race gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_POINT_DELETE))))"
sql race "SET sift.test_phase_gate = $G" "SET enable_seqscan = off" \
	"SELECT id FROM race_rows WHERE id = 8001" >"$reader_log" 2>&1 &
reader=$!
tap_tx_wait_blocked race || bail "point delete gate: $(cat "$reader_log")"
sql race "VACUUM (INDEX_CLEANUP OFF) race_rows" >/dev/null || bail "fold the pending delete"
check "point fetch resumes after the pending delete folds" test "$(pending)" = 'recs=0 pages=0'
check "the delete fold preserves the part generation" test "$(gen)" = "$old"
tap_tx_release gate
check "the point fetch completes after folding" wait "$reader"
check "the point fetch excludes the deleted row" test ! -s "$reader_log"
[[ ! -s $reader_log ]] || diag "$(cat "$reader_log")"

sql race "CREATE FUNCTION race_locate(regclass, tid) RETURNS bool AS 'pg_sift', 'sift_test_f2_locate_ref' LANGUAGE C STRICT" \
	"CREATE FUNCTION race_wait_meta_cleanup(regclass) RETURNS bool AS 'pg_sift', 'sift_test_f2_wait_meta_cleanup' LANGUAGE C STRICT" \
	>/dev/null || bail "install refcount probes"
tid=$(sql race "SELECT ctid FROM race_rows WHERE id = 42") || bail "find the published TID"
locate_probes race
for n in 0 1 4 16; do
	locate_hold race SIFT_F2_GATE_LOCATE_PUBLISHED "$reader_log"
	sql race "SET sift.test_phase_gate = $G" "SET client_min_messages = DEBUG1" \
		"SELECT race_locate('race_rows', '(9999,1)')" "SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins('race_rows')" >"$reader_log" 2>&1 &
	reader=$!
	locate_publish race race_rows "$n" "$reader_log"
	wait "$reader" || bail "miss: $(tail -20 "$reader_log")"
	locate_check "$reader_log" "absent TID $n" 0
	check "absent TID $n stays absent" grep -qx f "$reader_log"
	for gate_name in SIFT_F2_GATE_LOCATE_VISIBLE SIFT_F2_GATE_ROW_STATE; do
		lock=""
		[[ $gate_name != SIFT_F2_GATE_ROW_STATE ]] || lock="FOR UPDATE"
		locate_hold race "$gate_name" "$reader_log"
		sql race "SET sift.test_phase_gate = $G" "SET client_min_messages = DEBUG1" "SET enable_seqscan = off" \
			"SELECT id, v FROM race_rows WHERE id = 42 $lock" "SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins('race_rows')" >"$reader_log" 2>&1 &
		reader=$!
		locate_publish race race_rows "$n" "$reader_log"
		wait "$reader" || bail "fetch: $(tail -20 "$reader_log")"
		locate_check "$reader_log" "$gate_name $n" 1 1
		check "$gate_name $n returns the row once" test "$(grep -E '^[0-9]+[|]' "$reader_log")" = '42|42'
	done
done

locate_cancel race race_rows SIFT_F2_GATE_LOCATE_VISIBLE "SELECT id, v FROM race_rows WHERE id = 42" '42|42'
locate_cancel race race_rows SIFT_F2_GATE_ROW_STATE "$cached_lock" '42|42'
locate_cancel race race_rows SIFT_F2_GATE_LOCATE_PUBLISHED "SELECT race_locate('race_rows', '(9999,1)')" f

sess_open race canceled
sess_say canceled "SET application_name = 'cancel_locate'; SET sift.backend_cache_kb = 32768;"
sess_say canceled "SELECT race_locate('race_rows', '$tid'), locate_refs();"
wait_for "grep -qx 't|0' '$(dir race)/canceled.out'" 60 || bail "warm the granule cache"
tap_tx_hold race gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_LOCATE_META))))"
sess_say canceled "\\set VERBOSITY verbose"
sess_say canceled "SET sift.test_phase_gate = $G; SELECT race_locate('race_rows', '$tid');"
tap_tx_wait_blocked race || bail "post-lookup metapage gate"
sess_open race cleaner
sess_say cleaner "SET application_name = 'race_meta_cleanup'; SET statement_timeout = '65s'; SELECT race_wait_meta_cleanup('race_rows');"
meta_wait() { sql race "SELECT wait_event_type || '/' || wait_event FROM pg_stat_activity WHERE application_name = 'race_meta_cleanup'"; }
wait_for '[[ $(meta_wait) == BufferPin/BufferPin ]]' 60
check "PostgreSQL reports BufferPin/BufferPin on the pinned metapage" test "$(meta_wait)" = BufferPin/BufferPin
check "cancel the backend holding the located granule" test "$(sql race "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'cancel_locate'")" = t
wait_for "grep -q '57014: canceling statement due to user request' '$(dir race)/canceled.out'" 60 || bail "metapage read did not cancel"
wait_for "grep -qx t '$(dir race)/cleaner.out'" 60 || bail "metapage pin survived cancellation"
check "the canceled lookup releases the metapage pin before the gate opens" test "$(cat "$(dir race)/cleaner.out")" = t
sess_close cleaner
tap_tx_release gate
sess_say canceled "RESET sift.test_phase_gate; SELECT locate_refs();"
sess_close canceled
check "the canceled lookup leaves no extra granule cache references" test "$(tail -n 1 "$(dir race)/canceled.out")" = 0

finish
