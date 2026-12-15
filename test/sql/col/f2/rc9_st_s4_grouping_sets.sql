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

CREATE TABLE facts (
  id int PRIMARY KEY,
  day int NOT NULL,
  cat text NOT NULL,
  region text NOT NULL,
  amount int NOT NULL,
  score float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, day, cat, region, amount, score)
SELECT g,
       (g % 20) + 1,
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta'])[1 + (g % 6)],
       (ARRAY['north','south','east','west'])[1 + ((g / 7) % 4)],
       ((g % 97) + 1) * 10,
       ((g % 41) + 1) * 0.5
FROM generate_series(1, 8192) g;

CREATE INDEX facts_col ON facts USING sift_col (id, day, cat, region, amount, score)
WITH (key_order = 'day, id', preagg = 'off', track_changes = 'id');

VACUUM (FREEZE, ANALYZE) facts;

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

CREATE FUNCTION pg_temp.preagg_hit(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  preagg_grans int;
  raw_scanned int;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('EXPLAIN (ANALYZE, FORMAT JSON) %s', q) INTO plan;
  SELECT coalesce(max((v #>> '{}')::int), 0) INTO preagg_grans
  FROM (VALUES ('Answered From Stored Aggregates'), ('Pre-Aggregated Granules')) m(k)
  CROSS JOIN LATERAL jsonb_path_query(plan, format('$.**."%s"', m.k)::jsonpath) v;
  SELECT coalesce(max((v #>> '{}')::int), 0) INTO raw_scanned
  FROM jsonb_path_query(plan, '$.**."Scanned"') v;
  RETURN preagg_grans > 0 AND raw_scanned = 0;
END $$;

-- 1. Single standalone sift_preagg declaring multiple grouping_sets (part granularity).
CREATE INDEX facts_pa_part ON facts USING sift_preagg (day, cat, region)
WITH (
  granularity = 'part',
  measures = 'count(*), sum(amount), avg(score)',
  grouping_sets = '(day, cat), (day, region), (cat, region), ()'
);

SELECT 'part_check_initial', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_part');

-- Each grouping set hits Pre-Aggregated Granules > 0 with 0 raw granules scanned, and matches PG exactly.
SELECT 'part_day_cat_hit',
       pg_temp.preagg_hit('SELECT day, cat, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, cat ORDER BY day, cat'),
       pg_temp.except_all_parity('SELECT day, cat, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, cat ORDER BY day, cat');

SELECT 'part_day_region_hit',
       pg_temp.preagg_hit('SELECT day, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, region ORDER BY day, region'),
       pg_temp.except_all_parity('SELECT day, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, region ORDER BY day, region');

SELECT 'part_cat_region_hit',
       pg_temp.preagg_hit('SELECT cat, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY cat, region ORDER BY cat, region'),
       pg_temp.except_all_parity('SELECT cat, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY cat, region ORDER BY cat, region');

SELECT 'part_grand_total_hit',
       pg_temp.preagg_hit('SELECT count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts'),
       pg_temp.except_all_parity('SELECT count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts');

-- 2. Incremental INSERT / UPDATE / DELETE + sift.maintain() keeps all cubes in sync.
INSERT INTO facts (id, day, cat, region, amount, score)
SELECT g,
       (g % 20) + 1,
       (ARRAY['alpha','beta','gamma','delta','epsilon','zeta'])[1 + (g % 6)],
       (ARRAY['north','south','east','west'])[1 + ((g / 5) % 4)],
       ((g % 53) + 1) * 10,
       ((g % 29) + 1) * 0.5
FROM generate_series(8193, 9216) g;

UPDATE facts SET amount = amount + 50, score = score + 1.0 WHERE id % 19 = 0 AND id <= 8192;
DELETE FROM facts WHERE id % 23 = 0 AND id <= 8192;

VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('facts_col') IS NOT NULL AS maintained_col,
       sift.maintain('facts_pa_part') IS NOT NULL AS maintained_pa;

SELECT 'part_check_after_dml', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_part');

SELECT 'part_dml_day_cat',
       pg_temp.preagg_hit('SELECT day, cat, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, cat ORDER BY day, cat'),
       pg_temp.except_all_parity('SELECT day, cat, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, cat ORDER BY day, cat');

SELECT 'part_dml_day_region',
       pg_temp.preagg_hit('SELECT day, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, region ORDER BY day, region'),
       pg_temp.except_all_parity('SELECT day, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY day, region ORDER BY day, region');

SELECT 'part_dml_cat_region',
       pg_temp.preagg_hit('SELECT cat, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY cat, region ORDER BY cat, region'),
       pg_temp.except_all_parity('SELECT cat, region, count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts GROUP BY cat, region ORDER BY cat, region');

SELECT 'part_dml_grand_total',
       pg_temp.preagg_hit('SELECT count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts'),
       pg_temp.except_all_parity('SELECT count(*), sum(amount), round(avg(score)::numeric, 6) FROM facts');

DROP INDEX facts_pa_part;

-- 3. Global granularity multi-cube rollup + incremental delete & maintain.
CREATE INDEX facts_pa_global ON facts USING sift_preagg (day, cat, region)
WITH (
  granularity = 'global',
  measures = 'count(*), sum(amount)',
  grouping_sets = '(day, cat), (day, region), (cat, region)'
);

SELECT 'global_check_initial', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_global');

SELECT 'global_day_cat',
       pg_temp.preagg_hit('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat'),
       pg_temp.except_all_parity('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat');

SELECT 'global_day_region',
       pg_temp.preagg_hit('SELECT day, region, count(*), sum(amount) FROM facts GROUP BY day, region ORDER BY day, region'),
       pg_temp.except_all_parity('SELECT day, region, count(*), sum(amount) FROM facts GROUP BY day, region ORDER BY day, region');

SELECT 'global_cat_region',
       pg_temp.preagg_hit('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region'),
       pg_temp.except_all_parity('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region');

DELETE FROM facts WHERE id % 31 = 0;
INSERT INTO facts (id, day, cat, region, amount, score)
SELECT g, (g % 20) + 1, 'alpha', 'north', 100, 2.5
FROM generate_series(9217, 10240) g;

VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('facts_col') IS NOT NULL AS maintained_col_global;
SELECT sift.maintain('facts_pa_global') IS NOT NULL AS maintained_global;

SELECT 'global_check_after_dml', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_global');

SELECT 'global_dml_parity',
       pg_temp.preagg_hit('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat')
       AND pg_temp.preagg_hit('SELECT day, region, count(*), sum(amount) FROM facts GROUP BY day, region ORDER BY day, region')
       AND pg_temp.preagg_hit('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region') AS all_hit,
       pg_temp.except_all_parity('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat')
       AND pg_temp.except_all_parity('SELECT day, region, count(*), sum(amount) FROM facts GROUP BY day, region ORDER BY day, region')
       AND pg_temp.except_all_parity('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region') AS all_parity;

DROP INDEX facts_pa_global;

-- 3b. Granule granularity multi-cube rollup.
CREATE INDEX facts_pa_granule ON facts USING sift_preagg (day, cat, region)
WITH (
  granularity = 'granule',
  measures = 'count(*), sum(amount)',
  grouping_sets = '(day, cat), (cat, region)'
);

SELECT 'granule_check', count(*) = 0 AS zero_bad
FROM sift.check('facts_pa_granule');

SELECT 'granule_hit_and_parity',
       pg_temp.preagg_hit('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat')
       AND pg_temp.preagg_hit('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region') AS all_hit,
       pg_temp.except_all_parity('SELECT day, cat, count(*), sum(amount) FROM facts GROUP BY day, cat ORDER BY day, cat')
       AND pg_temp.except_all_parity('SELECT cat, region, count(*), sum(amount) FROM facts GROUP BY cat, region ORDER BY cat, region') AS all_parity;

DROP INDEX facts_pa_granule;

-- 4. Invalid grouping_sets definitions fail cleanly with clear errors.
CREATE INDEX facts_bad_empty ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '');

CREATE INDEX facts_bad_syntax ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = 'day, cat');

CREATE INDEX facts_bad_unclosed ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day, cat');

CREATE INDEX facts_bad_trailing ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day,)');

CREATE INDEX facts_bad_dup_dim ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day, day)');

CREATE INDEX facts_bad_dup_set ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day, cat), (cat, day)');

CREATE INDEX facts_bad_not_key ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day, region)');

CREATE INDEX facts_bad_unknown ON facts USING sift_preagg (day, cat)
WITH (measures = 'count(*)', grouping_sets = '(day, nonexistent)');

DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
