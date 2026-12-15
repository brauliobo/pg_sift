\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';

-- Permanent generic table: 24 full granules x 512 rows = 12,288 rows.
-- Key-ordered by (grp_id, id) so groups are clustered in canonical order,
-- string column cat is dictionary-coded in the base part, and active_flag
-- is true only on granules 0..3 (first 2,048 rows) so 20 of 24 granules are
-- completely eliminated by the partial preagg predicate.
CREATE TABLE facts (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  cat text NOT NULL,
  active_flag int NOT NULL,
  m1 int NOT NULL,
  m2 float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, grp_id, cat, active_flag, m1, m2)
SELECT g,
       (g / 256) + 1,
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta','eta','theta','iota','kappa','lambda','mu'])[1 + ((g / 256) % 12)],
       CASE WHEN g < 2048 THEN 1 ELSE 0 END,
       (g % 97) + 1,
       ((g % 53) + 1) * 0.5
FROM generate_series(0, 12287) g;

CREATE INDEX facts_col ON facts USING sift_col (id, grp_id, cat, active_flag, m1, m2)
WITH (key_order = 'grp_id, id', preagg = 'off', track_changes = 'id');

VACUUM (FREEZE, ANALYZE) facts;

SELECT count(*) >= 1 AS base_parts_ok, sum(granules) = 24 AS base_granules_ok
FROM sift.parts('facts_col') WHERE kind = 'immutable';

-- Exact EXCEPT ALL parity helper comparing sift execution against native PG.
CREATE FUNCTION pg_temp.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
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
    (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
    UNION ALL
    (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
  ) d;
  RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

-- Gate 1: Unchanged part dictionary-code passthrough + clustered group probe scaling.
-- 12,288 rows with 48 distinct (grp_id, cat) groups clustered in 256-row runs across 24 granules.
SELECT sift._test_f2_preagg_build_stats(true) \g /dev/null
CREATE INDEX facts_pa_dict_clustered ON facts USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)');

SELECT 'gate1_dict_passthrough_and_clustered_probes',
       dict_reverse_lookups = 0 AS zero_dict_reverse_lookups,
       engine_probes > 0 AND engine_probes <= 128 AS probes_scale_with_groups
FROM sift._test_f2_preagg_build_stats(true);

SELECT 'gate1_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts
  GROUP BY grp_id, cat
  ORDER BY grp_id, cat
$$);

SELECT 'gate1_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_dict_clustered');

-- Gate 2: Global preagg (part-level streaming + canonical key order skip-sort) + 0-dim cube fast path.
SELECT sift._test_f2_preagg_build_stats(true) \g /dev/null
CREATE INDEX facts_pa_global ON facts USING sift_preagg (grp_id, cat)
WITH (granularity = 'global', measures = 'sum(m1), avg(m2)');

SELECT 'gate2_global_clustered_passthrough',
       dict_reverse_lookups = 0 AS zero_dict_reverse_lookups,
       engine_probes > 0 AND engine_probes <= 128 AS probes_scale_with_groups
FROM sift._test_f2_preagg_build_stats(true);

SELECT 'gate2_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts
  GROUP BY grp_id, cat
  ORDER BY grp_id, cat
$$);

SELECT 'gate2_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_global');

-- Gate 2b: Zero-dim cube fast path via sift_col inline preagg ('basic').
SELECT sift._test_f2_preagg_build_stats(true) \g /dev/null
CREATE INDEX facts_col_0dim ON facts USING sift_col (id, m1, m2)
WITH (key_order = 'id', preagg = 'basic');

SELECT 'gate2b_zero_dim_probes',
       engine_probes = 0 AS zero_probes
FROM sift._test_f2_preagg_build_stats(true);

SELECT 'gate2b_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_col_0dim');
DROP INDEX facts_col_0dim;

-- Gate 3: Predicate-first selective decoding for partial preaggs.
-- active_flag = 1 matches only 4 of 24 granules; 20 granules must skip decoding
-- non-predicate columns (grp_id, cat, m1, m2) with zero unnecessary measure decodes.
SELECT sift._test_f2_preagg_build_stats(true) \g /dev/null
CREATE INDEX facts_pa_partial ON facts USING sift_preagg (grp_id, cat)
WITH (granularity = 'granule', measures = 'sum(m1), avg(m2)')
WHERE active_flag = 1;

SELECT 'gate3_partial_predicate_selective_decode',
       dict_reverse_lookups = 0 AS zero_dict_reverse_lookups,
       pred_measure_decodes_skipped >= 60 AS skipped_eliminated_granules,
       pred_measure_decodes_unnecessary = 0 AS zero_unnecessary_measure_decodes
FROM sift._test_f2_preagg_build_stats(true);

SELECT 'gate3_parity', pg_temp.except_all_parity($$
  SELECT grp_id, cat, count(*), sum(m1), round(avg(m2)::numeric, 6)
  FROM facts
  WHERE active_flag = 1
  GROUP BY grp_id, cat
  ORDER BY grp_id, cat
$$);

SELECT 'gate3_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_partial');

-- Cleanup
DROP TABLE facts;
RESET sift.test_limits;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
