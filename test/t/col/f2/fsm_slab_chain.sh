#!/usr/bin/env bash
# Metadata pages released while a REPEATABLE READ snapshot pins the horizon cannot mature, so the slabs that hold them only grow: past the slabs the root (block 1) has room for, the
# allocator keeps the rest on a chain of SIFT_PT_FSM_SLABS pages (core/f2/fsm/chain.c) instead of refusing every write with "has the most metadata slabs". The chain is whole for
# sift.check while it is live and after a crash in the middle of its growth, and once the snapshot ends a VACUUM gives the idle slabs and the pages of the chain back and the file shrinks to its size before.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Churn about 1.27 times the capacity of the root and one chain page in both modes.
SLABS=$(knob SIFT_FSM_CHAIN_TEST_SLABS 4 2)
PAGES=$((650 * SLABS))
ROOT_SLABS=$SLABS
POOL_SPAN=32
CHAIN_SLABS=$SLABS
plan 33

p=fsc
node_init "$p" 87 "autovacuum = off
max_parallel_maintenance_workers = 0
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.on_corruption = error
sift.test_limits = 'fsm_root_slabs=$ROOT_SLABS,fsm_chain_slabs=$CHAIN_SLABS,fsm_sparse_scan=2'"
node_start "$p" || bail "start failed"
sql "$p" "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "SET sift.test_create_format1 = off" \
	"CREATE TABLE h (id int, a bigint)" "INSERT INTO h SELECT g, g FROM generate_series(1, 1000) g" \
	"CREATE INDEX h_col ON h USING sift_col (id, a)" >/dev/null || bail "setup failed"

meta_total() { sql "$p" "SELECT split_part(sift._test_f2_fsm('h_col'), '/', 3)"; }
problems() { sql "$p" "SELECT problem FROM sift.check('h_col', true)" 2>&1; }
file_blocks() { sql "$p" "SELECT pg_relation_size('h_col') / current_setting('block_size')::int"; }
churn() { # metadata pages allocated and released at once, by a transaction a snapshot older than it keeps from maturing
	sql "$p" "SELECT count(sift._test_f2_release('h_col', b, 1, 'now')) FROM (SELECT sift._test_f2_meta_alloc('h_col') b FROM generate_series(1, $1)) x" 2>&1
}

hold() { # a REPEATABLE READ snapshot that pins the horizon until the session ends
	coproc HOLD { psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock "$p")" -p "$(port "$p")" -U postgres -d "$(node_db "$p")"; }
	HOLDER=$HOLD_PID
	printf '%s\n' "BEGIN ISOLATION LEVEL REPEATABLE READ;" "SELECT count(*) FROM h;" >&"${HOLD[1]}"
	read -r -u "${HOLD[0]}" _
}
crash_restart() {
	crash "$p"
	eval "exec ${HOLD[1]}>&-"
	wait "$HOLDER" "$@" 2>/dev/null
	node_start "$p" || bail "the restart failed"
}
rows_agree() { test "$(sql "$p" "SELECT count(*), sum(a) FROM h")" == "$(sql "$p" "SET sift.enable_agg = off" "SELECT count(*), sum(a) FROM h")"; }

sql "$p" "VACUUM h" >/dev/null
size0=$(file_blocks)

# 1. a crash in the middle of a churn, while the chain grows: the replay leaves it whole, the sweep frees what the crash left in flight and finds every block owned once
hold
churn $((PAGES * 2)) >/dev/null 2>&1 &
churner=$!
wait_for "(( \$(file_blocks) > ROOT_SLABS * 256 + 512 ))" 600 || bail "the churn did not pass the root"
crash_restart "$churner"
out=$(sql "$p" "SELECT sift._test_f2_sweep('h_col')" 2>&1)
check "the sweep after the crash frees what the churn held in flight ($out blocks)" test "$out" -le $((POOL_SPAN * 4))
out=$(sql "$p" "SELECT sift._test_f2_sweep('h_col')" 2>&1)
check "a second sweep finds no orphan" test "$out" == 0
out=$(problems)
check "sift.check is clean after the crash" test -z "$out"
sql "$p" "VACUUM h" >/dev/null

