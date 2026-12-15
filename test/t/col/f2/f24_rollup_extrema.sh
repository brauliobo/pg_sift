#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init f24ext 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
maintenance_work_mem = '8MB'
work_mem = '8MB'"
node_start f24ext || bail "start f24_rollup_extrema server"
sql f24ext 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"

# 3-level contribution tree (272 L1 parts) with min/max extrema + additive measures
# Two separate tables so each VACUUM keeps all 272 distinct L1 parts intact:
#  - records_nonext: delete a non-extreme row -> exact signed patch (6 children)
#  - records_min: delete the LAST global min row -> affected ancestor path only (34 <= 48 children)
out=$(sql f24ext <<'SQL' 2>&1
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=16';

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
    UNION ALL
    (SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
  ) d;
  RETURN diffs = 0;
END;
$$;

CREATE TABLE records_nonext (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX records_nonext_col ON records_nonext USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('records_nonext_col', 1, NULL, 271, 16) \g /dev/null

INSERT INTO records_nonext (id, grp, val)
SELECT g,
       CASE WHEN g <= 2 THEN 1 ELSE ((g / 16 + g) % 8) + 1 END,
       CASE
         WHEN g = 0 THEN 1
         WHEN g = 1 THEN 999999
         WHEN g = 2 THEN 250
         ELSE 100 + (g % 401)
       END
FROM generate_series(0, 4351) g;

SELECT sift._test_f2_stage_flush('records_nonext_col') \g /dev/null
SELECT sift._test_f2_slab_flush('records_nonext_col', part_id, key_lo)
FROM sift._test_f2_partitions('records_nonext_col') \g /dev/null
SELECT sift._test_f2_compact('records_nonext_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('records_nonext_col') p
JOIN sift.parts('records_nonext_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE records_nonext;

CREATE INDEX records_nonext_pa ON records_nonext USING sift_preagg (grp)
WITH (measures = 'count(*), sum(val), avg(val), min(val), max(val)',
      granularity = 'global', refresh = 'manual');

CREATE TABLE records_min (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX records_min_col ON records_min USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('records_min_col', 1, NULL, 271, 16) \g /dev/null

INSERT INTO records_min (id, grp, val)
SELECT id, grp, val FROM records_nonext;

SELECT sift._test_f2_stage_flush('records_min_col') \g /dev/null
SELECT sift._test_f2_slab_flush('records_min_col', part_id, key_lo)
FROM sift._test_f2_partitions('records_min_col') \g /dev/null
SELECT sift._test_f2_compact('records_min_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('records_min_col') p
JOIN sift.parts('records_min_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
ANALYZE records_min;

CREATE INDEX records_min_pa ON records_min USING sift_preagg (grp)
WITH (measures = 'count(*), sum(val), avg(val), min(val), max(val)',
      granularity = 'global', refresh = 'manual');

SELECT 'NPARTS=' || (SELECT count(*) FROM sift.parts('records_nonext_col')) || ':' ||
       (SELECT count(*) FROM sift.parts('records_min_col'));
SQL
) || { diag "$out"; bail "setup failed"; }
check "f24_rollup_extrema fixtures built (272 L1 parts each, 3-level tree)" grep -q 'NPARTS=272:272' <<< "$out"

# Step 1: Delete a NON-extreme row (id=2, val=250) -> exact signed patch path (extrema survive!)
out=$(sql f24ext <<'SQL' 2>&1
DELETE FROM records_nonext WHERE id = 2;
VACUUM records_nonext;

SELECT sift._test_f2_preagg_contrib_stats(true) \g /dev/null
SELECT sift.maintain('records_nonext_pa') \g /dev/null
SELECT 'NONEXT=' || contrib_children_merged || ':' || unchanged_payload_bytes_rewritten || ':' || base_granules_decoded || ':' ||
       (SELECT count(*) FROM sift.parts('records_nonext_col'))
FROM sift._test_f2_preagg_contrib_stats(false);

SELECT 'PARITY=' ||
  public.except_all_parity(
    'SELECT grp, count(*), sum(val), round(avg(val), 4), min(val), max(val) FROM records_nonext GROUP BY grp ORDER BY grp'
  ) || ':' || (SELECT count(*) FROM sift.check('records_nonext_pa'));
SQL
) || { diag "$out"; bail "non-extreme delete failed"; }

nonext=$(sed -n 's/^NONEXT=//p' <<< "$out" | head -n1)
parity=$(sed -n 's/^PARITY=//p' <<< "$out" | head -n1)
diag "nonext=$nonext parity=$parity"
IFS=: read -r ne_merged ne_rewritten ne_decoded ne_parts <<< "$nonext"
check "non-extreme delete kept 272 parts and used exact signed patch ($ne_merged <= 12 children)" \
  test "$ne_parts" -eq 272 -a "$ne_merged" -gt 0 -a "$ne_merged" -le 12
check "non-extreme delete rewrote 0 unchanged payload bytes ($ne_rewritten)" \
  test "$ne_rewritten" -eq 0
check "non-extreme delete decoded <= 1 base granule ($ne_decoded)" \
  test "$ne_decoded" -le 1
check "non-extreme delete EXCEPT ALL parity and sift.check = 0 ($parity)" \
  test "$parity" = "true:0"

# Step 2: Delete the LAST min(val) row (id=0, val=1) -> ONLY affected ancestor path rebuilt (<= 48 children)!
out=$(sql f24ext <<'SQL' 2>&1
DELETE FROM records_min WHERE id = 0;
VACUUM records_min;

SELECT sift._test_f2_preagg_contrib_stats(true) \g /dev/null
SELECT sift.maintain('records_min_pa') \g /dev/null
SELECT 'MIN_DEL=' || contrib_children_merged || ':' || unchanged_payload_bytes_rewritten || ':' || base_granules_decoded || ':' ||
       (SELECT count(*) FROM sift.parts('records_min_col'))
FROM sift._test_f2_preagg_contrib_stats(false);

SELECT 'PARITY=' ||
  public.except_all_parity(
    'SELECT grp, count(*), sum(val), round(avg(val), 4), min(val), max(val) FROM records_min GROUP BY grp ORDER BY grp'
  ) || ':' || (SELECT count(*) FROM sift.check('records_min_pa'));
SQL
) || { diag "$out"; bail "last-min delete failed"; }

mindel=$(sed -n 's/^MIN_DEL=//p' <<< "$out" | head -n1)
parity=$(sed -n 's/^PARITY=//p' <<< "$out" | head -n1)
diag "mindel=$mindel parity=$parity"
IFS=: read -r mn_merged mn_rewritten mn_decoded mn_parts <<< "$mindel"
check "last-min delete kept 272 parts and rebuilt ONLY affected path ($mn_merged <= 48 children)" \
  test "$mn_parts" -eq 272 -a "$mn_merged" -gt 0 -a "$mn_merged" -le 48
check "last-min delete rewrote 0 unchanged payload bytes ($mn_rewritten)" \
  test "$mn_rewritten" -eq 0
check "last-min delete decoded <= 2 base granules ($mn_decoded)" \
  test "$mn_decoded" -le 2
check "last-min delete EXCEPT ALL parity and sift.check = 0 ($parity)" \
  test "$parity" = "true:0"
