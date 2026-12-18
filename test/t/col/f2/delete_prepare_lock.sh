#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Lock-free delete prep for >= 64-row deletes: while a 65-row DELETE is paused inside
# lock-free remap/DV preparation (SIFT_F2_GATE_DEL_PREP), disjoint writers on the same
# partition (col_delta UPDATE, INSERT, and small DELETE) complete under lock_timeout='1s'
# without blocking, and the 65-row DELETE revalidates, retries on concurrent manifest
# change, and finishes with EXCEPT ALL parity and a clean sift.check().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

G=8100
G2=8200
plan 11
node_init dpl 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start dpl || bail "start failed"
D=$(dir dpl)

sql dpl <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (
	id bigint PRIMARY KEY,
	v int NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, g * 10, 'row_' || g FROM generate_series(1, 1000) g;
CREATE INDEX items_col ON items USING sift_col (id, v, payload)
	WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col');
SQL

waiting() {
	sql dpl "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'del_prep_worker' AND wait_event_type = 'Lock' AND wait_event = 'advisory'"
}

tap_tx_hold dpl gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_DEL_PREP))))"

sql dpl "SET application_name = 'del_prep_worker'" "SET sift.test_phase_gate = $G" \
	"DELETE FROM items WHERE id BETWEEN 1 AND 65" >"$D/del.out" 2>&1 &
DEL_PID=$!

check "65-row delete reaches lock-free prep gate" wait_for "[[ \$(waiting) == 1 ]]" 30

# Disjoint writers on the same partition must complete immediately without blocking on SIFT_PART_CHANGE.
disjoint_sql() {
	sql dpl "SET lock_timeout = '1s'; -- # timeout-ok: disjoint writer must not block on delete prep" "$1" >/dev/null
}

check "disjoint col_delta UPDATE completes without blocking during delete prep" \
	disjoint_sql "UPDATE items SET v = v + 7 WHERE id = 500"

check "disjoint INSERT completes without blocking during delete prep" \
	disjoint_sql "INSERT INTO items VALUES (2001, 20010, 'disjoint_ins')"

check "disjoint small DELETE completes without blocking during delete prep" \
	disjoint_sql "DELETE FROM items WHERE id = 600"

tap_tx_release gate
wait "$DEL_PID" || bail "65-row delete failed: $(cat "$D/del.out")"
check "65-row delete completed after concurrent manifest change" test "$(sql dpl "SELECT count(*) FROM items WHERE id BETWEEN 1 AND 65")" -eq 0

parity_check() {
	local idx_out heap_out
	idx_out=$(sql dpl "SET enable_seqscan = off; SET sift.enable_scan = on; SET sift.enable_agg = off;" \
		"SELECT id, v, payload FROM items WHERE id >= 1 ORDER BY id") || return 1
	heap_out=$(sql dpl "SET sift.enable_scan = off; SET sift.enable_agg = off; SET enable_indexscan = off; SET enable_bitmapscan = off;" \
		"SELECT id, v, payload FROM items WHERE id >= 1 ORDER BY id") || return 1
	[[ $idx_out == "$heap_out" ]]
}

check "EXCEPT ALL parity between sift_col index and heap" parity_check
check "sift.check is clean" test "$(sql dpl "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" -eq 0

# sift_table: disjoint col_delta updates (in-place appends and new col_delta pages) during
# lock-free delete prep must not force a retry/fallback into del_bulk_locked.
sql dpl <<'SQL' >/dev/null || bail "sift_table setup failed"
CREATE TABLE tbl_cd (
	id bigint,
	a bigint,
	pad text
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tbl_cd SELECT g, 0, repeat('p', 60) FROM generate_series(1, 1000) g;
VACUUM tbl_cd;
UPDATE tbl_cd SET a = a + 1 WHERE id = 500;
SQL

tap_tx_hold dpl gate_tbl "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_DEL_PREP))))"
tap_tx_hold dpl gate_fold "SELECT pg_advisory_lock($G2)"

sql dpl "SET application_name = 'del_prep_worker'" \
	"SET sift.test_phase_gate = $G" \
	"SET sift.test_col_del_fold_gate = $G2" \
	"SET sift.test_limits = 'del_lockfree_retries=1'" \
	"DELETE FROM tbl_cd WHERE id BETWEEN 1 AND 65" >"$D/del_tbl.out" 2>&1 &
DEL_TBL_PID=$!

check "sift_table: 65-row delete reaches lock-free prep gate" wait_for "[[ \$(waiting) == 1 ]]" 30
check "sift_table: disjoint col_delta updates complete without blocking during delete prep" \
	disjoint_sql "UPDATE tbl_cd SET a = a + 1 WHERE id BETWEEN 500 AND 899"

tap_tx_release gate_tbl
# If lockfree_run wrongly treats col_delta appends/tail_seq as a race, del_lockfree_retries=1
# falls back to del_bulk_locked and blocks on gate_fold (SIFT_DEL_FOLD_GATE).
check "sift_table: 65-row delete commits lock-free without falling back to del_bulk_locked" \
	wait_for "! kill -0 $DEL_TBL_PID 2>/dev/null" 5
tap_tx_release gate_fold
wait "$DEL_TBL_PID" || bail "sift_table 65-row delete failed: $(cat "$D/del_tbl.out")"

check "sift_table: deleted rows gone, col_delta sum exact, sift.check clean" \
	test "$(sql dpl "SELECT count(*) FROM tbl_cd WHERE id BETWEEN 1 AND 65" \
		"SELECT sum(a) FROM tbl_cd WHERE id >= 500" \
		"SELECT count(*) FROM sift.check('tbl_cd'::regclass)" | tr '\n' ' ')" == "0 401 0 "
finish
