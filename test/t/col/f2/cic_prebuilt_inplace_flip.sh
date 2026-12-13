#!/usr/bin/env bash
# Fast (<10s) deterministic regression gate for:
#   1. Zero-copy in-place PREBUILT -> ACTIVE flip in fast_flip_write() (serial & parallel CIC):
#      same header_blk & meta_gen, 0 spans/bytes copied, 0 fsm_free bloat, no Layer B size jump,
#      clean sift.check + sift.col_scope_verify + 0 EXCEPT ALL diffs vs SeqScan.
#   2. Immediate crash (pg_ctl -m immediate) & WAL recovery right after zero-copy in-place flip
#      (before checkpoint): clean sift.check + sift.col_scope_verify + SeqScan parity.
#   3. Patched CIC (concurrent pair-table DML between Phase 1 and Phase 2): falls back to
#      copy/patch path, passes sift.check + sift.col_scope_verify + SeqScan parity, and reclaims
#      trailing free space from the replaced PREBUILT summary back to the OS.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 27
node_init cf 0 "autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_create_format1 = off"
node_start cf || bail "start failed"
D=$(dir cf)

sql cf "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION _fast_flip_stats(reset bool, OUT flips int8, OUT spans_copied int8, OUT bytes_copied int8) RETURNS record AS 'pg_sift', 'sift_test_f2_fast_flip_stats' LANGUAGE C STRICT" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 96 FROM generate_series(1, 2400) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING" \
	"CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, region_id int NOT NULL, event_date timestamptz NOT NULL, metrics int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + (i * 7919) % 2400, 1 + (i % 12), timestamptz '2025-01-01' + ((i % 400) * interval '1 day') + ((i % 1440) * interval '1 minute'), i % 1000 FROM generate_series(1, 48000) i" \
	"VACUUM (FREEZE, ANALYZE) facts, entity_groups" >/dev/null || bail "setup failed"

gate_waiting() {
	[[ $(sql cf "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = x'51F7'::int AND objid = $1 AND objsubid = 2 AND NOT granted") -ge 1 ]]
}

# Compare scoped aggregate output vs SeqScan via symmetric EXCEPT ALL (returns 0 on exact match).
except_all_diffs() {
	local idx=$1
	sql cf "CREATE TEMP TABLE _s_ans AS
			SELECT g.group_id, count(*) AS cnt, sum(f.metrics) AS sm
			FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
			WHERE g.group_id BETWEEN 1 AND 32
			GROUP BY 1;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;
		CREATE TEMP TABLE _h_ans AS
			SELECT g.group_id, count(*) AS cnt, sum(f.metrics) AS sm
			FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
			WHERE g.group_id BETWEEN 1 AND 32
			GROUP BY 1;
		SELECT (SELECT count(*) FROM (TABLE _s_ans EXCEPT ALL TABLE _h_ans) d1)
		     + (SELECT count(*) FROM (TABLE _h_ans EXCEPT ALL TABLE _s_ans) d2);" | tail -n 1
}

# Capture (rel_size|scope_bytes|fsm_free_bytes|flags|header_blk|meta_gen) for a scoped index.
idx_metrics() {
	local idx=$1
	sql cf "SELECT pg_relation_size('$idx')
		|| '|' || coalesce((SELECT sum(bytes) FROM sift.index_size_breakdown('$idx') WHERE category LIKE 'scope%'), 0)
		|| '|' || coalesce((SELECT bytes FROM sift.index_size_breakdown('$idx') WHERE category = 'fsm_free'), 0)
		|| '|' || coalesce((SELECT flags || '|' || header_blk || '|' || meta_gen FROM sift._test_f2_scope_dir('$idx') WHERE scope_ord = 0), '0|0|0')"
}

# --- Test 1: Zero-change CIC (serial, max_parallel_maintenance_workers = 0) ---
sess_open cf g1
sess_say g1 "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'g1_locked';"
wait_for "grep -qx g1_locked '$D/g1.out'" 20 || bail "g1 lock failed"