# 2. the pinned horizon: the slabs pass the room of the root by more than a page of the chain and the writes go on; a crash after it replays the chain whole
hold
out=$(churn "$PAGES")
check "$PAGES metadata pages released under a pinned horizon are allocated without an error" test "$out" == "$PAGES"
total=$(meta_total)
check "the slabs hold more than the root and a page of the chain have room for ($total metadata blocks)" test "$total" -gt $(((ROOT_SLABS + CHAIN_SLABS) * 256))
out=$(sql "$p" "INSERT INTO h SELECT g, g FROM generate_series(1001, 1100) g" "UPDATE h SET a = a + 1 WHERE id % 10 = 0" "DELETE FROM h WHERE id % 13 = 0" 2>&1)
check "INSERT, UPDATE and DELETE still commit" test -z "$out"
out=$(problems)
check "sift.check is clean while the chain is live" test -z "$out"
crash_restart
out=$(problems)
check "sift.check is clean after a crash that replays the chain" test -z "$out"
check "the rows are the ones that were committed" rows_agree

# 3. the snapshot is gone: VACUUM gives the slabs and the chain back and the file shrinks
sql "$p" "VACUUM h" "VACUUM h" >/dev/null
out=$(sql "$p" "SELECT sift._test_f2_tail_relocate('h_col')" "VACUUM h" 2>&1 >/dev/null)
check "the move of the slabs down runs" test -z "$out"
total=$(meta_total)
check "the slabs fit the root again ($total metadata blocks)" test "$total" -le $((ROOT_SLABS * 256))
size=$(file_blocks)
check "the file shrinks back near its size before the churn ($size0 -> $size blocks)" test "$size" -le $((size0 * 2 + 1024))
out=$(problems)
check "sift.check is clean after the shrink" test -z "$out"
out=$(churn "$((500 * SLABS))")
check "the allocator serves metadata pages after the shrink" test "$out" == "$((500 * SLABS))"

