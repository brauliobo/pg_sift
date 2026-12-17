SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA map_preagg_need_live_cost_gate;
SET search_path = map_preagg_need_live_cost_gate, public;

CREATE UNLOGGED TABLE dim_group_members (
  gid int NOT NULL,
  entity_id int NOT NULL
);
INSERT INTO dim_group_members
SELECT 1, i FROM generate_series(1, 6) i;

CREATE UNLOGGED TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  src_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  note text,
  metrics jsonb NOT NULL
);

INSERT INTO facts
SELECT
  i,
  1 + (i % 6),
  1 + (i % 64),
  date '2023-01-01' + ((i * 7) % 1000),
  NULL,
  'init',
  jsonb_build_object(
    'm0', (6.0 + (i % 5))::float8,
    'm1', (5.0 + ((i + 1) % 6))::float8,
    'm2', (7.0 + ((i + 2) % 4))::float8,
    'm3', (6.0 + ((i + 3) % 5))::float8,
    'm4', (5.0 + ((i + 4) % 6))::float8,
    'm5', (7.0 + ((i + 5) % 4))::float8,
    'm6', (6.0 + ((i + 6) % 5))::float8,
    'm7', (5.0 + ((i + 7) % 6))::float8
  )
FROM generate_series(1, 32768) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, event_date, inactive, note, metrics)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8'
  );

CREATE INDEX facts_metrics_day_preagg ON facts
  USING sift_preagg (entity_id, event_date, src_id)
  WITH (
    base = facts_col,
    unnest = 'metrics.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
  ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_group_members, facts;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    WITH periods(win, rng) AS (
      VALUES
        ('p1'::text, daterange('2025-08-15', '2025-09-14', '[]')),
        ('p0'::text, daterange('2024-08-15', '2024-09-14', '[]'))
    ),
    base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, f.metrics, 'p1'::text AS win
      FROM facts f
      WHERE f.inactive IS NULL
        AND f.entity_id BETWEEN 1 AND 6
        AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        AND f.event_date >= '2025-08-15' AND f.event_date <= '2025-09-14'
      UNION ALL
      SELECT f.id, f.entity_id, f.metrics, 'p0'::text AS win
      FROM facts f
      WHERE f.inactive IS NULL
        AND f.entity_id BETWEEN 1 AND 6
        AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        AND f.event_date >= '2024-08-15' AND f.event_date <= '2024-09-14'
    ),
    agg AS (
      SELECT b.win, e.key AS metric_key,
             round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
             count(DISTINCT b.id) AS fact_cnt,
             count(DISTINCT b.entity_id) AS ent_cnt,
             count(DISTINCT b.id) FILTER (WHERE CAST((e.value #>> '{}') AS float8) >= 8.0) AS hi_cnt,
             count(DISTINCT b.id) FILTER (WHERE CAST((e.value #>> '{}') AS float8) <= 6.0) AS lo_cnt
      FROM base b
      CROSS JOIN LATERAL jsonb_each(b.metrics) AS e(key, value)
      GROUP BY b.win, e.key
    )
    SELECT p.win, a.metric_key, a.avg_val, a.fact_cnt, a.ent_cnt, a.hi_cnt, a.lo_cnt
    FROM periods p LEFT JOIN agg a ON a.win = p.win
  $q$;
$fn$;

CREATE FUNCTION pg_temp.check_stage(p_stage text)
RETURNS TABLE(stage text, parity_ok boolean, cost_gate_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
  d bigint;
  j jsonb;
  raw_g int := 0;
  sto_g int := 0;
  gate_ok boolean := true;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE ref_out AS ' || pg_temp.target_sql();

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE sift_out AS ' || pg_temp.target_sql();

  SELECT count(*) INTO d FROM (
    (TABLE ref_out EXCEPT ALL TABLE sift_out)
    UNION ALL
    (TABLE sift_out EXCEPT ALL TABLE ref_out)
  ) x;
  DROP TABLE ref_out, sift_out;

  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
    WITH RECURSIVE nodes(n) AS (
      SELECT j->0->'Plan'
      UNION ALL
      SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT COALESCE(SUM((n->'Sift'->'Granules'->>'Scanned')::int), 0),
           COALESCE(SUM((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int), 0)
    INTO raw_g, sto_g
    FROM nodes WHERE n->>'Custom Plan Provider' LIKE 'Sift%';
    gate_ok := (raw_g > 0 AND sto_g = 0);
  END IF;

  RETURN QUERY SELECT p_stage, (d = 0), gate_ok;
END$$;

-- Stage 0: clean baseline (day cube rejected by SOA cost gate)
SELECT * FROM pg_temp.check_stage('clean');

-- Stage 1: single DELETE sets pend_hit -> need_live = true
DELETE FROM facts WHERE id = (SELECT min(id) FROM facts WHERE event_date BETWEEN '2025-08-15' AND '2025-09-14');
SELECT * FROM pg_temp.check_stage('after_delete');

-- Stage 2: VACUUM settles DV -> o->dead != NULL -> need_live = true
VACUUM facts;
SELECT * FROM pg_temp.check_stage('after_vacuum');

-- Stage 3: non-derived column UPDATE sets pend_hit -> need_live = true
UPDATE facts SET note = 'edited' WHERE id = (SELECT max(id) FROM facts WHERE event_date BETWEEN '2025-08-15' AND '2025-09-14');
SELECT * FROM pg_temp.check_stage('after_update');

DROP SCHEMA map_preagg_need_live_cost_gate CASCADE;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