sess_open cf cic1
sess_say cic1 "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"SET maintenance_work_mem = '4MB'; SET max_parallel_maintenance_workers = 0;" \
	"SELECT (_fast_flip_stats(true)).flips >= 0;" \
	"CREATE INDEX CONCURRENTLY facts_cic_ser ON facts USING sift_col (id, entity_id, region_id, event_date, metrics) WITH (key_order = 'entity_id, id', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');" \
	"SELECT 'FLIP1:' || flips || '|' || spans_copied || '|' || bytes_copied FROM _fast_flip_stats(true);" \
	"SELECT 'cic1_done';"

wait_for "gate_waiting 20" 30 || bail "cic1 did not reach gate 20"
IFS='|' read -r pre1_sz pre1_scope pre1_free pre1_flags pre1_hblk pre1_gen <<<"$(idx_metrics facts_cic_ser)"
diag "serial pre-flip: rel_size=$pre1_sz scope_meta=$pre1_scope fsm_free=$pre1_free flags=$pre1_flags header_blk=$pre1_hblk meta_gen=$pre1_gen"

sess_say g1 "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'g1_unlocked';"
wait_for "grep -qx g1_unlocked '$D/g1.out'" 20 || bail "g1 unlock failed"
sess_close g1

wait_for "grep -qx cic1_done '$D/cic1.out'" 30 || bail "cic1 did not finish: $(tail -20 "$D/cic1.out")"
FLIP1=$(sed -n 's/^FLIP1://p' "$D/cic1.out" | tail -n 1)
sess_close cic1

IFS='|' read -r post1_sz post1_scope post1_free post1_flags post1_hblk post1_gen <<<"$(idx_metrics facts_cic_ser)"
diag "serial post-flip: rel_size=$post1_sz scope_meta=$post1_scope fsm_free=$post1_free flags=$post1_flags header_blk=$post1_hblk meta_gen=$post1_gen flip=$FLIP1"

check "serial: PREBUILT summary is multi-page data stream (scope_meta=$pre1_scope >= 32768, flags=$pre1_flags)" \
	test "$pre1_scope" -ge 32768 -a "$pre1_flags" = "2"
check "serial: zero-copy fast-flip stats (flips=1, spans=0, bytes=0; got $FLIP1)" \
	test "$FLIP1" = "1|0|0"
check "serial: in-place flip kept exact header_blk & meta_gen ($pre1_hblk/$pre1_gen -> $post1_hblk/$post1_gen, flags=$post1_flags)" \
	test "$post1_flags" = "1" -a "$post1_hblk" = "$pre1_hblk" -a "$post1_gen" = "$pre1_gen"
check "serial: fsm_free did not grow by Layer B ($pre1_free -> $post1_free, delta <= 16384)" \
	test $((post1_free - pre1_free)) -le 16384
check "serial: pg_relation_size did not jump by Layer B ($pre1_sz -> $post1_sz, delta <= 16384)" \
	test $((post1_sz - pre1_sz)) -le 16384
check "serial: sift.check(facts_cic_ser, true) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.check('facts_cic_ser', true, 50)")" = "0"
check "serial: sift.col_scope_verify(facts_cic_ser, 12) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.col_scope_verify('facts_cic_ser', 12)")" = "0"
check "serial: 0 EXCEPT ALL diffs vs SeqScan" \
	test "$(except_all_diffs facts_cic_ser)" = "0"

# --- Test 2: Zero-change CIC (parallel, max_parallel_maintenance_workers = 2) ---
sess_open cf g2
sess_say g2 "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'g2_locked';"
wait_for "grep -qx g2_locked '$D/g2.out'" 20 || bail "g2 lock failed"