# 4. Track A: decoupled empty-slab recycling (>32 indexed promotion and 0 payload queue entries) without VACUUM
sql "$p" "CREATE OR REPLACE FUNCTION sift._test_f2_reclaim_batch(regclass) RETURNS void AS '\$libdir/pg_sift', 'sift_test_f2_reclaim_batch' LANGUAGE C STRICT" >/dev/null
sql "$p" "CREATE OR REPLACE FUNCTION sift._test_f2_fsm_recycle_stats() RETURNS text AS '\$libdir/pg_sift', 'sift_test_f2_fsm_recycle_stats' LANGUAGE C STRICT" >/dev/null
meta_before=$(meta_total)
rstats=$(sql "$p" "
SELECT sift._test_f2_reclaim_batch('h_col') FROM generate_series(1, 8);
SELECT sift._test_f2_fsm_recycle_stats();" | tail -n 1)
meta_after=$(meta_total)
diag "track-a batch reclaim (>32 -> 0 queue): meta_total $meta_before -> $meta_after, stats=$rstats, fsm=$(sql "$p" "SELECT sift._test_f2_fsm('h_col')")"
check "reclaim_batch recycles empty slabs across >32 indexed promotion and empty queue ($meta_before -> $meta_after)" test "$meta_after" -lt "$meta_before" -a "$meta_after" -le $((ROOT_SLABS * 256))
r_pages=$(sed -n 's/.*pages=\([0-9]*\).*/\1/p' <<<"$rstats")
r_scans=$(sed -n 's/.*scans=\([0-9]*\).*/\1/p' <<<"$rstats")
check "plan-once recycling recycles pages with bounded dir scans (pages=$r_pages scans=$r_scans)" test "${r_pages:-0}" -gt 0 -a "${r_scans:-999}" -le 16

# 5. Track A: fitting refill without EOF extension when empty slab space is available
hold
churn "$((300 * SLABS))" >/dev/null
eval "exec ${HOLD[1]}>&-"
wait "$HOLDER" 2>/dev/null
anchor_blk=$(sql "$p" "SELECT (sift._test_f2_alloc('h_col', 1)).start")
hw_before=$(sql "$p" "SELECT high_water FROM sift.space('h_col')")
alloc_blk=$(sql "$p" "SELECT (sift._test_f2_alloc('h_col', 64)).start")
hw_after=$(sql "$p" "SELECT high_water FROM sift.space('h_col')")
sql "$p" "SELECT sift._test_f2_release('h_col', $alloc_blk, 64, 'now')" "SELECT sift._test_f2_release('h_col', $anchor_blk, 1, 'now')" "SELECT sift._test_f2_reclaim('h_col')" >/dev/null
check "fitting allocation refills from recycled space without extending high_water ($hw_before -> $hw_after)" test "$hw_after" -le "$hw_before"

# 5b. Track A: crash/replay after slab unlink before relisting (orphan sweep recovers unlinked blocks, sift.check clean)
hold
churn "$((300 * SLABS))" >/dev/null
eval "exec ${HOLD[1]}>&-"
wait "$HOLDER" 2>/dev/null
sql "$p" "SELECT sift._test_f2_reclaim_batch('h_col')" >/dev/null 2>&1 &
reclaimer=$!
crash "$p"
wait "$reclaimer" 2>/dev/null || :
node_start "$p" || bail "restart after unlink-before-relist failed"
sweep_out=$(sql "$p" "SELECT sift._test_f2_sweep('h_col')" 2>&1)
diag "after unlink-before-relist crash: sweep freed $sweep_out blocks"
check "crash after slab unlink before relisting recovers cleanly via sweep" test -z "$(problems)"
sql "$p" "SELECT sift._test_f2_reclaim('h_col')" "SELECT sift._test_f2_reclaim_batch('h_col')" >/dev/null

# 5c. Track A+B: sparse-list starvation behind > fsm_sparse_scan ineligible prefix via sift.maintain (maintenance_batch)
sp_setup=$(sql "$p" <<SQL
-- 1) Create 4 non-coalescing ineligible list pages in classes 0..3 (< floor) on low slabs (> fsm_sparse_scan=2)
SELECT (sift._test_f2_alloc('h_col', 1)).start AS e0,
       (sift._test_f2_alloc('h_col', 1)).start AS sep0,
       (sift._test_f2_alloc('h_col', 2)).start AS e1,
       (sift._test_f2_alloc('h_col', 1)).start AS sep1,
       (sift._test_f2_alloc('h_col', 4)).start AS e2,
       (sift._test_f2_alloc('h_col', 1)).start AS sep2,
       (sift._test_f2_alloc('h_col', 8)).start AS e3 \gset
SELECT sift._test_f2_release('h_col', :e0, 1, 'now'),
       sift._test_f2_release('h_col', :e1, 2, 'now'),
       sift._test_f2_release('h_col', :e2, 4, 'now'),
       sift._test_f2_release('h_col', :e3, 8, 'now') \g /dev/null
SELECT sift._test_f2_reclaim('h_col') \g /dev/null
-- 2) Exhaust all low slabs + high 256-block slab so class 8's list page lands on a high sparse slab
CREATE TEMP TABLE t_fill (b bigint);
DO \$\$
DECLARE
	mf int;
	mt int;
BEGIN
	FOR k IN 1..3000 LOOP
		mt := split_part(split_part(sift._test_f2_fsm('h_col'), 'meta_free=', 2), '/', 2)::int;
		EXIT WHEN mt > $((256 * SLABS));
		INSERT INTO t_fill VALUES (sift._test_f2_meta_alloc('h_col'));
	END LOOP;
	FOR k IN 1..250 LOOP
		mf := split_part(split_part(sift._test_f2_fsm('h_col'), 'meta_free=', 2), '/', 1)::int;
		EXIT WHEN mf <= 17;
		INSERT INTO t_fill VALUES (sift._test_f2_meta_alloc('h_col'));
	END LOOP;
