\set ECHO none
-- Repeated in-place col-delta appends keep base manifest_version unchanged.
-- sift.health() must still emit derived_lag consistent with sift.status().dirty_granules.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA derived_health_cd_lag;
SET search_path = derived_health_cd_lag, public;

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
  i,
  1 + (i % 32),
  1 + (i % 4),
  date '2025-07-01' + ((i / 32) % 62),
  NULL,
  jsonb_build_object('m0', (6.0 + (i % 5))::float8, 'm1', (5.0 + ((i + 1) % 6))::float8)
FROM generate_series(1, 16384) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, event_date, inactive, metrics)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8'
  );

CREATE INDEX facts_metrics_preagg ON facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp), src_id)
  WITH (
    base = facts_col,
    unnest = 'metrics.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
  ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE ref_out AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE sift_out AS ' || q;
  SELECT count(*) INTO d FROM (
    (TABLE ref_out EXCEPT ALL TABLE sift_out)
    UNION ALL
    (TABLE sift_out EXCEPT ALL TABLE ref_out)
  ) x;
  DROP TABLE ref_out, sift_out;
  RETURN d = 0;
END$$;

SELECT $$
  SELECT f.entity_id,
         e.key AS k,
         round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
         count(DISTINCT f.id) AS fact_cnt
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.metrics) AS e(key, value)
  WHERE f.inactive IS NULL
    AND f.entity_id IN (1, 2, 3, 4)
    AND f.event_date >= '2025-08-01' AND f.event_date < '2025-09-01'
  GROUP BY f.entity_id, e.key
$$ AS q_preagg \gset

-- Initial state: clean status and no derived_lag health warning
SELECT 'initial_clean',
       (SELECT dirty_granules FROM sift.status('facts_metrics_preagg')) = 0,
       NOT EXISTS (SELECT 1 FROM sift.health('facts_metrics_preagg') WHERE check_name = 'derived_lag');

-- 1st small UPDATE (creates col-delta patch chain; advances manifest_version)
UPDATE facts SET inactive = timestamp '2025-09-01 00:00:00'
WHERE id IN (10, 5000, 10000);

SELECT dirty_granules AS dg1 FROM sift.status('facts_metrics_preagg') \gset
SELECT 'first_append_lag',
       :dg1 > 0,
       EXISTS (
         SELECT 1 FROM sift.health('facts_metrics_preagg')
         WHERE check_name = 'derived_lag'
           AND severity = 'warn'
           AND detail LIKE '%' || :dg1 || ' dirty granule(s)%'
       ),
       pg_temp.check_parity(:'q_preagg');

-- 1st plain VACUUM settles patch without L2 fold and syncs derived index
VACUUM facts;

SELECT manifest_version AS mv_after_first_vacuum FROM sift._test_f2_meta('facts_col') \gset
SELECT 'after_first_vac_clean',
       (SELECT dirty_granules FROM sift.status('facts_metrics_preagg')) = 0,
       NOT EXISTS (SELECT 1 FROM sift.health('facts_metrics_preagg') WHERE check_name = 'derived_lag'),
       pg_temp.check_parity(:'q_preagg');

-- 2nd small UPDATE: in-place col-delta append onto existing patch chain (manifest_version unchanged)
UPDATE facts SET inactive = timestamp '2025-09-02 00:00:00'
WHERE id IN (11, 5001, 10001, 12001, 15001);

SELECT dirty_granules AS dg2 FROM sift.status('facts_metrics_preagg') \gset
SELECT 'second_append_same_mv',
       (SELECT manifest_version FROM sift._test_f2_meta('facts_col')) = :mv_after_first_vacuum;
SELECT 'second_append_lag',
       :dg2 > 0,
       EXISTS (
         SELECT 1 FROM sift.health('facts_metrics_preagg')
         WHERE check_name = 'derived_lag'
           AND severity = 'warn'
           AND detail LIKE '%' || :dg2 || ' dirty granule(s)%'
       ),
       pg_temp.check_parity(:'q_preagg');

-- 2nd plain VACUUM clears both status dirty_granules and health derived_lag
VACUUM facts;

SELECT 'after_second_vac_clean',
       (SELECT dirty_granules FROM sift.status('facts_metrics_preagg')) = 0,
       NOT EXISTS (SELECT 1 FROM sift.health('facts_metrics_preagg') WHERE check_name = 'derived_lag'),
       pg_temp.check_parity(:'q_preagg');

DROP SCHEMA derived_health_cd_lag CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
