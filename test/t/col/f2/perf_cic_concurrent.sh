#!/usr/bin/env bash
# tap: pooled
# Pillar 2 regression gate: phase-deterministic parallel CREATE INDEX CONCURRENTLY with scope,
# held REPEATABLE READ snapshot (!tupleIsAlive pending deletes), pre-trigger DELETE/UPDATE
# (caught by sift_heap_probe), post-trigger concurrent DML, and scope_validated verification.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init pcc 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0"
node_start pcc || bail "start failed"

sql pcc "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE EXTENSION pg_sift_helpers" \
	"CREATE TABLE dim_a (tenant_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (tenant_id, grp_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO dim_a SELECT t, 1 + (t - 1) / 10 FROM generate_series(1, 200) t" \
	"CREATE INDEX dim_a_journal ON dim_a USING sift_col (tenant_id, grp_id) WITH (track_changes = 'ctid')" \
	"VACUUM (FREEZE, ANALYZE) dim_a" \
	"CREATE TABLE events (id int PRIMARY KEY, tenant_id int NOT NULL, event_date date NOT NULL, status text NOT NULL, value_num float8 NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false, parallel_workers = 2, fillfactor = 75)" \
	"INSERT INTO events SELECT i, 1 + ((i - 1) * 773) % 200, date '2025-01-01' + (i % 120), (ARRAY['new', 'open', 'closed', 'paused'])[1 + i % 4], (i % 500) / 10.0, 'lbl-' || lpad(i::text, 6, '0') || '-' || repeat('a', 32) FROM generate_series(1, 30000) i" \
	"VACUUM (FREEZE, ANALYZE) events" >/dev/null || bail "setup failed"

HEAP_PAGES=$(sql pcc "SELECT pg_relation_size('events') / current_setting('block_size')::int")
D=$(dir pcc)

# 1. Hold an older REPEATABLE READ snapshot so deleted rows reach Phase 1 as !tupleIsAlive
#    and exercise WaitForOlderSnapshots during CIC validation.
sess_open pcc old
sess_say old "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM events WHERE tenant_id = 42; SELECT 'old_ready';"
wait_for "grep -qx old_ready '$D/old.out'" 30 || bail "old snapshot not ready"

# Pre-CIC delete while old snapshot is open (!tupleIsAlive rows in Phase 1).
sql pcc "DELETE FROM events WHERE id BETWEEN 1 AND 60" >/dev/null || bail "pre-cic delete failed"

# 2. Acquire advisory locks for build gates 8 (after Phase 1 before track_changes install)
#    and 20 (before validate_index finishes) so DML timing is 100% deterministic.
sess_open pcc gates
sess_say gates "SELECT pg_advisory_lock(x'51F7'::int, 8), pg_advisory_lock(x'51F7'::int, 20); SELECT 'gates_locked';"
wait_for "grep -qx gates_locked '$D/gates.out'" 30 || bail "gates lock failed"

# 3. Launch parallel CREATE INDEX CONCURRENTLY with scope + track_changes in session cic.
sess_open pcc cic
sess_say cic "SET sift.test_create_format1 = off; SET sift.async_maintenance = off;" \
	"SET maintenance_work_mem = '2MB'; SET max_parallel_maintenance_workers = 2; SET min_parallel_table_scan_size = 0;" \
	"SET sift.test_limits = 'f2_granule_rows=512'; SET sift.test_build_gate = on;" \
	"SELECT (sift._test_f2_probe_stats(true)).batches >= 0, (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL;" \
	"CREATE INDEX CONCURRENTLY events_cic_idx ON events USING sift_col (id, tenant_id, event_date, status, value_num, label) WITH (key_order = 'tenant_id, id', track_changes = 'ctid', scope = 'grp: tenant_id -> dim_a(tenant_id, grp_id)');" \
	"SELECT 'PROBE:' || vm_pages_read || '|' || heap_pages_read || '|' || batches || '|' || tids_offered || '|' || tids_vm_skipped || '|' || tids_probed || '|' || dead_found FROM sift._test_f2_probe_stats(true);" \
	"SELECT 'SCOPE:' || scope_validated_calls || '|' || last_mode FROM sift._test_f2_scope_build_stats(true);" \
	"SELECT 'cic_done';"

gate_waiting() {
	[[ $(sql pcc "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND objsubid = 2 AND NOT granted") -ge 1 ]]
}

# Wait for gate 8: Phase 1 scan committed, track_changes trigger NOT installed yet.
# Perform 200 DELETEs + 200 UPDATEs (pre-trigger writers invisible to track_changes -> must be caught by sift_heap_probe!).
wait_for "gate_waiting 8" 60 || bail "cic did not reach gate 8"
sql pcc \
	"DELETE FROM events WHERE id BETWEEN 1001 AND 1200" \
	"UPDATE events SET status = 'paused', value_num = value_num + 5.0 WHERE id BETWEEN 1201 AND 1300" \
	"UPDATE events SET tenant_id = CASE WHEN tenant_id < 200 THEN tenant_id + 1 ELSE 1 END WHERE id BETWEEN 1301 AND 1400" >/dev/null || bail "pre-trigger dml failed"
sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 8); SELECT 'gate8_unlocked';"
wait_for "grep -qx gate8_unlocked '$D/gates.out'" 30 || bail "gate 8 unlock failed"

# Wait for gate 20: track_changes installed; run concurrent post-trigger INSERT / UPDATE / DELETE.
wait_for "gate_waiting 20" 60 || bail "cic did not reach gate 20"
sql pcc \
	"INSERT INTO events SELECT 40000 + g, 1 + (g % 50), date '2025-06-01' + (g % 20), 'open', g * 1.5, 'post-ins-' || g FROM generate_series(1, 200) g" \
	"UPDATE events SET status = 'closed', value_num = value_num + 2.0 WHERE id BETWEEN 20001 AND 20100" \
	"DELETE FROM events WHERE id BETWEEN 20101 AND 20200" >/dev/null || bail "post-trigger dml failed"
sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'gate20_unlocked';"
wait_for "grep -qx gate20_unlocked '$D/gates.out'" 30 || bail "gate 20 unlock failed"
sess_close gates

# Release old REPEATABLE READ snapshot so CIC Phase 4 WaitForOlderSnapshots completes.
sess_say old "COMMIT;"
sess_close old

wait_for "grep -qx cic_done '$D/cic.out'" 60 || bail "cic did not finish: $(tail -20 "$D/cic.out")"
PROBE_LINE=$(sed -n 's/^PROBE://p' "$D/cic.out" | tail -n 1)
SCOPE_LINE=$(sed -n 's/^SCOPE://p' "$D/cic.out" | tail -n 1)
sess_close cic

IFS='|' read -r vm_pages heap_pages batches tids_off tids_skip tids_prob dead_found <<<"$PROBE_LINE"
IFS='|' read -r sc_val sc_mode <<<"$SCOPE_LINE"
diag "probe: vm_pages=$vm_pages heap_pages=$heap_pages/$HEAP_PAGES batches=$batches offered=$tids_off vm_skipped=$tids_skip probed=$tids_prob dead_found=$dead_found; scope: validated=$sc_val mode=$sc_mode"

check "CIC index is valid and ready" \
	test "$(sql pcc "SELECT indisvalid AND indisready FROM pg_index WHERE indexrelid = 'events_cic_idx'::regclass")" = "t"
check "sift_heap_probe caught >= 400 pre-trigger dead rows (got ${dead_found:-0})" \
	test "${dead_found:-0}" -ge 400
check "sift_heap_probe bounded heap_pages_read < half of heap (${heap_pages:-99999} < $((HEAP_PAGES / 2)))" \
	test "${heap_pages:-99999}" -lt $((HEAP_PAGES / 2))
check "sift_heap_probe skipped clean VM pages (vm_skipped=${tids_skip:-0} > 0)" \
	test "${tids_skip:-0}" -gt 0
check "scope_validated ran once during CIC (got ${sc_val:-0})" \
	test "${sc_val:-0}" -eq 1
check "scope has 0 dirty keys after CIC" \
	test "$(sql pcc "SELECT dirty_keys FROM sift.scope_stats('events_cic_idx')")" = "0"

check "parity: plain scan matches SeqScan" \
	test "$(sql pcc "SELECT sift_helpers.f2_same('SELECT id, tenant_id, status FROM events WHERE tenant_id = 42 ORDER BY id')")" = "same"
check "parity: pre-trigger deleted/updated range matches SeqScan" \
	test "$(sql pcc "SELECT sift_helpers.f2_same('SELECT id, tenant_id, status, value_num FROM events WHERE id BETWEEN 990 AND 1420 ORDER BY id')")" = "same"
check "parity: post-trigger inserted/updated/deleted rows match SeqScan" \
	test "$(sql pcc "SELECT sift_helpers.f2_same('SELECT id, status, value_num FROM events WHERE id BETWEEN 20000 AND 20220 OR id >= 40000 ORDER BY id')")" = "same"
check "parity: scoped aggregate join matches SeqScan" \
	test "$(sql pcc "SELECT sift_helpers.agg_check('SELECT d.grp_id, count(*) AS n, round(sum(e.value_num)::numeric, 2) AS s FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id GROUP BY d.grp_id')")" = "0"
check "sift.check(heapallindexed => true) reports 0 problems" \
	test "$(sql pcc "SELECT count(*) FROM sift.check('events_cic_idx', true)")" = "0"
check "keys invariant exact across partitions" \
	test "$(sql pcc "SELECT sift._test_f2_check_keys('events_cic_idx') ~ ' exact$'")" = "t"

sql pcc "VACUUM events" >/dev/null || bail "post-cic vacuum failed"
check "post-VACUUM parity preserved" \
	test "$(sql pcc "SELECT sift_helpers.agg_check('SELECT d.grp_id, count(*) AS n, round(sum(e.value_num)::numeric, 2) AS s FROM events e JOIN dim_a d ON d.tenant_id = e.tenant_id GROUP BY d.grp_id')")" = "0"
check "post-VACUUM sweep finds 0 orphan blocks" \
	test "$(sql pcc "SELECT sift._test_f2_sweep('events_cic_idx')")" = "0"

finish