END \$\$;
SELECT (sift._test_f2_alloc('h_col', 128)).start AS anchor_b \gset
SELECT sift._test_f2_release('h_col', (sift._test_f2_alloc('h_col', 256)).start, 256, 'now') \g /dev/null
SELECT sift._test_f2_reclaim_batch('h_col') \g /dev/null
-- 3) Keep 1 low block in a middle slab (room_below > reserve), free the rest of t_fill and drain quarantine
CREATE TEMP TABLE t_keep AS SELECT b FROM t_fill ORDER BY b OFFSET 80 LIMIT 1;
DELETE FROM t_fill WHERE b IN (SELECT b FROM t_keep);
SELECT count(sift._test_f2_release('h_col', b, 1, 'now')) FROM t_fill \g /dev/null
DO \$\$
BEGIN
	WHILE split_part(split_part(sift._test_f2_fsm('h_col'), 'queue=', 2), '/', 1)::int > 0 LOOP
		PERFORM sift._test_f2_reclaim_batch('h_col');
	END LOOP;
END \$\$;
SELECT 'CLEAN|' || :sep0 || '|' || :sep1 || '|' || :sep2 || '|' || :anchor_b || '|' || (SELECT b FROM t_keep);
SQL
) || bail "5c setup failed"
IFS='|' read -r _ sp_sep0 sp_sep1 sp_sep2 sp_anchor sp_keep <<<"$(grep '^CLEAN|' <<<"$sp_setup")"
# Hold a snapshot is not even needed: SIFT_MK_PEND_DEL_FOLD (kind=2) runs maintenance_batch directly without TAIL_SHRINK
sp_out=$(sql "$p" <<'SQL'
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
SELECT 'S0|' || sift._test_f2_fsm_recycle_stats() || ' ' || sift._test_f2_fsm('h_col');
-- 4) Exercise real SIFT_MK_PEND_DEL_FOLD -> sift_fsm_reclaim_maintenance -> maintenance_batch across bounded steps
SELECT (pg_temp.budgeted_step('h_col', 2, 0)).more FROM generate_series(1, 10) \g /dev/null
SELECT 'S1|' || sift._test_f2_fsm_recycle_stats() || ' ' || sift._test_f2_fsm('h_col');
-- 5) Settled follow-up maintenance_batch writes 0 WAL (cursor parked)
SELECT pg_current_wal_insert_lsn() AS lsn0 \gset
SELECT (pg_temp.budgeted_step('h_col', 2, 0)).more \g /dev/null
SELECT 'PARK|' || (pg_current_wal_insert_lsn() = :'lsn0'::pg_lsn)::text;
SQL
) || bail "5c sparse cursor test failed"
sql "$p" "SELECT sift._test_f2_release('h_col', $sp_sep0, 1, 'now'), sift._test_f2_release('h_col', $sp_sep1, 1, 'now'), sift._test_f2_release('h_col', $sp_sep2, 1, 'now'), sift._test_f2_release('h_col', $sp_keep, 1, 'now'), sift._test_f2_release('h_col', $sp_anchor, 128, 'now')" \
	"SELECT sift._test_f2_reclaim('h_col')" "SELECT sift._test_f2_reclaim_batch('h_col')" >/dev/null
sp_stats0=$(sed -n 's/^S0|//p' <<<"$sp_out")
sp_stats1=$(sed -n 's/^S1|//p' <<<"$sp_out")
sp_parked=$(sed -n 's/^PARK|//p' <<<"$sp_out")
sp_rehomed0=$(sed -n 's/.*rehomed=\([0-9]*\).*/\1/p' <<<"$sp_stats0")
sp_pages0=$(sed -n 's/.*pages=\([0-9]*\).*/\1/p' <<<"$sp_stats0")
sp_rehomed1=$(sed -n 's/.*rehomed=\([0-9]*\).*/\1/p' <<<"$sp_stats1")
sp_pages1=$(sed -n 's/.*pages=\([0-9]*\).*/\1/p' <<<"$sp_stats1")
diag "5c sparse cursor via sift.maintain: $sp_stats0 -> $sp_stats1 (parked=$sp_parked)"
check "5c: maintenance_batch advances past >fsm_sparse_scan ineligible prefix and rehomes sparse list pages ($sp_rehomed0 -> $sp_rehomed1)" \
	test "${sp_rehomed1:-0}" -gt "${sp_rehomed0:-0}"
