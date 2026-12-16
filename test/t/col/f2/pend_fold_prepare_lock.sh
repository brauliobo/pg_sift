#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Lock-free pending-delete fold preparation: while sift.maintain() is paused inside
# pending-delete fold prep (sift.test_col_del_fold_gate), same-partition disjoint-row
# COMMITs (in-place pending DELETE, INSERT, col_delta UPDATE) complete under
# lock_timeout='1s' without blocking, concurrent appends and active XIDs are preserved,
# and exact MVCC row visibility parity + clean sift.check() hold.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

GATE=7319
plan 12
node_init pfl 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start pfl || bail "start failed"
D=$(dir pfl)
said() { wait_for "grep -q '^$2\$' $D/$1.out" 30 || bail "session $1 did not reach $2"; }

sql pfl <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (
	id bigint PRIMARY KEY,
	grp int NOT NULL,
	val bigint NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, g % 17, g * 7 FROM generate_series(1, 8192) g;
CREATE INDEX items_col ON items USING sift_col (id, grp, val)
	WITH (key_order = 'id', track_changes = 'ctid', preagg = 'off');
SQL

# Hold an older REPEATABLE READ snapshot across both folds.
sess_open pfl older
sess_say older "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM items; \\echo old_ready"
said older old_ready

waiting_gate() {
	sql pfl "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $GATE"
}

disjoint_sql() {
	sql pfl "SET lock_timeout = '1s'; -- # timeout-ok: disjoint commit must not block on pending-delete fold prep" "$1" >/dev/null
}

# Phase 1: pure concurrent in-place pending-delete append during fold prep (preserved on publish).
sql pfl "DELETE FROM items WHERE id BETWEEN 1 AND 48" >/dev/null || bail "phase 1 delete failed"
tap_tx_hold pfl gate1 "SELECT pg_advisory_lock($GATE)"
sql pfl "SET sift.test_col_del_fold_gate = $GATE" "SELECT count(*) FROM sift.maintain('items_col')" >"$D/fold1.out" 2>&1 &
FOLD1_PID=$!
check "phase 1 fold reaches test_col_del_fold_gate" wait_for "[[ \$(waiting_gate) == 1 ]]" 30

check "phase 1 disjoint DELETE commits without blocking during fold prep" \
	disjoint_sql "DELETE FROM items WHERE id = 203"

tap_tx_release gate1
wait "$FOLD1_PID" || bail "phase 1 fold failed: $(cat "$D/fold1.out")"
check "phase 1 concurrent in-place delete is preserved" \
	test "$(sql pfl "SET sift.enable_agg = on; SELECT count(*) FROM items WHERE id = 203")" -eq 0

# Phase 2: mixed concurrent INSERT, UPDATE, DELETE, ROLLBACK, and an open active deleter XID.
sql pfl "DELETE FROM items WHERE id BETWEEN 49 AND 96" >/dev/null || bail "phase 2 delete failed"

sess_open pfl active_del
sess_say active_del "BEGIN; DELETE FROM items WHERE id = 205; \\echo active_ready"
said active_del active_ready

tap_tx_hold pfl gate2 "SELECT pg_advisory_lock($GATE)"
sql pfl "SET sift.test_col_del_fold_gate = $GATE" "SELECT count(*) FROM sift.maintain('items_col')" >"$D/fold2.out" 2>&1 &
FOLD2_PID=$!
check "phase 2 fold reaches test_col_del_fold_gate" wait_for "[[ \$(waiting_gate) == 1 ]]" 30

check "phase 2 disjoint INSERT commits without blocking during fold prep" \
	disjoint_sql "INSERT INTO items VALUES (0, 4, 19)"
check "phase 2 disjoint UPDATE commits without blocking during fold prep" \
	disjoint_sql "UPDATE items SET val = val + 7 WHERE id = 202"
check "phase 2 disjoint DELETE commits without blocking during fold prep" \
	disjoint_sql "DELETE FROM items WHERE id = 204"
check "phase 2 disjoint ROLLBACK completes without blocking during fold prep" \
	disjoint_sql "BEGIN; DELETE FROM items WHERE id = 206; ROLLBACK"

tap_tx_release gate2
wait "$FOLD2_PID" || bail "phase 2 fold failed: $(cat "$D/fold2.out")"

check "active uncommitted delete remains visible to other sessions after fold" \
	test "$(sql pfl "SET sift.enable_agg = on; SELECT count(*) FROM items WHERE id = 205")" -eq 1

sess_say active_del "COMMIT; \\echo active_committed"
said active_del active_committed
sql pfl "SELECT count(*) FROM sift.maintain('items_col')" >/dev/null || bail "final maintain failed"

sess_say older "SET sift.enable_agg = on; SELECT count(*) || ':' || sum(val) FROM items; COMMIT; \\echo old_done"
said older old_done
old_ref=$(sql pfl "SELECT (8192::bigint)::text || ':' || (7 * (8192::bigint * 8193 / 2))::text")
check "older REPEATABLE READ snapshot preserves exact visibility across folds" \
	grep -qx "$old_ref" "$D/older.out"

parity_check() {
	local idx_out heap_out
	idx_out=$(sql pfl "SET enable_seqscan = off; SET sift.enable_agg = on; SET sift.enable_scan = on;" \
		"SELECT grp, count(*), sum(val), sum(id) FROM items GROUP BY 1 ORDER BY 1") || return 1
	heap_out=$(sql pfl "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET sift.enable_scan = off;" \
		"SELECT grp, count(*), sum(val), sum(id) FROM items GROUP BY 1 ORDER BY 1") || return 1
	[[ $idx_out == "$heap_out" ]]
}

check "exact aggregate parity between sift_col and heap" parity_check
check "sift.check is clean" test "$(sql pfl "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" -eq 0
finish
