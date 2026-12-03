#!/usr/bin/env bash
# tap: pooled
# Fast (<10s) CIC lifecycle regression test covering:
#   1. pack_tails / tail_shrink / swept_start run BEFORE fact-table ShareRowExclusiveLock
#      (verified at build gate 8 while concurrent DML on facts runs freely without blocking).
#   2. Small concurrent L0 slab inserts during CIC Phase 2 validation do NOT force a slab flush
#      (sift_f2_settled_manifest defers within overlay cap -> Phase 2 still fast-flips, and
#      queries serve the concurrent L0 rows via overlay with 100% SeqScan parity).
#   3. SIFT_MK_TRACK_SEAL waits past the 60s timeout (returns 'busy') while a CIC backend still
#      holds ShareUpdateExclusiveLock on the index, and returns 'done' on an abandoned invalid index.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 11
node_init cl 0 "autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_create_format1 = off"
node_start cl || bail "start failed"
D=$(dir cl)

sql cl "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION _swept_start(regclass) RETURNS int8 AS 'pg_sift', 'sift_test_f2_swept_start' LANGUAGE C STRICT" \
	"CREATE FUNCTION _track_seal_step(regclass, int8) RETURNS text AS 'pg_sift', 'sift_test_f2_track_seal_step' LANGUAGE C STRICT" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + (e * 17) % 16 FROM generate_series(1, 200) e" \
	"CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, metrics int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i * 7919) % 200, timestamptz '2026-01-01' + i * interval '3 minutes', i % 500 FROM generate_series(1, 20000) i" \
	"VACUUM (FREEZE, ANALYZE) facts, entity_groups" >/dev/null || bail "setup failed"

gate_waiting() {
	[[ $(sql cl "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND objsubid = 2 AND NOT granted") -ge 1 ]]
}

# Hold gates 8 (before track_changes install) and 20 (before Phase 2 scope_validated).
sess_open cl gates
sess_say gates "SELECT pg_advisory_lock(x'51F7'::int, 8), pg_advisory_lock(x'51F7'::int, 20); SELECT 'gates_locked';"
wait_for "grep -qx gates_locked '$D/gates.out'" 20 || bail "gates lock failed"

sess_open cl cic
sess_say cic "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"SET maintenance_work_mem = '2MB'; SET max_parallel_maintenance_workers = 0;" \
	"SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL;" \
	"CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metrics) WITH (key_order = 'entity_id, id', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');" \
	"SELECT 'STATS:' || last_mode || '|' || parts || '|' || dirty || '|' || \"full\" FROM sift._test_f2_scope_build_stats(true);" \
	"SELECT 'PREBUILT:' || substring(sift._test_f2_scope_info('facts_cic', 0) FROM 'prebuilt=[0-9/]+');" \
	"SELECT 'cic_done';"

# --- Part 1: At gate 8 (BEFORE sift_f2_track_install) ---
wait_for "gate_waiting 8" 30 || bail "cic did not reach gate 8"

# No ShareRowExclusiveLock on facts yet, and concurrent DML runs immediately without blocking.
sre_count=$(sql cl "SELECT count(*) FROM pg_locks WHERE relation = 'facts'::regclass AND mode = 'ShareRowExclusiveLock'")
check "no ShareRowExclusiveLock on facts at gate 8 before track_install (got $sre_count)" test "$sre_count" = "0"

dml_ok=$(sql cl "SET lock_timeout = '2s'" "INSERT INTO facts VALUES (90001, 1, timestamptz '2026-06-01', 10); DELETE FROM facts WHERE id = 90001; SELECT 'ok'" | tail -n 1)  # timeout-ok: concurrent DML must not wait for CIC before track_install; the lock_timeout makes a wait an error
check "concurrent DML on facts succeeds without blocking before track_install" test "$dml_ok" = "ok"

# Release gate 8; wait for gate 20 (Phase 1 committed, Phase 2 before scope_validated).
sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 8); SELECT 'gate8_unlocked';"
wait_for "grep -qx gate8_unlocked '$D/gates.out'" 20 || bail "gate 8 unlock failed"

# --- Part 2: At gate 20 (Phase 2: index indisready=t, indisvalid=f, CIC holds ShareUpdateExclusiveLock) ---
wait_for "gate_waiting 20" 30 || bail "cic did not reach gate 20"

# swept_start was initialized on fresh build (visible after Phase 1 commit).
swept_val=$(sql cl "SELECT _swept_start('facts_cic')")
check "fresh CIC index initialized swept_start != 0 (got $swept_val)" test "$swept_val" != "0"