check "5c: sparse rehome enables online slab/suffix reclamation ($sp_pages0 -> $sp_pages1)" \
	test "${sp_pages1:-0}" -gt "${sp_pages0:-0}"
check "5c: sparse cursor parks cleanly with 0 WAL once full pass finds no eligible work" test "$sp_parked" = "true"

# 6. Track B: aligned lightweight observability (status, space, breakdown) and no busy loop when settled
obs_ok=$(sql "$p" "
WITH sp AS (SELECT * FROM sift.space('h_col')),
     st AS (SELECT * FROM sift.status('h_col')),
     bd AS (SELECT coalesce(sum(bytes) FILTER (WHERE category = 'fsm_free'), 0) AS bd_free,
                   sum(bytes) AS bd_total
            FROM sift.index_size_breakdown('h_col'))
SELECT (st.free_bytes = sp.free_blocks * 8192)
   AND (st.reusable_bytes = sp.reusable_blocks * 8192)
   AND (bd.bd_free = greatest(0, sp.free_blocks + sp.relation_blocks - sp.high_water) * 8192)
   AND (bd.bd_total = pg_relation_size('h_col'))
FROM sp, st, bd")
check "status, space, and breakdown agree cleanly" test "$obs_ok" = "t"

lsn_idle0=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
sql "$p" "SELECT sift._test_f2_reclaim_batch('h_col')" >/dev/null
lsn_idle1=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
check "settled reclaim_batch writes no WAL (parks cleanly)" test "$lsn_idle0" = "$lsn_idle1"

parity=$(sql "$p" "
CREATE TEMP TABLE idx_rows AS SELECT id, a FROM h;
SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off;
CREATE TEMP TABLE hp_rows AS SELECT id, a FROM h;
SELECT count(*) FROM (
    (SELECT * FROM idx_rows EXCEPT ALL SELECT * FROM hp_rows)
    UNION ALL
    (SELECT * FROM hp_rows EXCEPT ALL SELECT * FROM idx_rows)
) d")
check "heap parity (EXCEPT ALL) is exact on h_col" test "$parity" = "0"
check "sift.check is clean after Track A+B checks" test -z "$(problems)"

# 7. Track A+B: worker-only COW workload with tiny root/chain limits, pinned-then-released snapshot, cycle-2 plateau, no busy loop
cw=fsccow
node_init "$cw" 89 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.format_version = '2.1'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
sift.backend_cache_kb = 0
sift.on_corruption = error
sift.test_limits = 'fsm_root_slabs=4,fsm_chain_slabs=4'"
node_start "$cw" || bail "cow worker node start failed"
sql "$cw" <<'SQL' >/dev/null || bail "cow setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
\ir test/common/sql/col/f2/cow_workload.sql
CREATE PROCEDURE public.cow_churn_cycle(nscalar int, narray int, first_id int, round int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN first_id..first_id + nscalar - 1 LOOP
		UPDATE cow_rows SET v = (id + round) % 100, payload = repeat(chr(97 + (round % 20)), 432) WHERE id = i;
		COMMIT;
	END LOOP;
	FOR i IN first_id + nscalar..first_id + nscalar + narray - 1 LOOP
		UPDATE cow_rows SET a = ARRAY[round, id + round] WHERE id = i;
		COMMIT;
	END LOOP;
END $$;
SQL

# Wait for the worker to finish dirty rows, then advance past the last release's safexid (ReadNextFullTransactionId) and drain quarantine to 0 pending blocks.
wait_cow_settled() {
	wait_for '[[ $(sql "$cw" "SELECT st.dirty_rows = 0 AND NOT EXISTS (SELECT 1 FROM sift.activity(true) WHERE relation = '\''cow_idx'\''::regclass AND kind IN ('\''queued'\'', '\''worker'\'')) FROM sift.status('\''cow_idx'\'') st") == t ]]' 45 || {
		diag "$1 state: $(sql "$cw" "SELECT st.dirty_rows, st.struct_pending_blocks, sp.pending_blocks, sp.relation_blocks, sp.high_water FROM sift.status('cow_idx') st, sift.space('cow_idx') sp") fsm=$(sql "$cw" "SELECT sift._test_f2_fsm('cow_idx')")"
		bail "$1 worker did not settle"
	}
	local k=0 settled=f
	while (( k < 32 )); do
		sql "$cw" "SELECT pg_current_xact_id();" "SELECT sift._test_f2_reclaim('cow_idx')" >/dev/null
		settled=$(sql "$cw" "SELECT st.struct_pending_blocks = 0 AND sp.pending_blocks = 0 FROM sift.status('cow_idx') st, sift.space('cow_idx') sp")
		[[ "$settled" == "t" ]] && break
		k=$((k + 1))
	done
	[[ "$settled" == "t" ]] || {
		diag "$1 reclaim did not drain pending blocks: $(sql "$cw" "SELECT st.dirty_rows, st.struct_pending_blocks, sp.pending_blocks, sp.relation_blocks, sp.high_water FROM sift.status('cow_idx') st, sift.space('cow_idx') sp") fsm=$(sql "$cw" "SELECT sift._test_f2_fsm('cow_idx')") shrink=$(sql "$cw" "SELECT * FROM sift_internal.shrink_detail('cow_idx')")"
		bail "$1 pending blocks did not reach 0"
	}
	# If draining post-cycle quarantine just freed tail/interior blocks after the worker went idle,
	# let the background worker run TAIL_SHRINK (no VACUUM) before sampling relation_blocks.
	if [[ $(sql "$cw" "SELECT (sp.relation_blocks > sp.high_water OR sp.free_blocks >= 4) FROM sift.space('cow_idx') sp") == t ]]; then
		sql "$cw" "SELECT sift._test_maint_enqueue('cow_idx'::regclass::oid, 8)" >/dev/null
		wait_for '[[ $(sql "$cw" "SELECT NOT EXISTS (SELECT 1 FROM sift.activity(true) WHERE relation = '\''cow_idx'\''::regclass AND kind IN ('\''queued'\'', '\''worker'\''))") == t ]]' 30 || {
			diag "$1 tail shrink state: $(sql "$cw" "SELECT st.dirty_rows, st.struct_pending_blocks, sp.pending_blocks, sp.relation_blocks, sp.high_water, sp.free_blocks FROM sift.status('cow_idx') st, sift.space('cow_idx') sp")"
			bail "$1 tail shrink worker did not finish"
		}
		sql "$cw" "SELECT pg_current_xact_id();" "SELECT sift._test_f2_reclaim('cow_idx')" >/dev/null
	fi
}
sample_cow_state() {
	sql "$cw" "SELECT sp.relation_blocks || '|' || split_part(sift._test_f2_fsm('cow_idx'), '/', 3) || '|' || (SELECT max(part_gen) FROM sift.parts('cow_idx')) FROM sift.space('cow_idx') sp"
}

