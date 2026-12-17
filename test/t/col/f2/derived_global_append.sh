#!/usr/bin/env bash
# P0-1 regression: repeated 1-part appends onto a 500-part global preagg must
# absorb into the rightmost contribution-tree bucket at each level instead of
# spawning singleton buckets that exhaust the 5-level limit and fall back to
# legacy global merge.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 9

node_init dga 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '32MB'
work_mem = '8MB'"
node_start dga || bail "start dga server"

sql dga 'CREATE EXTENSION pg_sift_test CASCADE' >/dev/null || bail "install testing functions"

sql dga <<'SQL' >/dev/null || bail "fixture setup failed"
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

-- 564 partitions (stride 10): 500 initial parts + 64 sequential 1-part appends.
SELECT sift._test_f2_split_many('items_col', 1, NULL, 563, 10) \g /dev/null

INSERT INTO items (id, grp, val)
SELECT p * 10 + r, ((p + r) % 16) + 1, (p % 100) + r + 1
FROM generate_series(0, 499) p,
     generate_series(0, 3) r;

SELECT sift._test_f2_stage_flush('items_col') \g /dev/null
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col') WHERE has_slab \g /dev/null
SELECT sift._test_f2_compact('items_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('items_col') p
JOIN sift.parts('items_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null

ANALYZE items;

CREATE FUNCTION public.dga_tree_state(
  regclass,
  OUT has_root bigint, OUT is_contrib_tree bigint, OUT depth bigint,
  OUT nnodes bigint, OUT nleaves bigint, OUT max_bucket_children bigint,
  OUT legacy_fallbacks bigint)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_preagg_contrib_tree_state';

CREATE FUNCTION public.dga_parity() RETURNS boolean LANGUAGE plpgsql AS $$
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

SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
CREATE INDEX items_global_pa ON items USING sift_preagg (grp)
WITH (measures = 'count(*), sum(val)', granularity = 'global', refresh = 'manual');
SQL

init_row=$(sql dga "SELECT has_root || '|' || is_contrib_tree || '|' || depth || '|' || nleaves || '|' || legacy_fallbacks || '|' || CASE WHEN public.dga_parity() THEN 't' ELSE 'f' END FROM public.dga_tree_state('items_global_pa')")
IFS='|' read -r i_root i_tree i_depth i_leaves i_fb i_par <<< "$init_row"
diag "initial: root=$i_root tree=$i_tree depth=$i_depth leaves=$i_leaves fallbacks=$i_fb parity=$i_par"

check "initial 500-part tree has depth 3 and 0 fallbacks" test "$i_root" -eq 1 -a "$i_tree" -eq 1 -a "$i_depth" -eq 3 -a "$i_leaves" -eq 500 -a "$i_fb" -eq 0
check "initial 500-part global preagg matches native SQL" test "$i_par" = "t"

# Perform 64 sequential 1-part appends and verify depth, bounded merges, and 0 fallbacks on every step.
append_row=$(sql dga <<'SQL'
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TEMP TABLE step_log (
  step int,
  is_tree bigint,
  depth bigint,
  merges bigint,
  fallbacks bigint
);

DO $$
DECLARE
  p int;
  rec record;
  st record;
  cs record;
BEGIN
  FOR p IN 500..563 LOOP
    INSERT INTO items (id, grp, val)
    SELECT p * 10 + r, ((p + r) % 16) + 1, (p % 100) + r + 1
    FROM generate_series(0, 3) r;

    PERFORM sift._test_f2_stage_flush('items_col');
    FOR rec IN SELECT part_id, key_lo FROM sift._test_f2_partitions('items_col') WHERE has_slab LOOP
      PERFORM sift._test_f2_slab_flush('items_col', rec.part_id, rec.key_lo);
      PERFORM sift._test_f2_compact('items_col', rec.part_id, rec.key_lo,
        (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
         FROM sift._test_f2_parts('items_col', rec.part_id, rec.key_lo) WHERE level = 0));
    END LOOP;

    PERFORM sift._test_f2_preagg_contrib_stats(true);
    PERFORM sift.maintain('items_global_pa');
    SELECT * INTO cs FROM sift._test_f2_preagg_contrib_stats(false);
    SELECT * INTO st FROM public.dga_tree_state('items_global_pa');
    INSERT INTO step_log VALUES (p - 499, st.is_contrib_tree, st.depth, cs.contrib_children_merged, st.legacy_fallbacks);
  END LOOP;
END $$;

SELECT count(*) || '|' || min(is_tree) || '|' || min(depth) || '|' || max(depth) || '|' ||
       max(merges) || '|' || max(fallbacks) || '|' ||
       (SELECT nleaves FROM public.dga_tree_state('items_global_pa')) || '|' ||
       (SELECT max_bucket_children FROM public.dga_tree_state('items_global_pa')) || '|' ||
       CASE WHEN public.dga_parity() THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('items_global_pa'))
FROM step_log;
SQL
) || bail "64 sequential appends failed"

append_row=$(tail -n 1 <<< "$append_row")
IFS='|' read -r nsteps min_tree min_depth max_depth max_merges max_fb end_leaves max_bch end_par check_errs <<< "$append_row"
diag "after 64 appends: steps=$nsteps min_tree=$min_tree depth=[$min_depth,$max_depth] max_merges=$max_merges fallbacks=$max_fb leaves=$end_leaves max_bucket_children=$max_bch parity=$end_par check_errs=$check_errs"

check "all 64 sequential 1-part appends completed (leaves=$end_leaves)" test "$nsteps" -eq 64 -a "$end_leaves" -eq 564
check "every append kept contribution tree active (min_tree=$min_tree)" test "$min_tree" -eq 1
check "tree depth stayed 3 across all 64 appends (min=$min_depth, max=$max_depth)" test "$min_depth" -eq 3 -a "$max_depth" -eq 3
check "zero legacy global-merge fallbacks across all 64 appends (fallbacks=$max_fb)" test "$max_fb" -eq 0
check "child merges per append stayed bounded (max=$max_merges <= 32, max_bucket_children=$max_bch <= 16)" test "$max_merges" -gt 0 -a "$max_merges" -le 32 -a "$max_bch" -le 16
check "final global preagg matches native SQL" test "$end_par" = "t"
check "sift.check clean after 64 appends (errs=$check_errs)" test "$check_errs" -eq 0

finish
