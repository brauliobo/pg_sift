#!/usr/bin/env bash
# Batched WAL for derived ledger retirement and streamed directory/epoch writes:
# 1. Build a 300-part columnar index (> EPOCH_CAP=253) and derived preagg index.
# 2. Measure pg_wal_lsn_diff (and pg_walinspect if installed) on initial build
#    and full refresh + retirement.
# 3. Assert bounded WAL ceilings (vs unbatched baseline: 1.37 MB / 995 Generic
#    records on build; 418 KB / 699 Generic records on refresh+retirement).
# 4. Verify sift.check() and exact query parity against heap via EXCEPT ALL.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8

node_init n 2 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start n || bail "node start failed"

sql n "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

has_walinspect=$(sql n "SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_walinspect')")
if [[ $has_walinspect == t ]]; then
	sql n "CREATE EXTENSION pg_walinspect" >/dev/null || bail "pg_walinspect failed"
fi

# 300 L1 parts (1,200 granules) -> external epoch chain + multi-page streamed dir leaves
sql n \
	"CREATE TABLE items (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX items_col ON items USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"SELECT sift._test_f2_split_many('items_col', 1, NULL, 299, 256)" \
	"INSERT INTO items SELECT g, g % 8, (g % 97) + 1 FROM generate_series(0, 76799) g" \
	"VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) items" \
	"SELECT count(*) FROM sift._test_f2_partitions('items_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('items_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('items_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('items_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('items_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	>/dev/null || bail "fixture setup failed"

# Measure initial derived index build (streamed dir leaves + external epoch chain)
lsn0=$(sql n "SELECT pg_current_wal_lsn()")
sql n "CREATE INDEX items_pa ON items USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" >/dev/null || bail "preagg build failed"
lsn1=$(sql n "SELECT pg_current_wal_lsn()")
build_bytes=$(sql n "SELECT pg_wal_lsn_diff('$lsn1'::pg_lsn, '$lsn0'::pg_lsn)")
diag "derived build WAL: ${build_bytes} bytes"

# Unbatched baseline was ~1.37 MB; batched stays well under 1.15 MB
check "derived build WAL bytes bounded ($build_bytes <= 1150000)" test "$build_bytes" -gt 0 -a "$build_bytes" -le 1150000

if [[ $has_walinspect == t ]]; then
	build_generic=$(sql n "SELECT coalesce(sum(count) FILTER (WHERE \"resource_manager/record_type\" = 'Generic'), 0)
		FROM pg_get_wal_stats('$lsn0'::pg_lsn, '$lsn1'::pg_lsn, false)")
	diag "derived build Generic WAL records: $build_generic"
	# Unbatched baseline was 995 Generic records; batched is ~673
	check "derived build Generic WAL records bounded ($build_generic <= 760)" test "$build_generic" -gt 0 -a "$build_generic" -le 760
else
	skip 1 "pg_walinspect not installed"
fi

# Dirty all 300 partitions (every granule so full refresh + retirement executes without zero-copy slicing)
sql n \
	"UPDATE items SET val = val + 1 WHERE (id % 64) = 11" \
	"VACUUM (FREEZE) items" \
	"SELECT count(*) FROM sift._test_f2_partitions('items_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('items_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('items_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('items_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('items_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	>/dev/null || bail "dirty setup failed"

lsn2=$(sql n "SELECT pg_current_wal_insert_lsn()")
sql n "SELECT * FROM sift.maintain('items_pa')" >/dev/null || bail "derived maintain failed"
lsn3=$(sql n "SELECT pg_current_wal_insert_lsn()")
refresh_bytes=$(sql n "SELECT pg_wal_lsn_diff('$lsn3'::pg_lsn, '$lsn2'::pg_lsn)")
diag "derived refresh+retire WAL: ${refresh_bytes} bytes"

# Batched full 300-part F2.4 refresh + retirement is ~406 KB / 340 Generic records (vs 699 unbatched)
check "derived refresh+retirement WAL bytes bounded ($refresh_bytes <= 460000)" test "$refresh_bytes" -gt 0 -a "$refresh_bytes" -le 460000

if [[ $has_walinspect == t ]]; then
	wait_for "wal_flushed n" 10 || bail "WAL flush timed out"
	refresh_generic=$(sql n "SELECT coalesce(sum(count) FILTER (WHERE \"resource_manager/record_type\" = 'Generic'), 0)
		FROM pg_get_wal_stats('$lsn2'::pg_lsn, '$lsn3'::pg_lsn, false)")
	diag "derived refresh+retire Generic WAL records: $refresh_generic"
	# Unbatched baseline was 699 Generic records (300+ for retirement alone); batched is ~337
	check "derived refresh+retirement Generic WAL records bounded ($refresh_generic <= 420)" test "$refresh_generic" -gt 0 -a "$refresh_generic" -le 420
else
	skip 1 "pg_walinspect not installed"
fi

# Verify integrity on both base and derived indexes
col_errs=$(sql n "SELECT count(*) FROM sift.check('items_col', true)")
check "sift.check('items_col', true) reports 0 errors ($col_errs)" test "$col_errs" = "0"

pa_errs=$(sql n "SELECT count(*) FROM sift.check('items_pa', true)")
check "sift.check('items_pa', true) reports 0 errors ($pa_errs)" test "$pa_errs" = "0"

# Verify exact query parity against heap via EXCEPT ALL
diff_cnt=$(sql n "
	SET sift.enable_agg = on;
	CREATE TEMP TABLE res_idx AS
		SELECT grp, count(*) AS cnt, sum(val) AS total FROM items GROUP BY grp;
	SET sift.enable_agg = off;
	CREATE TEMP TABLE res_heap AS
		SELECT grp, count(*) AS cnt, sum(val) AS total FROM items GROUP BY grp;
	SELECT count(*) FROM (
		(SELECT * FROM res_idx EXCEPT ALL SELECT * FROM res_heap)
		UNION ALL
		(SELECT * FROM res_heap EXCEPT ALL SELECT * FROM res_idx)
	) d;" | tail -n 1)
check "derived preagg query matches heap via EXCEPT ALL (diff=$diff_cnt)" test "$diff_cnt" = "0"

# Let bounded idle tail shrink settle after the full refresh retired all 300 old parts,
# then verify the subsequent no-op maintain writes minimal WAL.
for ((pass = 1; pass <= 4; pass++)); do
	IFS='|' read -r before after < <(sql n "SELECT blocks_before, blocks_after FROM sift.maintain('items_pa')") \
		|| bail "idle shrink pass $pass failed"
	diag "idle shrink pass $pass: ${before} -> ${after} blocks"
	[[ $after -lt $before ]] || break
done

lsn4=$(sql n "SELECT pg_current_wal_lsn()")
sql n "SELECT * FROM sift.maintain('items_pa')" >/dev/null || bail "noop maintain failed"
lsn5=$(sql n "SELECT pg_current_wal_lsn()")
noop_bytes=$(sql n "SELECT pg_wal_lsn_diff('$lsn5'::pg_lsn, '$lsn4'::pg_lsn)")
diag "noop maintain WAL: ${noop_bytes} bytes"
check "noop maintain writes minimal WAL ($noop_bytes <= 16384)" test "$noop_bytes" -le 16384

finish