# Cycle 1 (warmup): pinned-then-released snapshot with genuinely changing indexed values
CW_DIR=$(dir "$cw")
sess_open "$cw" cwhold
sess_say cwhold "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM cow_rows; \\echo held"
wait_for "grep -q '^held$' '$CW_DIR/cwhold.out'" 30 || bail "cwhold snapshot was not taken"
sql "$cw" "CALL public.cow_churn_cycle(300, 150, 1, 1);" >/dev/null
sess_say cwhold "COMMIT;"
sess_close cwhold
sql "$cw" "UPDATE cow_rows SET a = ARRAY[99, id + 1] WHERE id = 1;" >/dev/null
wait_cow_settled "cycle 1"
IFS='|' read -r c1_blocks c1_meta c1_gen <<<"$(sample_cow_state)"

# Cycle 2: genuinely changing indexed values (round=2), worker-only (no VACUUM)
sql "$cw" "CALL public.cow_churn_cycle(300, 150, 1, 2);" >/dev/null
wait_cow_settled "cycle 2"
IFS='|' read -r c2_blocks c2_meta c2_gen <<<"$(sample_cow_state)"

# Cycle 3: genuinely changing indexed values (round=3), worker-only (no VACUUM)
sql "$cw" "CALL public.cow_churn_cycle(300, 150, 1, 3);" >/dev/null
wait_cow_settled "cycle 3"
IFS='|' read -r c3_blocks c3_meta c3_gen <<<"$(sample_cow_state)"
diag "worker-only cow cycles: blocks $c1_blocks -> $c2_blocks -> $c3_blocks, meta $c1_meta -> $c2_meta -> $c3_meta, max_gen $c1_gen -> $c2_gen -> $c3_gen"
check "worker-only cycle 2 does nonzero COW work (max_gen $c1_gen -> $c2_gen)" test "$c2_gen" -gt "$c1_gen"
check "worker-only cycle 3 does nonzero COW work (max_gen $c2_gen -> $c3_gen)" test "$c3_gen" -gt "$c2_gen"
check "worker-only post-warmup footprint plateaus tightly ($c2_blocks -> $c3_blocks, tol +32)" test "$c3_blocks" -le $((c2_blocks + 32))
check "worker-only post-warmup metadata stays tightly bounded ($c2_meta -> $c3_meta, tol +32)" test "$c3_meta" -le $((c2_meta + 32))

