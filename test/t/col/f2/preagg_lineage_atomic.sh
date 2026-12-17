#!/usr/bin/env bash
# P0-3 regression: when granule-level compaction lineage relinking fails on a
# late rewrite run after an earlier carried prefix or earlier rewritten run,
# staged records and payloads must be discarded atomically before the caller
# falls back to full source rebuild (both serial refresh.c and parallel par.c),
# leaving exactly 1 covering record per granule, 0 overlaps, exact SQL parity,
# and sift.check() = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 15

node_init pla 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
sift.test_limits = 'f2_granule_rows=64'"
node_start pla || bail "start pla server"

sql pla 'CREATE EXTENSION pg_sift_test CASCADE' >/dev/null || bail "install testing functions"

sql pla <<'SQL' >/dev/null || bail "fixture setup failed"
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';

CREATE FUNCTION public.pla_coverage(
  regclass, bigint,
  OUT nrecords bigint, OUT ngranules bigint, OUT overlaps bigint,
  OUT gaps bigint, OUT max_cover bigint, OUT min_cover bigint)
  LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_derived_granule_coverage';

CREATE PROCEDURE public.pla_flush_l1(idx regclass)
LANGUAGE plpgsql AS $$
DECLARE
  p record;
  gens bigint[];
BEGIN
  PERFORM sift._test_f2_stage_flush(idx);
  FOR p IN SELECT part_id, key_lo, has_slab FROM sift._test_f2_partitions(idx) LOOP
    IF p.has_slab THEN
      PERFORM sift._test_f2_slab_flush(idx, p.part_id, p.key_lo);
    END IF;
    SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] INTO gens
    FROM sift._test_f2_parts(idx, p.part_id, p.key_lo) WHERE level = 0;
    IF gens IS NOT NULL AND cardinality(gens) > 0 THEN
      PERFORM sift._test_f2_compact(idx, p.part_id, p.key_lo, gens);
    END IF;
  END LOOP;
END $$;

CREATE FUNCTION public.pla_exact_parity(q text) RETURNS boolean
LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
  diff_count bigint;