sess_open cf cic2
sess_say cic2 "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"SET maintenance_work_mem = '4MB'; SET max_parallel_maintenance_workers = 2;" \
	"SELECT (_fast_flip_stats(true)).flips >= 0;" \
	"CREATE INDEX CONCURRENTLY facts_cic_par ON facts USING sift_col (id, entity_id, region_id, event_date, metrics) WITH (key_order = 'entity_id, id', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');" \
	"SELECT 'FLIP2:' || flips || '|' || spans_copied || '|' || bytes_copied FROM _fast_flip_stats(true);" \
	"SELECT 'cic2_done';"

wait_for "gate_waiting 20" 30 || bail "cic2 did not reach gate 20"
IFS='|' read -r pre2_sz pre2_scope pre2_free pre2_flags pre2_hblk pre2_gen <<<"$(idx_metrics facts_cic_par)"
diag "parallel pre-flip: rel_size=$pre2_sz scope_meta=$pre2_scope fsm_free=$pre2_free flags=$pre2_flags header_blk=$pre2_hblk meta_gen=$pre2_gen"

sess_say g2 "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'g2_unlocked';"
wait_for "grep -qx g2_unlocked '$D/g2.out'" 20 || bail "g2 unlock failed"
sess_close g2

wait_for "grep -qx cic2_done '$D/cic2.out'" 30 || bail "cic2 did not finish: $(tail -20 "$D/cic2.out")"
FLIP2=$(sed -n 's/^FLIP2://p' "$D/cic2.out" | tail -n 1)
sess_close cic2

IFS='|' read -r post2_sz post2_scope post2_free post2_flags post2_hblk post2_gen <<<"$(idx_metrics facts_cic_par)"
diag "parallel post-flip: rel_size=$post2_sz scope_meta=$post2_scope fsm_free=$post2_free flags=$post2_flags header_blk=$post2_hblk meta_gen=$post2_gen flip=$FLIP2"

check "parallel: PREBUILT summary is multi-page data stream (scope_meta=$pre2_scope >= 32768, flags=$pre2_flags)" \
	test "$pre2_scope" -ge 32768 -a "$pre2_flags" = "2"
check "parallel: zero-copy fast-flip stats (flips=1, spans=0, bytes=0; got $FLIP2)" \
	test "$FLIP2" = "1|0|0"
check "parallel: in-place flip kept exact header_blk & meta_gen ($pre2_hblk/$pre2_gen -> $post2_hblk/$post2_gen, flags=$post2_flags)" \
	test "$post2_flags" = "1" -a "$post2_hblk" = "$pre2_hblk" -a "$post2_gen" = "$pre2_gen"
check "parallel: fsm_free did not grow by Layer B ($pre2_free -> $post2_free, delta <= 16384)" \
	test $((post2_free - pre2_free)) -le 16384
check "parallel: pg_relation_size did not jump by Layer B ($pre2_sz -> $post2_sz, delta <= 16384)" \
	test $((post2_sz - pre2_sz)) -le 16384
check "parallel: sift.check(facts_cic_par, true) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.check('facts_cic_par', true, 50)")" = "0"
check "parallel: sift.col_scope_verify(facts_cic_par, 12) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.col_scope_verify('facts_cic_par', 12)")" = "0"
check "parallel: 0 EXCEPT ALL diffs vs SeqScan" \
	test "$(except_all_diffs facts_cic_par)" = "0"

# --- Test 3: Immediate crash (pg_ctl -m immediate) & WAL recovery BEFORE checkpoint ---
pg_ctl -D "$D/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start cf || bail "restart after immediate crash failed"

check "post-crash: serial sift.check(facts_cic_ser, true) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.check('facts_cic_ser', true, 50)")" = "0"
check "post-crash: serial sift.col_scope_verify(facts_cic_ser, 12) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.col_scope_verify('facts_cic_ser', 12)")" = "0"
check "post-crash: serial 0 EXCEPT ALL diffs vs SeqScan" \
	test "$(except_all_diffs facts_cic_ser)" = "0"
check "post-crash: parallel sift.check(facts_cic_par, true) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.check('facts_cic_par', true, 50)")" = "0"
check "post-crash: parallel sift.col_scope_verify(facts_cic_par, 12) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.col_scope_verify('facts_cic_par', 12)")" = "0"
check "post-crash: parallel 0 EXCEPT ALL diffs vs SeqScan" \
	test "$(except_all_diffs facts_cic_par)" = "0"

# --- Test 4: Patched CIC (concurrent pair-table DML at gate 20) + trailing free-space reclamation ---
sess_open cf g3
sess_say g3 "SELECT pg_advisory_lock(x'51F7'::int, 20); SELECT 'g3_locked';"
wait_for "grep -qx g3_locked '$D/g3.out'" 20 || bail "g3 lock failed"

