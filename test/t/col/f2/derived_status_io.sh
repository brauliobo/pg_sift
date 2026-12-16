#!/usr/bin/env bash
# Bounded O(1) sift.status() / sift.health() diagnostics (<= 32 combined base+derived pages):
# 1) Compare 16 vs 1,024 granules (including sliced payloads & external epoch chains).
# 2) Assert <= 32 combined base+derived logical page accesses per named status()/health() call.
# 3) Assert 0 dirty-plan builds, 0 full ledger walks, and 0 external epoch page reads across
#    clean / dirty / refreshed / lookup-changed / detached / legacy-unpopulated states.
# 4) Verify exact slack_bytes agreement with deduplicated physical payloads and sift.check().
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10

node_init n 2 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start n || bail "node start failed"

sql n "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION public.diag_work(OUT dirty_plans int8, OUT full_walks int8, OUT epoch_pages int8)
		RETURNS record AS '\$libdir/pg_sift', 'sift_test_derived_diag_work' LANGUAGE C" \
	"CREATE FUNCTION public.ledger_work(OUT pages int8, OUT records int8)
		RETURNS record AS '\$libdir/pg_sift', 'sift_test_ledger_work' LANGUAGE C" \
	"CREATE FUNCTION public.v3_state(regclass, OUT is_v3 bool, OUT levels int, OUT nleaves int,
		OUT val_ver bigint, OUT val_cnt int, OUT res_gen bigint, OUT res_gran int)
		RETURNS record AS '\$libdir/pg_sift', 'sift_test_derived_v3_state' LANGUAGE C" \
	"CREATE FUNCTION public.v3_root_blk(rel regclass) RETURNS int8 LANGUAGE sql AS \$\$
		SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b,
			LATERAL sift._test_page(rel, b) p
		WHERE p.type = 50 ORDER BY p.gen DESC, b DESC LIMIT 1;
	\$\$" >/dev/null || bail "helper setup failed"

# 16 granules (1,024 rows)
sql n \
	"CREATE TABLE s16 (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL)" \
	"INSERT INTO s16 SELECT g, g % 8, (g % 97) + 1 FROM generate_series(0, 1023) g" \
	"VACUUM (FREEZE, ANALYZE) s16" \
	"CREATE INDEX s16_col ON s16 USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"CREATE INDEX s16_pa ON s16 USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" \
	>/dev/null || bail "s16 setup failed"

