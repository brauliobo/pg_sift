\set ECHO none
-- Foreground VACUUM settles small col-deltas as patches without forcing L2
-- part rewrites even when derived preagg and scope indexes are attached.
-- VACUUM (FREEZE) still folds them into L2.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA vac_small_cd_test;
SET search_path = vac_small_cd_test, public;

CREATE TABLE dim_group_members (
  gid int NOT NULL,
  entity_id int NOT NULL,
  inactive timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO dim_group_members
SELECT 1, i, NULL::timestamp FROM generate_series(1, 16) i
UNION ALL
SELECT 2, i, NULL::timestamp FROM generate_series(17, 32) i;

CREATE UNIQUE INDEX dim_group_members_active_pairs
  ON dim_group_members (entity_id, gid) WHERE inactive IS NULL;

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
FROM generate_series(1, 32768) i;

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

CREATE INDEX facts_scope_grp ON facts
  USING sift_scope (entity_id, event_date)
  WITH (
    base = facts_col,
    pairs = 'dim_group_members(entity_id, gid) using dim_group_members_active_pairs',
    dims = 'src_id',
    measures = 'src_id, metrics.*: [6.0, 8.0]'
  ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_group_members, facts;

CREATE FUNCTION pg_temp.check_parity(stage text, q text) RETURNS boolean LANGUAGE plpgsql AS $$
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
  SELECT e.key AS k,
         round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
         count(DISTINCT f.id) AS fact_cnt
  FROM facts f
  CROSS JOIN LATERAL jsonb_each(f.metrics) AS e(key, value)
  WHERE f.inactive IS NULL
    AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1 AND inactive IS NULL)
    AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
  GROUP BY e.key
$$ AS q_scope \gset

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

-- Snapshot baseline L2 part generations
SELECT string_agg(part_gen::text, ',' ORDER BY part_gen) AS l2_before,
       count(*) AS n_l2_before
FROM sift.parts('facts_col'::regclass) WHERE level = 2 \gset

SELECT 'l2_before_present', :n_l2_before >= 1;

-- Soft-delete 10 rows (tiny col-delta well below sift_f2_fold_due)
UPDATE facts SET inactive = timestamp '2025-09-01 00:00:00'
WHERE id IN (10, 5000, 10000, 15000, 20000, 25000, 28000, 30000, 31000, 32000);

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'before_vac_scope_parity', pg_temp.check_parity('before_vac_scope', :'q_scope');
SELECT 'before_vac_preagg_parity', pg_temp.check_parity('before_vac_preagg', :'q_preagg');
COMMIT;

-- Plain foreground VACUUM: must settle small col-deltas without rewriting L2 parts
VACUUM facts;

SELECT count(*) AS new_l2,
       COALESCE(sum(rows), 0) AS new_l2_rows
FROM sift.parts('facts_col'::regclass)
WHERE level = 2 AND NOT (part_gen::text = ANY(string_to_array(:'l2_before', ','))) \gset

SELECT 'plain_vac_no_l2_rewrite', :new_l2 = 0 AND :new_l2_rows = 0;

SELECT 'plain_vac_derived_fresh',
       bool_and(dirty_granules = 0) AND count(*) = 3
FROM sift.status()
WHERE relation IN ('facts_col'::regclass, 'facts_metrics_preagg'::regclass, 'facts_scope_grp'::regclass);

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'after_vac_scope_parity', pg_temp.check_parity('after_vac_scope', :'q_scope');
SELECT 'after_vac_preagg_parity', pg_temp.check_parity('after_vac_preagg', :'q_preagg');
COMMIT;

-- VACUUM (FREEZE) still explicitly folds col-deltas into L2
VACUUM (FREEZE) facts;

SELECT count(*) AS freeze_new_l2
FROM sift.parts('facts_col'::regclass)
WHERE level = 2 AND NOT (part_gen::text = ANY(string_to_array(:'l2_before', ','))) \gset

SELECT 'freeze_vac_folds_l2', :freeze_new_l2 >= 1;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'after_freeze_scope_parity', pg_temp.check_parity('after_freeze_scope', :'q_scope');
SELECT 'after_freeze_preagg_parity', pg_temp.check_parity('after_freeze_preagg', :'q_preagg');
COMMIT;

DROP SCHEMA vac_small_cd_test CASCADE;
DROP EXTENSION pg_sift;
