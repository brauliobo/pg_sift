#!/usr/bin/env bash
# Compaction bridges must stay pinned while a derived sift_scope build or
# REINDEX CONCURRENTLY is active so the newly built summary immediately serves
# queries from stored summaries even if a base partition compacted mid-build.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

. "$SIFT_REPO/test/t/col/f2/scope_cic_fixture.bash"

scope_compact_check() {
	local label=$1 where_extra=${2:-} result
	result=$(sql mem <<SQL
CREATE TEMP VIEW cuts AS SELECT count(*), sum(amount) AS total, sum(score) AS points
	FROM facts JOIN links USING (entity_id)
	WHERE active AND group_id = 1 AND deleted_at IS NULL $where_extra;
SET sift.agg_force = on;
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) TABLE cuts;
CREATE TEMP TABLE actual AS TABLE cuts;
SELECT 'answer', * FROM actual;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT 'matches', NOT EXISTS ((TABLE cuts EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE cuts));
SELECT 'clean', NOT EXISTS (SELECT FROM sift.check('facts_scope'));
SQL
	) || bail "$label query failed"
	diag "$(grep -E 'Scope Source|Summary Coverage|Stored Summaries Read|Fallback|^answer' <<<"$result")"
	check "$label reads stored summary" grep -q 'Scope Source: Stored summary' <<<"$result"
	check "$label consumes stored summary" grep -q 'Stored Summaries Read: 1$' <<<"$result"
	check "$label has no missing bridge fallback" bash -c '! grep -q "compacted summary part has no usable bridge" <<<"$1"' _ "$result"
	check "$label matches PostgreSQL oracle" grep -qx 'matches|t' <<<"$result"
	check "$label passes sift.check" grep -qx 'clean|t' <<<"$result"
}

done_testing
scope_fixture_init
scope_fixture_base many 8

gate=6300
lookup=$((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP)))
file=$(dir mem)/build.out

# Case 1: CREATE INDEX CONCURRENTLY with mid-build base compaction on partition 1.
# Flush 4 overlapping L0 parts into slice 1 before CIC starts so their xids are settled
# before CIC's snapshot (CIC's SIFT_SMETA_L2_ONLY snapshot names old_gen1 at level 2,
# and mid-build SIFT_MK_COMPACT_L2 compacts old_gen1 with the L0 parts).
for b in 1 2 3 4 5 6 7 8; do
	sql mem \
		"INSERT INTO facts SELECT i, i % 256, date '2025-01-01' + i % 7, i % 2, i % 3, i % 4, i % 5, i % 97, i % 23,
			jsonb_build_object('x', i % 10, 'y', i % 11), NULL, date '2025-01-01' FROM generate_series(1, 16) i" \
		"SELECT sift._test_f2_slab_flush('facts_base', 1, NULL)" >/dev/null || bail "pre-CIC flush $b failed"
done
old_gens1=$(sql mem "SELECT string_agg(part_gen::text, ',') FROM sift.parts('facts_base')") || bail "old_gens1"
old_cnt1=$(sql mem "SELECT count(*) FROM sift.parts('facts_base')") || bail "old_cnt1"
tap_tx_hold mem scan1 "SELECT pg_advisory_lock($lookup)"
sess_open mem build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "SET application_name = 'scope_build'; SET sift.test_phase_gate = $gate; SET sift.test_build_gate = on;"
sess_say build "$(scope_fixture_ddl 0 CONCURRENTLY)"
sess_say build '\echo state|:SQLSTATE'
scope_wait_gate 0 "$lookup" 1

sql mem \
	"SELECT sift._test_f2_claim_route('facts_base', 3, 1, NULL)" \
	"SELECT sift._test_f2_claim_route('facts_base', 11, 1, NULL)" >/dev/null || bail "mid-CIC base compaction failed"
new_cnt1=$(sql mem "SELECT count(*) FROM sift.parts('facts_base') WHERE part_gen IN ($old_gens1)") || bail "new_cnt1"
check "CIC mid-build compaction retired a base part_gen" test "$new_cnt1" -lt "$old_cnt1"

tap_tx_release scan1
sess_close build || bail "CIC build: $(tail "$file")"
grep -qx 'state|00000' "$file" || bail "CIC unexpected SQLSTATE: $(tail "$file")"
check "CIC published valid scope index" \
	test "$(sql mem "SELECT indisready AND indisvalid FROM pg_index WHERE indexrelid = 'facts_scope'::regclass")" = t
scope_compact_check "post-CIC full"
scope_compact_check "post-CIC filtered" "AND a = 1"

# Case 2: REINDEX INDEX CONCURRENTLY with mid-build base compaction + old-scope refresh.
sql mem "SELECT sift.maintain('facts_scope')" >/dev/null || bail "pre-RIC maintain failed"
for b in 1 2 3 4 5 6 7 8; do
	sql mem \
		"INSERT INTO facts SELECT 64 + i, i % 256, date '2025-01-01' + i % 7, i % 2, i % 3, i % 4, i % 5, i % 97, i % 23,
			jsonb_build_object('x', i % 10, 'y', i % 11), NULL, date '2025-01-02' FROM generate_series(1, 16) i" \
		"SELECT sift._test_f2_slab_flush('facts_base', 1, NULL)" >/dev/null || bail "pre-RIC flush $b failed"