# 1,024 granules across 256 L1 parts (> EPOCH_CAP=253 => external epoch chain) + sliced payloads
sql n \
	"CREATE TABLE s1024 (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL)" \
	"CREATE INDEX s1024_col ON s1024 USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"SELECT sift._test_f2_split_many('s1024_col', 1, NULL, 255, 256)" \
	"INSERT INTO s1024 SELECT g, g % 8, (g % 97) + 1 FROM generate_series(0, 65535) g" \
	"VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) s1024" \
	"SELECT count(*) FROM sift._test_f2_partitions('s1024_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('s1024_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('s1024_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('s1024_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('s1024_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	"CREATE INDEX s1024_pa ON s1024 USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" \
	"DELETE FROM s1024 WHERE id IN (64, 256 * 100 + 128, 256 * 200 + 64)" \
	"VACUUM s1024" \
	"SELECT * FROM sift.maintain('s1024_pa')" \
	>/dev/null || bail "s1024 setup failed"

# Measure one named status() + health() pair in a single session and return:
# status_pages|health_pages|dirty_plans|full_walks|epoch_pages|ledger_records|state|dirty_granules|has_lag
measure_diag() {
	local base=$1
	local derived=$2
	sql n <<SQL | tail -n 1
SET stats_fetch_consistency = none;
SELECT * FROM sift.status('$derived') \\g /dev/null
SELECT pg_stat_force_next_flush() \\g /dev/null
SELECT * FROM public.diag_work() \\g /dev/null
SELECT * FROM public.ledger_work() \\g /dev/null

SELECT coalesce(pg_stat_get_blocks_fetched(to_regclass('$base')), 0)
     + pg_stat_get_blocks_fetched('$derived'::regclass) AS p0 \\gset
SELECT state, coalesce(dirty_granules::text, 'NULL') AS dg
  FROM sift.status('$derived') \\gset st_
SELECT pg_stat_force_next_flush() \\g /dev/null
SELECT coalesce(pg_stat_get_blocks_fetched(to_regclass('$base')), 0)
     + pg_stat_get_blocks_fetched('$derived'::regclass) AS p1 \\gset

SELECT EXISTS (SELECT 1 FROM sift.health('$derived') WHERE check_name = 'derived_lag') AS lag
  \\gset hl_
SELECT pg_stat_force_next_flush() \\g /dev/null
SELECT coalesce(pg_stat_get_blocks_fetched(to_regclass('$base')), 0)
     + pg_stat_get_blocks_fetched('$derived'::regclass) AS p2 \\gset

SELECT (:p1 - :p0) || '|' || (:p2 - :p1) || '|' ||
       d.dirty_plans || '|' || d.full_walks || '|' || d.epoch_pages || '|' ||
       l.records || '|' || :'st_state' || '|' || :'st_dg' || '|' || :'hl_lag'
  FROM public.diag_work() d, public.ledger_work() l;
SQL
}

# 1. Verify s1024 has external epochs (> 253 validated parts), exact slack_bytes, and passes sift.check()
out=$(sql n "
	WITH vs AS (SELECT val_cnt FROM public.v3_state('s1024_pa')),
	p AS (SELECT DISTINCT part_gen, bytes FROM sift.parts('s1024_pa') WHERE bytes > 0),
	expected AS (SELECT coalesce(sum((((bytes + 8191) / 8192) * 8192) - bytes), 0) AS expected_slack FROM p),
	st AS (SELECT slack_bytes FROM sift.status('s1024_pa'))
	SELECT vs.val_cnt > 253, st.slack_bytes = e.expected_slack,
	       (SELECT count(*) FROM sift.check('s1024_pa', true)) = 0
	FROM vs, expected e, st" | tail -n 1)
check "1,024-granule fixture has external epochs, exact slack_bytes, and passes sift.check()" \
	test "$out" = "t|t|t"

# 2. Clean 16 granules
m16=$(measure_diag s16_col s16_pa)
IFS='|' read -r s16_sp s16_hp s16_dp s16_fw s16_ep s16_lr s16_st s16_dg s16_lag <<< "$m16"
out="$m16"
check "16 granules clean: <=32 pages, 0 plans/walks/epochs, dirty_granules=0" \
	test "$s16_sp" -le 32 -a "$s16_hp" -le 32 -a "$s16_dp" -eq 0 -a "$s16_fw" -eq 0 -a "$s16_ep" -eq 0 -a "$s16_lr" -eq 0 -a "$s16_st" = "ready" -a "$s16_dg" = "0" -a "$s16_lag" = "f"

# 3. Clean 1,024 granules (with sliced payloads & external epochs)
m1024=$(measure_diag s1024_col s1024_pa)
IFS='|' read -r s1k_sp s1k_hp s1k_dp s1k_fw s1k_ep s1k_lr s1k_st s1k_dg s1k_lag <<< "$m1024"
out="$m1024"
check "1,024 granules clean: <=32 pages, 0 plans/walks/epochs, dirty_granules=0" \
	test "$s1k_sp" -le 32 -a "$s1k_hp" -le 32 -a "$s1k_dp" -eq 0 -a "$s1k_fw" -eq 0 -a "$s1k_ep" -eq 0 -a "$s1k_lr" -eq 0 -a "$s1k_st" = "ready" -a "$s1k_dg" = "0" -a "$s1k_lag" = "f"

# 4. Dirty 1,024 granules
sql n "DELETE FROM s1024 WHERE id = 256 * 50 + 5" "VACUUM s1024" >/dev/null || bail "dirty s1024 failed"
m1024_dirty=$(measure_diag s1024_col s1024_pa)
IFS='|' read -r d_sp d_hp d_dp d_fw d_ep d_lr d_st d_dg d_lag <<< "$m1024_dirty"
out="$m1024_dirty"
check "1,024 granules dirty: <=32 pages, 0 plans/walks/epochs, dirty_granules=NULL, derived_lag=t" \
	test "$d_sp" -le 32 -a "$d_hp" -le 32 -a "$d_dp" -eq 0 -a "$d_fw" -eq 0 -a "$d_ep" -eq 0 -a "$d_lr" -eq 0 -a "$d_st" = "ready" -a "$d_dg" = "NULL" -a "$d_lag" = "t"

# 5. Refreshed 1,024 granules
sql n "SELECT * FROM sift.maintain('s1024_pa')" >/dev/null || bail "refresh s1024 failed"
m1024_ref=$(measure_diag s1024_col s1024_pa)
IFS='|' read -r r_sp r_hp r_dp r_fw r_ep r_lr r_st r_dg r_lag <<< "$m1024_ref"
out="$m1024_ref"
check "1,024 granules refreshed: <=32 pages, 0 plans/walks/epochs, dirty_granules=0, derived_lag=f" \
	test "$r_sp" -le 32 -a "$r_hp" -le 32 -a "$r_dp" -eq 0 -a "$r_fw" -eq 0 -a "$r_ep" -eq 0 -a "$r_lr" -eq 0 -a "$r_st" = "ready" -a "$r_dg" = "0" -a "$r_lag" = "f"

out=$(sql n "SELECT count(*) FROM sift.check('s1024_pa', true)")
check "1,024 granules refreshed passes deep sift.check()" test "$out" = "0"

# 6. Lookup-changed state
sql n \
	"CREATE TABLE lk_nodes (node_id int PRIMARY KEY, family text NOT NULL)" \
	"CREATE TABLE lk_labels (rule_id int PRIMARY KEY, family text NOT NULL, raw_key text NOT NULL, label text NOT NULL)" \
	"INSERT INTO lk_nodes SELECT i, 'f' || i FROM generate_series(0, 7) i" \
	"INSERT INTO lk_labels SELECT i + 1, 'f' || i, 'k1', 'lbl_' || i FROM generate_series(0, 7) i" \
	"CREATE INDEX lk_nodes_col ON lk_nodes USING sift_col (node_id, family) WITH (preagg = 'off')" \
	"CREATE INDEX lk_labels_col ON lk_labels USING sift_col (rule_id, family, raw_key, label) WITH (preagg = 'off')" \
	"CREATE TABLE s_lk (id int PRIMARY KEY, node_id int NOT NULL, payload jsonb NOT NULL)" \
	"INSERT INTO s_lk SELECT g, g % 8, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', (g % 50) + 1))) FROM generate_series(0, 36863) g" \
	"VACUUM (FREEZE, ANALYZE) s_lk, lk_nodes, lk_labels" \
	"CREATE INDEX s_lk_col ON s_lk USING sift_col (id, node_id, payload) WITH (key_order = 'id', preagg = 'off', track_changes = 'id', paths = 'payload.items[]{key text, score int4}')" \
	"CREATE INDEX s_lk_pa ON s_lk USING sift_preagg (node_id) WITH (granularity = 'granule', refresh = 'manual', unnest = 'payload.items', dims = 'label', measures = 'count(*), sum(score)', list_lookup = 'node_id -> lk_nodes(node_id, family) | lk_labels(family, raw_key=key) -> (label)')" \
	"UPDATE lk_labels SET label = label || '_v2' WHERE family = 'f0'" \
	>/dev/null || bail "lookup setup failed"

m_lk=$(measure_diag s_lk_col s_lk_pa)
IFS='|' read -r lk_sp lk_hp lk_dp lk_fw lk_ep lk_lr lk_st lk_dg lk_lag <<< "$m_lk"
out="$m_lk"
check "lookup-changed: <=32 pages, 0 plans/walks/epochs, dirty_granules=NULL, derived_lag=t" \
	test "$lk_sp" -le 32 -a "$lk_hp" -le 32 -a "$lk_dp" -eq 0 -a "$lk_fw" -eq 0 -a "$lk_ep" -eq 0 -a "$lk_lr" -eq 0 -a "$lk_st" = "ready" -a "$lk_dg" = "NULL" -a "$lk_lag" = "t"

sql n "SELECT * FROM sift.maintain('s_lk_pa')" >/dev/null || bail "lookup maintain failed"
m_lk_clean=$(measure_diag s_lk_col s_lk_pa)
IFS='|' read -r lkc_sp lkc_hp lkc_dp lkc_fw lkc_ep lkc_lr lkc_st lkc_dg lkc_lag <<< "$m_lk_clean"
out="$m_lk_clean"
check "lookup-refreshed: <=32 pages, 0 plans/walks/epochs, dirty_granules=0, derived_lag=f" \
	test "$lkc_sp" -le 32 -a "$lkc_hp" -le 32 -a "$lkc_dp" -eq 0 -a "$lkc_fw" -eq 0 -a "$lkc_ep" -eq 0 -a "$lkc_lr" -eq 0 -a "$lkc_st" = "ready" -a "$lkc_dg" = "0" -a "$lkc_lag" = "f"

# 7. Detached state
sql n \
	"CREATE TABLE s_det (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL)" \
	"INSERT INTO s_det SELECT g, g % 4, g FROM generate_series(0, 511) g" \
	"VACUUM (FREEZE, ANALYZE) s_det" \
	"CREATE INDEX s_det_col ON s_det USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off')" \
	"CREATE INDEX s_det_pa ON s_det USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" \
	"DELETE FROM pg_depend WHERE classid = 'pg_class'::regclass AND refclassid = 'pg_class'::regclass AND objid = 's_det_pa'::regclass AND refobjid = 's_det_col'::regclass AND deptype = 'n'" \
	"DROP INDEX s_det_col" >/dev/null || bail "detached setup failed"

m_det=$(measure_diag s_det_col s_det_pa)
IFS='|' read -r det_sp det_hp det_dp det_fw det_ep det_lr det_st det_dg det_lag <<< "$m_det"
out="$m_det"
check "detached: <=32 pages, 0 plans/walks/epochs, state=detached" \
	test "$det_sp" -le 32 -a "$det_hp" -le 32 -a "$det_dp" -eq 0 -a "$det_fw" -eq 0 -a "$det_ep" -eq 0 -a "$det_lr" -eq 0 -a "$det_st" = "detached" -a "$det_dg" = "0" -a "$det_lag" = "f"

# 8. Legacy unpopulated summary (clear DERIVED_ROOT_V3_HAS_DIAG bit 5 on s16_pa): slack_bytes=NULL, still <=32 pages and check=0
out=$(sql n <<'SQL' | tail -n 1
SELECT public.v3_root_blk('s16_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('s16_pa', :rblk, 24 + 64 + 64, 1, 4) \g /dev/null
SELECT state = 'ready', slack_bytes IS NULL, dirty_granules = 0,
       (SELECT count(*) FROM sift.check('s16_pa', true)) = 0
FROM sift.status('s16_pa');
SQL
)
check "legacy unpopulated summary reports slack_bytes=NULL, dirty_granules=0, and passes sift.check()" \
	test "$out" = "t|t|t|t"

diag "16g clean:  status=${s16_sp}p health=${s16_hp}p (plans=${s16_dp} walks=${s16_fw} epochs=${s16_ep})"
diag "1024g clean: status=${s1k_sp}p health=${s1k_hp}p (plans=${s1k_dp} walks=${s1k_fw} epochs=${s1k_ep})"
diag "1024g dirty: status=${d_sp}p health=${d_hp}p (plans=${d_dp} walks=${d_fw} epochs=${d_ep})"

finish