# SIFT_MK_TRACK_SEAL must NOT drop the job past 60s timeout while CIC holds ShareUpdateExclusiveLock!
seal_step=$(sql cl "SELECT _track_seal_step('facts_cic', 120)")
check "TRACK_SEAL returns busy past 60s timeout while CIC holds ShareUpdateExclusiveLock (got $seal_step)" test "$seal_step" = "busy"

# Insert 50 small concurrent L0 rows while paused at gate 20 (into l0_slab_blk).
# Phase 2 validation must NOT force slab flush -> fast_flip still runs, overlay serves the 50 rows.
sql cl "INSERT INTO facts SELECT 50000 + g, 1 + (g % 16), timestamptz '2026-05-01' + g * interval '1 minute', 77 FROM generate_series(1, 50) g" >/dev/null || bail "concurrent slab insert failed"

sess_say gates "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'gate20_unlocked';"
wait_for "grep -qx gate20_unlocked '$D/gates.out'" 20 || bail "gate 20 unlock failed"
sess_close gates

wait_for "grep -qx cic_done '$D/cic.out'" 30 || bail "cic did not finish: $(tail -20 "$D/cic.out")"
STATS_LINE=$(sed -n 's/^STATS://p' "$D/cic.out" | tail -n 1)
PREBUILT_LINE=$(sed -n 's/^PREBUILT://p' "$D/cic.out" | tail -n 1)
sess_close cic

check "0-pair-change CIC with small concurrent L0 slab triggers fast_flip ($STATS_LINE)" test "$STATS_LINE" = "fast_flip|0|0|0"
check "prebuilt counter records flipped=1/0/0 ($PREBUILT_LINE)" test "$PREBUILT_LINE" = "prebuilt=1/0/0"

# Verify scoped aggregate query parity (including the 50 concurrent slab rows via overlay!).
scope_ans=$(sql cl "SET sift.enable_agg = on; SET sift.agg_force = on;" \
	"SELECT g.group_id, count(*), sum(f.metrics) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1, 2, 3) GROUP BY 1 ORDER BY 1")
heap_ans=$(sql cl "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off;" \
	"SELECT g.group_id, count(*), sum(f.metrics) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1, 2, 3) GROUP BY 1 ORDER BY 1")
check "scoped aggregate with deferred L0 slab matches heap 100%" test "$scope_ans" = "$heap_ans" -a -n "$heap_ans"

check "sift.check(heapallindexed => true) reports 0 problems" test "$(sql cl "SELECT count(*) FROM sift.check('facts_cic', true, 50)")" = "0"

# Verify TRACK_SEAL seals online after CIC completes.
wait_for "[[ \$(sql cl \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic')\") == t ]]" 20
check "CIC index seals DELETES_HEARD online via TRACK_SEAL" \
	test "$(sql cl "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic')")" = "t"

# --- Part 3: Truly abandoned invalid index (aborted CIC, no lock held) ---
# Cancel a CIC at gate 20 so it leaves an indisready=true, indisvalid=false invalid index with no holder.
sess_open cl g2
sess_say g2 "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'g2_locked';"
wait_for "grep -qx g2_locked '$D/g2.out'" 20 || bail "g2 lock failed"

sess_open cl cic2
sess_say cic2 "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"CREATE INDEX CONCURRENTLY facts_abandoned ON facts USING sift_col (id, entity_id) WITH (track_changes = 'ctid');"
wait_for "gate_waiting 20" 30 || bail "cic2 did not reach gate 20"
cic2_pid=$(sql cl "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = 20 AND objsubid = 2 AND NOT granted LIMIT 1")
sql cl "SELECT pg_cancel_backend($cic2_pid)" >/dev/null
sess_say g2 "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'g2_unlocked';"
wait_for "grep -qx g2_unlocked '$D/g2.out'" 20 || bail "g2 unlock failed"
sess_close g2
sess_close cic2

# Wait until cancelled CIC releases its locks.
wait_for "[[ \$(sql cl \"SELECT count(*) FROM pg_locks WHERE relation = 'facts_abandoned'::regclass AND mode = 'ShareUpdateExclusiveLock'\") == 0 ]]" 10 || bail "abandoned lock stuck"
abandoned_state=$(sql cl "SELECT indisready::text || '|' || indisvalid::text FROM pg_index WHERE indexrelid = 'facts_abandoned'::regclass")
check "abandoned CIC left indisready=true, indisvalid=false ($abandoned_state)" test "$abandoned_state" = "true|false"

abandoned_step=$(sql cl "SELECT _track_seal_step('facts_abandoned', 120)")
check "TRACK_SEAL returns done past 60s timeout on abandoned invalid index (got $abandoned_step)" test "$abandoned_step" = "done"

finish
