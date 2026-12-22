\set ECHO none
-- diff_preagg_dv_bits() deduplicates physical payload opens by derived_gen and fast-paths
-- clean slices via SIFT_DERIVED_BASE_DICT_REF and monotonic settled slice dead-row counts
-- without opening clean slice payloads or reading their dicts/DVs.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';
SET client_min_messages = warning;

CREATE SCHEMA dv_diff_clean;
SET search_path = dv_diff_clean, public;

CREATE TABLE facts (
  id bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  day date NOT NULL,
  tag text NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

-- 8,192 rows = 16 granules at f2_granule_rows=512, with a 200-cardinality text dim
INSERT INTO facts (ent_id, day, tag, val)
SELECT ((g - 1) / 41) + 1,
       DATE '2024-01-01' + ((g - 1) % 30),
       'tag_' || lpad(((g % 200) + 1)::text, 4, '0'),
       (g % 10) + 1
FROM generate_series(1, 8192) g;

CREATE INDEX col_idx ON facts USING sift_col (ent_id, day, tag, val)
  WITH (key_order = 'ent_id, day');

CREATE INDEX by_day ON facts USING sift_preagg (ent_id, day, tag)
  INCLUDE (val)
  WITH (granularity = 'granule', refresh = 'manual',
        measures = 'count(*), sum(val)');

CREATE FUNCTION pg_temp.phase_visits(p text, r text) RETURNS bigint LANGUAGE sql AS $$
  SELECT COALESCE((SELECT backend_visits FROM sift._test_phases()
                   WHERE phase_id = p AND resource_id = r), 0)
$$;

CREATE FUNCTION pg_temp.maint_measure(OUT blks bigint, OUT dict_checks bigint) LANGUAGE plpgsql AS $$
DECLARE
  j json;
  d0 bigint;
BEGIN
  d0 := pg_temp.phase_visits('col.preagg.refresh', 'dicts_match.visits');
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT sift.maintain(''by_day'')' INTO j;
  blks := COALESCE((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
        + COALESCE((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
  dict_checks := pg_temp.phase_visits('col.preagg.refresh', 'dicts_match.visits') - d0;
END $$;

CREATE FUNCTION pg_temp.parity_ok() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  chk_bad int;
  diff_cnt int;
BEGIN
  SELECT count(*) INTO chk_bad FROM sift.check('by_day', true);
  IF chk_bad > 0 THEN
    RETURN false;
  END IF;
  DROP TABLE IF EXISTS pg_temp.q_sift, pg_temp.q_ref;
  SET LOCAL sift.enable_agg = on;
  CREATE TEMP TABLE q_sift AS
  SELECT tag, count(*) AS c, sum(val) AS s
  FROM facts
  WHERE ent_id BETWEEN 1 AND 200
  GROUP BY tag;

  SET LOCAL sift.enable_agg = off;
  CREATE TEMP TABLE q_ref AS
  SELECT tag, count(*) AS c, sum(val) AS s
  FROM facts
  WHERE ent_id BETWEEN 1 AND 200
  GROUP BY tag;

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM q_sift EXCEPT ALL SELECT * FROM q_ref)
    UNION ALL
    (SELECT * FROM q_ref EXCEPT ALL SELECT * FROM q_sift)
  ) d;
  RETURN diff_cnt = 0;
END $$;

-- Warm caches with one initial 1-row delete refresh in granule 0
DELETE FROM facts WHERE id = 10;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

-- Baseline: 1-row DELETE in granule 0 with 2 slices
DELETE FROM facts WHERE id = 11;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
CREATE TEMP TABLE metrics (label text PRIMARY KEY, blks bigint NOT NULL);
DO $$
DECLARE r record;
BEGIN
  SELECT * INTO r FROM pg_temp.maint_measure();
  INSERT INTO metrics VALUES ('del_2_slices', r.blks);
  IF r.dict_checks > 1 THEN
    RAISE EXCEPTION 'expected <= 1 dict check on 2-slice delete, got %', r.dict_checks;
  END IF;
END $$;

-- Slice into 16 alternating granule slices by deleting 1 row in granules 2, 4, 6, 8, 10, 12, 14
DELETE FROM facts WHERE id = 1030;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 2060;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 3090;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 4120;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 5150;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 6180;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

DELETE FROM facts WHERE id = 7210;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null

-- 1-row DELETE in granule 0 with 16 slices must not scale with clean slices
DELETE FROM facts WHERE id = 12;
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT 'del_16_ok',
       r.dict_checks <= 1,
       r.blks - (SELECT blks FROM metrics WHERE label = 'del_2_slices') <= 20
FROM pg_temp.maint_measure() r;
SELECT 'parity_16_slices', pg_temp.parity_ok();

-- Additional deletes in both a previously-clean odd slice and a previously-dirty even slice
DELETE FROM facts WHERE id IN (1550, 3091);
VACUUM facts;
SELECT sift.maintain('col_idx') \g /dev/null
SELECT sift.maintain('by_day') \g /dev/null
SELECT 'parity_mixed_deletes', pg_temp.parity_ok();

DROP SCHEMA dv_diff_clean CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
