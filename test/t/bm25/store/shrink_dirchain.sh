#!/usr/bin/env bash
# Online shrink on a chained-directory F1 BM25 index when reusable blocks below keep run out
# between shrink_keep() and sift_wt_publish():
# 1. space_shrink_step() must publish relocated segments without ERROR 55000 (best-effort chain_below);
# 2. shrink_chain() must defer cleanly (0 bytes moved, failures = 0, state != 'failing' in sift.status()/sift.workers);
# 3. once released blocks become reusable, directory pages relocate below keep, sift.check() passes,
#    and index query results match heap via EXCEPT ALL.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init p 1 "autovacuum = off
sift.async_maintenance = off
sift.test_dir_flat_max = 2
sift.test_dir_leaf_max = 3
sift.test_dir_root_max = 4"
node_start p || bail "start failed"
D=$(dir p)

sql p "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE docs (id int, body text) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX docs_bm25 ON docs USING sift (body) WITH (write_buffer_limit = 64, vacuum_segments = 64)" >/dev/null || bail "setup failed"

# 1. Reserve contiguous low runs (each <= SIFT_ALLOC_MAX_LOCKED so pages are initialized and
#    swept into reusable free space) so all 18 segments and the 2-level chained directory live
#    high in the file above keep.
sql p "SELECT sift._test_alloc('docs_bm25', 4, 8, 0) > 0" >/dev/null || bail "alloc failed"

for i in $(seq 1 18); do
	sql p "INSERT INTO docs SELECT $i * 1000 + g, 'batch_' || $i || ' common_term rare_' || (g % 17) || ' ' || repeat('beta ', 12) || md5(($i * 1000 + g)::text) FROM generate_series(1, 80) g" \
		"SELECT sift.promote('docs_bm25')" >/dev/null || bail "batch $i failed"
done

# Sweep the low orphan run into the freelist, advance horizon, and recycle so blocks become reusable.
sql p "SELECT sift._test_sweep('docs_bm25')" "SELECT txid_current()" "SELECT txid_current()" "SELECT sift._test_recycle('docs_bm25')" >/dev/null || bail "sweep/recycle failed"

# Hold an AccessShareLock + snapshot on docs so VACUUM's AccessExclusiveLock is refused and
# online_fallback() invokes online_shrink() -> sift_maint_shrink() -> space_shrink_step() + shrink_chain().
rm -f "$D/held" "$D/unhold"
{
	echo "BEGIN ISOLATION LEVEL REPEATABLE READ;"
	echo "SELECT count(*) FROM docs WHERE body @@> 'common_term';"
	echo "\\! touch '$D/held'"
	echo "\\! while [ ! -e '$D/unhold' ]; do sleep 0.05; done"
	echo "COMMIT;"
} | sql p >"$D/holder.out" 2>&1 &
HOLDER=$!
wait_for "[[ -e $D/held ]]" 30 || bail "holder did not start"

# Run VACUUM while the reader holds AccessShareLock + snapshot (online shrink path).
vac_err=$(sql p "SET lock_timeout = '50ms'" "VACUUM docs" 2>&1 >/dev/null) # timeout-ok: intentional short lock_timeout to verify non-blocking VACUUM
vac_rc=$?
check "online shrink during active reader succeeds without ERROR 55000" test "$vac_rc" -eq 0 -a -z "$(grep -E 'has no free block below|maintenance failed' <<<"$vac_err")"

# Check sift.status() and sift.workers immediately after pass 1: failures = 0 and state != 'failing'
st=$(sql p "SELECT state || ':' || maint_failures FROM sift.status('docs_bm25')")
check "sift.status() reports zero failures and non-failing state after pass 1 ($st)" test "$st" != "" -a "${st#*:}" = "0" -a "${st%%:*}" != "failing"

wk=$(sql p "SELECT coalesce(max(failures), 0) FROM sift.workers")
check "sift.workers reports zero failures ($wk)" test "$wk" = "0"

# Run a second online VACUUM pass to exercise shrink_chain deferral when below-keep free runs are spent.
vac2_err=$(sql p "SET lock_timeout = '50ms'" "VACUUM docs" 2>&1 >/dev/null) # timeout-ok: intentional short lock_timeout to verify non-blocking VACUUM
vac2_rc=$?
check "second online shrink pass defers cleanly without ERROR 55000" test "$vac2_rc" -eq 0 -a -z "$(grep -E 'has no free block below|maintenance failed' <<<"$vac2_err")"

# Release the reader so released blocks become reusable, advance horizon, and finish shrink.
touch "$D/unhold"
wait "$HOLDER"
sql p "SELECT txid_current()" "SELECT txid_current()" >/dev/null

top_before=$(sql p "SELECT top_chain_block FROM sift._test_dir_info('docs_bm25')")
sql p "VACUUM docs" >/dev/null || bail "final vacuum failed"
top_after=$(sql p "SELECT top_chain_block FROM sift._test_dir_info('docs_bm25')")
check "directory chain pages relocated below previous top ($top_before -> $top_after)" test "$top_after" -lt "$top_before"

# Strict rechain (direct caller) still raises 55000 without leaking blocks.
strict_err=$(sql p "SELECT sift._test_dir_edit('docs_bm25', 'rechain', 3, 0)" 2>&1 >/dev/null)
check "strict direct rechain below 3 still reports 55000" grep -q "has no free block below block 3" <<<"$strict_err"
orphans=$(sql p "SELECT sift._test_check('docs_bm25')")
check "failed strict rechain leaves zero orphan blocks ($orphans)" test "$orphans" = "0"

# Verify index integrity
chk=$(sql p "SELECT sift.check('docs_bm25')" 2>&1)
check "sift.check() passes ($chk)" test "$?" -eq 0

# Verify dir_check
dchk=$(sql p "SELECT sift._test_dir_check('docs_bm25')" 2>&1)
check "sift._test_dir_check() passes ($dchk)" test "$dchk" -gt 0

# Verify query parity against heap via EXCEPT ALL
diff_cnt=$(sql p "
	WITH idx AS (
		SELECT id FROM docs WHERE body @@> 'common_term'
	),
	hp AS (
		SELECT id FROM docs WHERE body LIKE '%common_term%'
	)
	SELECT count(*) FROM (
		(SELECT id FROM idx EXCEPT ALL SELECT id FROM hp)
		UNION ALL
		(SELECT id FROM hp EXCEPT ALL SELECT id FROM idx)
	) d")
check "BM25 index query matches heap via EXCEPT ALL (diff=$diff_cnt)" test "$diff_cnt" = "0"

finish
