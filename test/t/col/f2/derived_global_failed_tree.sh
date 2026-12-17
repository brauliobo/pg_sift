#!/usr/bin/env bash
# P0-2 regression: when contribution-tree construction fails at a higher level
# after lower-level nodes were written, tentative tree blocks must be released
# before legacy global-merge fallback rather than orphaned forever when the
# shared publication guard is disarmed.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 10

node_init dgft 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '32MB'
work_mem = '8MB'"
node_start dgft || bail "start dgft server"

sql dgft 'CREATE EXTENSION pg_sift_test CASCADE' >/dev/null || bail "install testing functions"

sql dgft <<'SQL' >/dev/null || bail "fixture setup failed"
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE items (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX items_col ON items USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

-- 41 partitions -> 32 initial L1 parts (2 L1 contrib nodes -> fails at level 2) + 8 failed rounds + 1 recovery round.
SELECT sift._test_f2_split_many('items_col', 1, NULL, 40, 100) \g /dev/null

INSERT INTO items (id, grp, val)
SELECT p * 100 + r, ((p + r) % 16) + 1, (p % 50) + r + 1
FROM generate_series(0, 31) p,
     generate_series(0, 31) r;

SELECT sift._test_f2_stage_flush('items_col') \g /dev/null
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('items_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('items_col') p
JOIN sift.parts('items_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null

ANALYZE items;

CREATE FUNCTION public.dgft_tree_state(
  regclass,
  OUT has_root bigint, OUT is_contrib_tree bigint, OUT depth bigint,
  OUT nnodes bigint, OUT nleaves bigint, OUT max_bucket_children bigint,
  OUT legacy_fallbacks bigint)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_preagg_contrib_tree_state';

CREATE FUNCTION public.dgft_parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SELECT ARRAY(SELECT format('%s|%s|%s', grp, cnt, sv) FROM (
    SELECT grp, count(*) AS cnt, sum(val) AS sv FROM items GROUP BY grp ORDER BY grp
  ) q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SELECT ARRAY(SELECT format('%s|%s|%s', grp, cnt, sv) FROM (
    SELECT grp, count(*) AS cnt, sum(val) AS sv FROM items GROUP BY grp ORDER BY grp
  ) q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
    UNION ALL
    (SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
  ) d;
  RETURN diffs = 0 AND cardinality(b) = 16;
END;
$$;
SQL

# Build initial global preagg while forcing level-2 failure after level-1 nodes are written.
row=$(sql dgft <<'SQL'
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_fail_contrib_level = 2;

SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
CREATE INDEX items_global_pa ON items USING sift_preagg (grp)
WITH (measures = 'count(*), sum(val)', granularity = 'global', refresh = 'manual');

SELECT st.has_root || '|' || st.is_contrib_tree || '|' || st.legacy_fallbacks || '|' ||
       CASE WHEN public.dgft_parity() THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('items_global_pa')) || '|' ||
       sp.used_blocks || '|' || sp.reusable_blocks || '|' || sp.high_water
FROM public.dgft_tree_state('items_global_pa') st,
     sift.space('items_global_pa') sp;
SQL
) || bail "initial failed-tree build failed"

row=$(tail -n 1 <<< "$row")
IFS='|' read -r i_root i_tree i_fb i_par i_errs i_used i_reuse i_hwm <<< "$row"
diag "initial failed-tree build: root=$i_root tree=$i_tree fb=$i_fb parity=$i_par errs=$i_errs used=$i_used reuse=$i_reuse hwm=$i_hwm"

check "forced level-2 failure fell back cleanly to legacy global root" test "$i_root" -eq 1 -a "$i_tree" -eq 0 -a "$i_fb" -ge 1
check "initial failed-tree build has exact query parity" test "$i_par" = "t"
check "initial failed-tree build has 0 leaked blocks (sift.check=$i_errs)" test "$i_errs" -eq 0

# Repeat 8 incremental refreshes with forced level-2 failure after L1 writes;
# space must stay bounded and sift.check must remain 0 on every round.
loop_row=$(sql dgft <<'SQL'
SET client_min_messages = warning;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_fail_contrib_level = 2;

CREATE TEMP TABLE space_log (
  round int,
  used_blocks bigint,
  high_water bigint,
  check_errs bigint,
  parity bool
);

DO $$
DECLARE
  p int;
  rec record;
  sp record;
  errs bigint;
BEGIN
  FOR p IN 32..39 LOOP
    INSERT INTO items (id, grp, val)
    SELECT p * 100 + r, ((p + r) % 16) + 1, (p % 50) + r + 1
    FROM generate_series(0, 31) r;

    PERFORM sift._test_f2_stage_flush('items_col');
    FOR rec IN SELECT part_id, key_lo FROM sift._test_f2_partitions('items_col') WHERE has_slab LOOP
      PERFORM sift._test_f2_slab_flush('items_col', rec.part_id, rec.key_lo);
      PERFORM sift._test_f2_compact('items_col', rec.part_id, rec.key_lo,
        (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
         FROM sift._test_f2_parts('items_col', rec.part_id, rec.key_lo) WHERE level = 0));
    END LOOP;

    PERFORM sift.maintain('items_global_pa');
    SELECT * INTO sp FROM sift.space('items_global_pa');
    SELECT count(*) INTO errs FROM sift.check('items_global_pa');
    INSERT INTO space_log VALUES (p - 31, sp.used_blocks, sp.high_water, errs, public.dgft_parity());
  END LOOP;
END $$;

SELECT count(*) || '|' || max(check_errs) || '|' || bool_and(parity)::text || '|' ||
       min(used_blocks) || '|' || max(used_blocks) || '|' ||
       (SELECT high_water FROM space_log WHERE round = 1) || '|' ||
       (SELECT high_water FROM space_log WHERE round = 8) || '|' ||
       (SELECT legacy_fallbacks FROM public.dgft_tree_state('items_global_pa'))
FROM space_log;
SQL
) || bail "repeated failed-tree refreshes failed"

loop_row=$(tail -n 1 <<< "$loop_row")
IFS='|' read -r nrounds max_errs all_par min_used max_used hwm1 hwm8 tot_fb <<< "$loop_row"
diag "8 failed-tree rounds: rounds=$nrounds max_errs=$max_errs parity=$all_par used=[$min_used,$max_used] hwm=($hwm1->$hwm8) fallbacks=$tot_fb"

check "all 8 failed-tree refresh rounds triggered fallback (fallbacks=$tot_fb == 8)" test "$nrounds" -eq 8 -a "$tot_fb" -eq 8
check "zero leaked blocks across all 8 failed-tree rounds (max_check_errs=$max_errs)" test "$max_errs" -eq 0
check "exact query parity across all 8 failed-tree rounds" test "$all_par" = "true"
# Reclaimed tentative tree blocks are reused instead of inflating high_water unboundedly.
hwm_growth=$((hwm8 - hwm1))
check "reclaimed space stays stable across repeated failed-tree rounds (hwm $hwm1 -> $hwm8, delta=$hwm_growth)" test "$hwm_growth" -le 128

# Recovery: re-enable normal level-2+ builds, append partition 40, and confirm contrib tree builds cleanly.
rec_row=$(sql dgft <<'SQL'
SET client_min_messages = warning;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_fail_contrib_level = 0;

INSERT INTO items (id, grp, val)
SELECT 40 * 100 + r, ((40 + r) % 16) + 1, (40 % 50) + r + 1
FROM generate_series(0, 31) r;

SELECT sift._test_f2_stage_flush('items_col') \g /dev/null
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('items_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('items_col') p
JOIN sift.parts('items_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
SELECT sift.maintain('items_global_pa') \g /dev/null

SELECT st.is_contrib_tree || '|' || st.depth || '|' || st.nleaves || '|' || st.legacy_fallbacks || '|' ||
       CASE WHEN public.dgft_parity() THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('items_global_pa'))
FROM public.dgft_tree_state('items_global_pa') st;
SQL
) || bail "recovery refresh failed"

rec_row=$(tail -n 1 <<< "$rec_row")
IFS='|' read -r r_tree r_depth r_leaves r_fb r_par r_errs <<< "$rec_row"
diag "recovery: tree=$r_tree depth=$r_depth leaves=$r_leaves fb=$r_fb parity=$r_par errs=$r_errs"

check "contrib tree recovers cleanly when failure clears (tree=$r_tree, depth=$r_depth)" test "$r_tree" -eq 1 -a "$r_depth" -eq 2
check "recovery maintains exact query parity" test "$r_par" = "t"
check "sift.check clean after recovery (errs=$r_errs)" test "$r_errs" -eq 0

finish