BEGIN
  DROP TABLE IF EXISTS _sift_res, _pg_res;
  CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
  CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
  EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
  SELECT count(*) INTO diff_count FROM (
    (SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
    UNION ALL
    (SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
  ) d;
  RETURN diff_count = 0 AND (SELECT count(*) FROM _pg_res) > 0;
END $$;

-- Case 1 (serial refresh.c, carried prefix + late rewrite failure):
--   Part A (1..256, 4 granules): clean -> carried prefix (out_gran 0..3)
--   Part B (1001..1256, 4 granules): has DV -> rewritten run (out_gran 4..7), forced to fail!
CREATE TABLE facts (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

INSERT INTO facts SELECT i, i % 7, i % 19 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts_col');
INSERT INTO facts SELECT 1000 + i, i % 7, i % 23 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts_col');

DELETE FROM facts WHERE id = 1001;
VACUUM facts;

CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');
SELECT sift.maintain('facts_pa') \g /dev/null
SQL

s1=$(sql pla <<'SQL'
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 0;

SELECT done FROM sift._test_f2_compact('facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
   FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1)) \g /dev/null

SET sift.test_fail_relink_rewrite = 5;
SELECT sift.maintain('facts_pa') \g /dev/null
SET sift.test_fail_relink_rewrite = 0;

WITH l2 AS (
  SELECT part_gen FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2 LIMIT 1
)
SELECT c.nrecords || '|' || c.ngranules || '|' || c.overlaps || '|' || c.gaps || '|' ||
       c.min_cover || '|' || c.max_cover || '|' ||
       CASE WHEN public.pla_exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp ORDER BY grp') THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('facts_pa'))
FROM l2, public.pla_coverage('facts_pa', l2.part_gen) c;
SQL
) || bail "case 1 (serial carried prefix + late rewrite fail) failed"

s1=$(tail -n 1 <<< "$s1")
IFS='|' read -r s1_nrec s1_ng s1_ov s1_gap s1_min s1_max s1_par s1_errs <<< "$s1"
diag "case1 serial carried+fail: nrec=$s1_nrec ng=$s1_ng overlaps=$s1_ov gaps=$s1_gap cover=[$s1_min,$s1_max] parity=$s1_par errs=$s1_errs"

check "case1 serial: compacted L2 part covers all 8 granules" test "$s1_nrec" -ge 1 -a "$s1_ng" -eq 8
check "case1 serial: zero overlapping or gapped granule ranges (overlaps=$s1_ov, gaps=$s1_gap)" test "$s1_ov" -eq 0 -a "$s1_gap" -eq 0
check "case1 serial: every granule covered by exactly 1 record (min=$s1_min, max=$s1_max)" test "$s1_min" -eq 1 -a "$s1_max" -eq 1
check "case1 serial: exact SQL parity after fallback rebuild" test "$s1_par" = "t"
check "case1 serial: sift.check clean (errs=$s1_errs)" test "$s1_errs" -eq 0

# Case 2 (serial refresh.c, earlier staged rewrite + late rewrite failure):
#   Part A (1..256): has DV -> rewritten run 0 (out_gran 0..3) writes & stages a payload
#   Part B (1001..1256): has DV -> rewritten run 1 (out_gran 4..7) fails -> staged payload must be released!
s2=$(sql pla <<'SQL'
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 0;

CREATE TABLE facts_rw (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_rw_col ON facts_rw USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

INSERT INTO facts_rw SELECT i, i % 7, i % 19 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts_rw_col');
INSERT INTO facts_rw SELECT 1000 + i, i % 7, i % 23 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts_rw_col');

DELETE FROM facts_rw WHERE id IN (1, 1001);
VACUUM facts_rw;

CREATE INDEX facts_rw_pa ON facts_rw USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');
SELECT sift.maintain('facts_rw_pa') \g /dev/null

SELECT done FROM sift._test_f2_compact('facts_rw_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
   FROM sift._test_f2_parts('facts_rw_col', 1, NULL) WHERE level = 1)) \g /dev/null

SET sift.test_fail_relink_rewrite = 5;
SELECT sift.maintain('facts_rw_pa') \g /dev/null
SET sift.test_fail_relink_rewrite = 0;

WITH l2 AS (
  SELECT part_gen FROM sift._test_f2_parts('facts_rw_col', 1, NULL) WHERE level = 2 LIMIT 1
)
SELECT c.nrecords || '|' || c.ngranules || '|' || c.overlaps || '|' || c.gaps || '|' ||
       c.min_cover || '|' || c.max_cover || '|' ||
       CASE WHEN public.pla_exact_parity('SELECT grp, count(*), sum(val) FROM facts_rw GROUP BY grp ORDER BY grp') THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('facts_rw_pa'))
FROM l2, public.pla_coverage('facts_rw_pa', l2.part_gen) c;
SQL
) || bail "case 2 (serial staged rewrite + late rewrite fail) failed"

s2=$(tail -n 1 <<< "$s2")
IFS='|' read -r s2_nrec s2_ng s2_ov s2_gap s2_min s2_max s2_par s2_errs <<< "$s2"
diag "case2 serial staged+fail: nrec=$s2_nrec ng=$s2_ng overlaps=$s2_ov gaps=$s2_gap cover=[$s2_min,$s2_max] parity=$s2_par errs=$s2_errs"

check "case2 staged-rewrite: compacted L2 part covers all 8 granules" test "$s2_nrec" -ge 1 -a "$s2_ng" -eq 8
check "case2 staged-rewrite: zero overlapping or gapped ranges (overlaps=$s2_ov, gaps=$s2_gap)" test "$s2_ov" -eq 0 -a "$s2_gap" -eq 0
check "case2 staged-rewrite: every granule covered by exactly 1 record (min=$s2_min, max=$s2_max)" test "$s2_min" -eq 1 -a "$s2_max" -eq 1
check "case2 staged-rewrite: exact SQL parity after fallback rebuild" test "$s2_par" = "t"
check "case2 staged-rewrite: sift.check clean with 0 leaked staged payloads (errs=$s2_errs)" test "$s2_errs" -eq 0

# Case 3 (parallel par.c PART_LINEAGE path): compacted source with carried prefix + late rewrite failure
# alongside a new dirty L1 part in partition 2 so parallel workers run while leader executes PART_LINEAGE.
s3=$(sql pla <<'SQL'
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.4';
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;

CREATE TABLE facts2 (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts2_col ON facts2 USING sift_col (id, grp, val)
WITH (key_order = 'id', preagg = 'off', track_changes = 'id');
SELECT sift._test_f2_split_many('facts2_col', 1, NULL, 1, 10000) \g /dev/null

INSERT INTO facts2 SELECT i, i % 7, i % 19 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts2_col');
INSERT INTO facts2 SELECT 1000 + i, i % 7, i % 23 + 1 FROM generate_series(1, 256) i;
CALL public.pla_flush_l1('facts2_col');

DELETE FROM facts2 WHERE id = 1001;
VACUUM facts2;

CREATE INDEX facts2_pa ON facts2 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'granule', refresh = 'manual');
SELECT sift.maintain('facts2_pa') \g /dev/null

-- Compact partition 1's 2 L1 parts into 1 L2 part with 1:1 lineage.
SELECT done FROM sift._test_f2_compact('facts2_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[]
   FROM sift._test_f2_parts('facts2_col', 1, NULL) WHERE level = 1)) \g /dev/null

-- Add a dirty L1 part in partition 2 so parallel refresh launches workers alongside PART_LINEAGE.
INSERT INTO facts2 SELECT 10000 + i, i % 7, i % 31 + 1 FROM generate_series(1, 512) i;
CALL public.pla_flush_l1('facts2_col');
VACUUM facts2;

SET sift.test_fail_relink_rewrite = 5;
SELECT sift.maintain('facts2_pa') \g /dev/null
SET sift.test_fail_relink_rewrite = 0;

WITH l2 AS (
  SELECT part_gen FROM sift._test_f2_parts('facts2_col', 1, NULL) WHERE level = 2 LIMIT 1
)
SELECT c.nrecords || '|' || c.ngranules || '|' || c.overlaps || '|' || c.gaps || '|' ||
       c.min_cover || '|' || c.max_cover || '|' ||
       CASE WHEN public.pla_exact_parity('SELECT grp, count(*), sum(val) FROM facts2 GROUP BY grp ORDER BY grp') THEN 't' ELSE 'f' END || '|' ||
       (SELECT count(*) FROM sift.check('facts2_pa'))
FROM l2, public.pla_coverage('facts2_pa', l2.part_gen) c;
SQL
) || bail "case 3 (parallel PART_LINEAGE late rewrite fail) failed"

s3=$(tail -n 1 <<< "$s3")
IFS='|' read -r s3_nrec s3_ng s3_ov s3_gap s3_min s3_max s3_par s3_errs <<< "$s3"
diag "case3 parallel carried+fail: nrec=$s3_nrec ng=$s3_ng overlaps=$s3_ov gaps=$s3_gap cover=[$s3_min,$s3_max] parity=$s3_par errs=$s3_errs"

check "case3 parallel: compacted L2 part covers all 8 granules" test "$s3_nrec" -ge 1 -a "$s3_ng" -eq 8
check "case3 parallel: zero overlapping or gapped ranges (overlaps=$s3_ov, gaps=$s3_gap)" test "$s3_ov" -eq 0 -a "$s3_gap" -eq 0
check "case3 parallel: every granule covered by exactly 1 record (min=$s3_min, max=$s3_max)" test "$s3_min" -eq 1 -a "$s3_max" -eq 1
check "case3 parallel: exact SQL parity after fallback rebuild" test "$s3_par" = "t"
check "case3 parallel: sift.check clean (errs=$s3_errs)" test "$s3_errs" -eq 0

finish