# Verify no busy loop once settled (unchanged worker_history and 0 WAL), plus heap parity (EXCEPT ALL) and observability agreement
wait_for '[[ $(sql "$cw" "SELECT count(*) FROM sift.activity(true) WHERE relation = '\''cow_idx'\''::regclass AND kind IN ('\''queued'\'', '\''worker'\'')") == 0 ]]' 15 || bail "worker did not become idle"
w_ok0=$(sql "$cw" "SELECT coalesce(last_ok::text, '') FROM sift.worker_history('cow_idx')")
w_lsn0=$(sql "$cw" "SELECT pg_current_wal_insert_lsn()")
sleep 1
w_ok1=$(sql "$cw" "SELECT coalesce(last_ok::text, '') FROM sift.worker_history('cow_idx')")
w_lsn1=$(sql "$cw" "SELECT pg_current_wal_insert_lsn()")
check "worker parks cleanly once settled (no busy loop, 0 WAL)" test "$w_ok0" = "$w_ok1" -a "$w_lsn0" = "$w_lsn1"
cow_obs=$(sql "$cw" "
WITH sp AS (SELECT * FROM sift.space('cow_idx')),
     st AS (SELECT * FROM sift.status('cow_idx')),
     bd AS (SELECT coalesce(sum(bytes) FILTER (WHERE category = 'fsm_free'), 0) AS bd_free,
                   sum(bytes) AS bd_total
            FROM sift.index_size_breakdown('cow_idx'))
SELECT (st.free_bytes = sp.free_blocks * 8192)
   AND (bd.bd_free = greatest(0, sp.free_blocks + sp.relation_blocks - sp.high_water) * 8192)
   AND (bd.bd_total = pg_relation_size('cow_idx'))
FROM sp, st, bd")
check "worker-only cow_idx observability agrees cleanly" test "$cow_obs" = "t"
cow_parity=$(sql "$cw" "
SET enable_seqscan = off;
CREATE TEMP TABLE c_idx AS SELECT id, v, a, payload FROM cow_rows WHERE v >= 0;
SET enable_seqscan = on; SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off;
CREATE TEMP TABLE c_hp AS SELECT id, v, a, payload FROM cow_rows WHERE v >= 0;
SELECT count(*) FROM (
    (SELECT * FROM c_idx EXCEPT ALL SELECT * FROM c_hp)
    UNION ALL
    (SELECT * FROM c_hp EXCEPT ALL SELECT * FROM c_idx)
) d")
check "worker-only cow_idx heap parity (EXCEPT ALL) is exact" test "$cow_parity" = "0"
check "worker-only cow_idx passes sift.check" test "$(sql "$cw" "SELECT count(*) FROM sift.check('cow_idx', true)")" = "0"

finish