done
old_gens2=$(sql mem "SELECT string_agg(part_gen::text, ',') FROM sift.parts('facts_base')") || bail "old_gens2"
old_cnt2=$(sql mem "SELECT count(*) FROM sift.parts('facts_base')") || bail "old_cnt2"
tap_tx_hold mem scan2 "SELECT pg_advisory_lock($lookup)"
sess_open mem build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "SET application_name = 'scope_build'; SET sift.test_phase_gate = $gate; SET sift.test_build_gate = on; SET max_parallel_maintenance_workers = 0; SET sift.test_limits = '$scope_limits';"
sess_say build "REINDEX INDEX CONCURRENTLY facts_scope;"
sess_say build '\echo state|:SQLSTATE'
scope_wait_gate 0 "$lookup" 1

sql mem \
	"SELECT sift._test_f2_claim_route('facts_base', 3, 1, NULL)" \
	"SELECT sift._test_f2_claim_route('facts_base', 11, 1, NULL)" \
	"SELECT sift.maintain('facts_scope')" >/dev/null || bail "mid-RIC base compaction + old-scope refresh failed"
check "RIC mid-build compaction retired a base part_gen" \
	test "$(sql mem "SELECT count(*) FROM sift.parts('facts_base') WHERE part_gen IN ($old_gens2)")" -lt "$old_cnt2"

tap_tx_release scan2
sess_close build || bail "RIC build: $(tail "$file")"
grep -qx 'state|00000' "$file" || bail "RIC unexpected SQLSTATE: $(tail "$file")"
check "RIC published valid scope index" \
	test "$(sql mem "SELECT indisready AND indisvalid FROM pg_index WHERE indexrelid = 'facts_scope'::regclass")" = t
scope_compact_check "post-RIC full"
scope_compact_check "post-RIC filtered" "AND a = 0"

# Case 3: Cancelled concurrent reindex releases its build pin cleanly.
tap_tx_hold mem scan3 "SELECT pg_advisory_lock($lookup)"
sess_open mem build
sess_say build '\set ON_ERROR_STOP off'
sess_say build "SET application_name = 'scope_build'; SET sift.test_phase_gate = $gate; SET sift.test_build_gate = on; SET max_parallel_maintenance_workers = 0; SET sift.test_limits = '$scope_limits';"
sess_say build "REINDEX INDEX CONCURRENTLY facts_scope;"
sess_say build '\echo state|:SQLSTATE'
scope_wait_gate 0 "$lookup" 1

cancel_pid=$(sql mem "SELECT pid FROM pg_stat_activity WHERE application_name = 'scope_build' LIMIT 1") || bail "cancel_pid"
[[ $(sql mem "SELECT pg_cancel_backend($cancel_pid)") == t ]] || bail "pg_cancel_backend failed"
wait_for "grep -q '^state|' '$file'" 60 || bail "cancel wait failed"
tap_tx_release scan3
sess_close build || bail "cancelled RIC close"
check "cancelled RIC reported query_canceled" grep -qx 'state|57014' "$file"
sql mem "DROP INDEX IF EXISTS facts_scope_ccnew" >/dev/null || bail "drop ccnew"
sql mem "SELECT sift.maintain('facts_scope')" >/dev/null || bail "post-cancel maintain"
scope_compact_check "post-cancel"

# Case 4: Non-concurrent CREATE INDEX in a savepoint exercises xact/subxact build-pin cleanup and visit counters.
visits_ok=$(sql mem <<SQL
SET sift.test_limits = '$scope_limits';
SET max_parallel_maintenance_workers = 0;
BEGIN;
SAVEPOINT sp;
CREATE INDEX facts_scope_sp ON facts USING sift_scope(entity_id, day)
	WITH (base = 'facts_base', pairs = 'links(entity_id, group_id) using links_active_pairs', dims = 'a, b, c, d',
	measures = 'amount, score, j.*: [6.0, 8.0]') WHERE deleted_at IS NULL;
ROLLBACK TO sp;
COMMIT;
SELECT sift._test_f2_claim_route('facts_base', 3, 1, NULL) \g /dev/null
SELECT count(*) = 7 AND bool_and(backend_visits >= 0) FROM sift._test_phases()
WHERE phase_id = 'scope.bridge.capture' AND unit = 'count' AND resource_id IN (
	'reap_dead_builds.visits', 'min_build_serial.visits', 'bridge_begin.visits',
	'build_exit_cb.visits', 'build_subxact_cb.visits', 'build_begin.visits', 'build_end.visits');
SQL
) || bail "visit check failed"
check "bridge build-pin phase visits registered" test "$visits_ok" = t

finish