sess_open cf cic3
sess_say cic3 "SET sift.test_create_format1 = off; SET sift.test_build_gate = on;" \
	"SET maintenance_work_mem = '4MB'; SET max_parallel_maintenance_workers = 0;" \
	"CREATE INDEX CONCURRENTLY facts_cic_patch ON facts USING sift_col (id, entity_id, region_id, event_date, metrics) WITH (key_order = 'entity_id, id', track_changes = 'ctid', scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');" \
	"SELECT 'PREBUILT3:' || substring(sift._test_f2_scope_info('facts_cic_patch', 0) FROM 'prebuilt=[0-9/]+');" \
	"SELECT 'cic3_done';"

wait_for "gate_waiting 20" 30 || bail "cic3 did not reach gate 20"
IFS='|' read -r pre3_sz pre3_scope pre3_free pre3_flags pre3_hblk pre3_gen <<<"$(idx_metrics facts_cic_patch)"
diag "patched pre-validate: rel_size=$pre3_sz scope_meta=$pre3_scope fsm_free=$pre3_free flags=$pre3_flags header_blk=$pre3_hblk meta_gen=$pre3_gen"

# Concurrent pair-table & fact-table DML between Phase 1 and Phase 2 forces scope patch/rewrite.
sql cf "INSERT INTO entity_groups VALUES (2401, 1), (2402, 2), (2403, 3) ON CONFLICT DO NOTHING" \
	"INSERT INTO facts SELECT 50000 + g, 2401 + (g % 3), 1 + (g % 12), timestamptz '2026-06-01' + g * interval '5 minutes', g * 10 FROM generate_series(1, 200) g" >/dev/null || bail "concurrent DML failed"

sess_say g3 "SELECT pg_advisory_unlock(x'51F7'::int, 20); SELECT 'g3_unlocked';"
wait_for "grep -qx g3_unlocked '$D/g3.out'" 20 || bail "g3 unlock failed"
sess_close g3

wait_for "grep -qx cic3_done '$D/cic3.out'" 30 || bail "cic3 did not finish: $(tail -20 "$D/cic3.out")"
PREBUILT3=$(sed -n 's/^PREBUILT3://p' "$D/cic3.out" | tail -n 1)
sess_close cic3

# Background maintenance (SLAB_FLUSH -> SCOPE_REFRESH / deferred TAIL_SHRINK) can overlap or follow CIC validation.
wait_for "[[ \$(sql cf \"SELECT (SELECT pending FROM sift._test_maint_stats()) = 0 AND NOT EXISTS (SELECT 1 FROM pg_stat_activity WHERE backend_type LIKE 'sift %')\") == t ]]" 30 \
	|| bail "async maintenance did not settle after patched CIC"
wait_stable cf "SELECT coalesce((SELECT bytes FROM sift.index_size_breakdown('facts_cic_patch') WHERE category = 'fsm_free'), 0)::text || '|' || coalesce((SELECT meta_gen::text FROM sift._test_f2_scope_dir('facts_cic_patch') WHERE scope_ord = 0), '0')" 30 \
	|| bail "facts_cic_patch did not stabilize after patched CIC"

IFS='|' read -r post3_sz post3_scope post3_free post3_flags post3_hblk post3_gen <<<"$(idx_metrics facts_cic_patch)"
diag "patched post-validate: rel_size=$post3_sz scope_meta=$post3_scope fsm_free=$post3_free flags=$post3_flags header_blk=$post3_hblk meta_gen=$post3_gen prebuilt=$PREBUILT3"

check "patched: scope summary was patched/replaced (meta_gen $pre3_gen -> $post3_gen, $PREBUILT3)" \
	test "$post3_flags" = "1" -a "$post3_gen" != "$pre3_gen" -a "$PREBUILT3" = "prebuilt=0/1/0"
check "patched: trailing free space from old PREBUILT summary was reclaimed (fsm_free=$post3_free < scope_meta=$pre3_scope)" \
	test "$post3_free" -lt "$pre3_scope"
check "patched: sift.check(facts_cic_patch, true) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.check('facts_cic_patch', true, 50)")" = "0"
check "patched: sift.col_scope_verify(facts_cic_patch, 12) = 0" \
	test "$(sql cf "SELECT count(*) FROM sift.col_scope_verify('facts_cic_patch', 12)")" = "0"
check "patched: 0 EXCEPT ALL diffs vs SeqScan" \
	test "$(except_all_diffs facts_cic_patch)" = "0"

finish
