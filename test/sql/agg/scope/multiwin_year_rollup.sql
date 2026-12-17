-- Multi-window single-pass scope open, whole-month per=year alignment,
-- GROUPING SETS entity+total rollup, and intersected scope semi-joins.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';
SET TimeZone = 'UTC';

CREATE TEMP TABLE dim_tenant_members(
  tenant_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (tenant_id, entity_id)
);
INSERT INTO dim_tenant_members
  SELECT 1, i FROM generate_series(1, 6) i
  UNION ALL
  SELECT 2, i FROM generate_series(7, 8) i;

CREATE TEMP TABLE dim_group_members(
  group_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (group_id, entity_id)
);
INSERT INTO dim_group_members
  SELECT 10, i FROM generate_series(1, 4) i
  UNION ALL
  SELECT 20, i FROM generate_series(5, 8) i;

CREATE TEMP TABLE facts(
  fact_id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  origin int NOT NULL,
  metrics jsonb NOT NULL
);
INSERT INTO facts
  SELECT i,
         1 + ((i - 1) % 8),
         DATE '2024-07-01' + (((i - 1) / 33) % 730),
         1 + ((i - 1) % 3),
         jsonb_build_object(
           'overall', ((i % 5) * 2),
           'speed',   (((i + 1) % 5) * 2)
         )
  FROM generate_series(1, 24576) i;

VACUUM (FREEZE, ANALYZE) dim_tenant_members, dim_group_members, facts;

CREATE INDEX dim_tenant_members_log ON dim_tenant_members
  USING sift_col(entity_id, tenant_id) WITH (track_changes='ctid');

CREATE INDEX dim_group_members_log ON dim_group_members
  USING sift_col(entity_id, group_id) WITH (track_changes='ctid');

CREATE INDEX facts_col ON facts
  USING sift_col(fact_id, entity_id, event_date, origin, metrics)
  WITH (key_order='entity_id,event_date', paths='metrics.* float8', buckets='metrics.*: [4.0, 8.0]', preagg='off');

CREATE INDEX facts_scope_tenant ON facts
  USING sift_scope(entity_id, event_date)
  WITH (base='facts_col', pairs='dim_tenant_members(entity_id, tenant_id) using dim_tenant_members_pkey',
        dims='origin', measures='metrics.*: [4.0, 8.0]');

CREATE INDEX facts_scope_group ON facts
  USING sift_scope(entity_id, event_date)
  WITH (base='facts_col', pairs='dim_group_members(entity_id, group_id) using dim_group_members_pkey',
        dims='origin', measures='metrics.*: [4.0, 8.0]');

CREATE FUNCTION pg_temp.check_case(
  p_case text,
  p_sql text,
  p_expect_scope bool,
  p_exact_stored int
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  pg18 bool := current_setting('server_version_num')::int >= 180000;
  j jsonb;
  p jsonb;
  prov text;
  raw_g int;
  st_s int;
  d int;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE mwr_want AS ' || p_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN pg18 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE mwr_got AS ' || p_sql INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE mwr_want EXCEPT ALL TABLE mwr_got)
    UNION ALL
    (TABLE mwr_got EXCEPT ALL TABLE mwr_want)
  ) x;
  DROP TABLE mwr_want, mwr_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;

  p := j#>'{0,Plan}';
  SELECT coalesce(string_agg(DISTINCT val, ','), 'none') INTO prov
  FROM jsonb_path_query(p, 'strict $.**."Custom Plan Provider"') q(v),
       LATERAL (SELECT v #>> '{}') s(val);

  IF p_expect_scope AND prov NOT LIKE '%Sift Scope Summary%' THEN
    RETURN format('NO_SCOPE provider=%s', prov);
  END IF;

  IF pg18 THEN
    SELECT coalesce(sum((v #>> '{}')::int), 0) INTO raw_g
    FROM jsonb_path_query(p, 'strict $.**.Sift.Granules.Scanned') q(v);
    SELECT coalesce(sum((v #>> '{}')::int), 0) INTO st_s
    FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') q(v);

    IF p_expect_scope AND raw_g > 0 THEN
      RETURN format('RAW_SCAN raw=%s stored=%s provider=%s', raw_g, st_s, prov);
    END IF;
    IF p_exact_stored IS NOT NULL AND st_s <> p_exact_stored THEN
      RETURN format('STORED=%s expected=%s provider=%s', st_s, p_exact_stored, prov);
    END IF;
    IF p_expect_scope AND p_exact_stored IS NULL AND st_s < 1 THEN
      RETURN format('NO_STORED stored=%s provider=%s', st_s, prov);
    END IF;
  END IF;

  RETURN 'ok';
END$$;

-- Control: per=quarter on rolling 12-month window 2025-07-01..2026-06-30
SELECT 'control_rolling_quarter' AS name, pg_temp.check_case('control_rolling_quarter', $q$
  SELECT date_trunc('quarter', f.event_date::timestamp) AS bucket,
         m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(DISTINCT f.entity_id) AS n_entities
  FROM facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
    AND f.event_date >= DATE '2025-07-01' AND f.event_date <= DATE '2026-06-30'
  GROUP BY 1, 2
$q$, true, 1) AS status;

-- Case 1: per=year on the same whole-month window 2025-07-01..2026-06-30
SELECT 'rolling_year_whole_months' AS name, pg_temp.check_case('rolling_year_whole_months', $q$
  SELECT date_trunc('year', f.event_date::timestamp) AS bucket,
         m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(DISTINCT f.entity_id) AS n_entities
  FROM facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
    AND f.event_date >= DATE '2025-07-01' AND f.event_date <= DATE '2026-06-30'
  GROUP BY 1, 2
$q$, true, 1) AS status;

-- Case 2: 4-window VALUES join must open the scope summary once (Stored Summaries Read = 1)
SELECT 'multiwin_4_periods_reopen' AS name, pg_temp.check_case('multiwin_4_periods_reopen', $q$
  SELECT p.slot,
         m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM facts f
  JOIN (VALUES (1, DATE '2025-07-01', DATE '2025-09-30'),
               (2, DATE '2025-10-01', DATE '2025-12-31'),
               (3, DATE '2024-07-01', DATE '2024-09-30'),
               (4, DATE '2024-10-01', DATE '2024-12-31')) p(slot, s, e)
    ON f.event_date >= p.s AND f.event_date <= p.e
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
  GROUP BY 1, 2
$q$, true, 1) AS status;

-- Case 3: Single-pass entity + group total rollup via GROUPING SETS ((entity_id), ())
SELECT 'grouping_sets_entity_total' AS name, pg_temp.check_case('grouping_sets_entity_total', $q$
  WITH agg AS (
    SELECT f.entity_id,
           round(avg((f.metrics->>'overall')::float8)::numeric, 6) AS mean_val,
           count(*) AS n
    FROM facts f
    WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    GROUP BY GROUPING SETS ((f.entity_id), ())
  )
  SELECT e.entity_id,
         e.mean_val,
         t.mean_val AS group_mean,
         round((e.mean_val / NULLIF(t.mean_val, 0))::numeric, 6) AS idx_ratio
  FROM agg e
  CROSS JOIN (SELECT mean_val FROM agg WHERE entity_id IS NULL) t
  WHERE e.entity_id IS NOT NULL
$q$, true, NULL) AS status;

-- Case 4: Intersected tenant_scope AND group_scope where group 10 subsets tenant 1
SELECT 'intersected_tenant_group_scope' AS name, pg_temp.check_case('intersected_tenant_group_scope', $q$
  SELECT m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.entity_id IN (SELECT entity_id FROM dim_tenant_members WHERE tenant_id = 1)
    AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1
$q$, true, NULL) AS status;

-- Case 5: Partial-overlap intersection (tenant 1 {1..6} AND group 20 {5..8} => {5,6})
SELECT 'intersected_partial_overlap' AS name, pg_temp.check_case('intersected_partial_overlap', $q$
  SELECT m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.entity_id IN (SELECT entity_id FROM dim_tenant_members WHERE tenant_id = 1)
    AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 20)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1
$q$, false, NULL) AS status;

-- Case 6: Empty window GROUPING SETS ((entity_id), ()) must still emit the () total row
SELECT 'grouping_sets_empty_scope' AS name, pg_temp.check_case('grouping_sets_empty_scope', $q$
  SELECT f.entity_id,
         round(avg((f.metrics->>'overall')::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM facts f
  WHERE f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
    AND f.event_date >= DATE '2030-01-01' AND f.event_date < DATE '2030-07-01'
  GROUP BY GROUPING SETS ((f.entity_id), ())
$q$, true, NULL) AS status;

-- Case 7: Non-map_each intersected tenant_scope AND group_scope
SELECT 'intersected_scalar_scope' AS name, pg_temp.check_case('intersected_scalar_scope', $q$
  SELECT round(avg((f.metrics->>'overall')::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM facts f
  WHERE f.entity_id IN (SELECT entity_id FROM dim_tenant_members WHERE tenant_id = 1)
    AND f.entity_id IN (SELECT entity_id FROM dim_group_members WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
$q$, true, NULL) AS status;

DROP FUNCTION pg_temp.check_case(text, text, bool, int);
DROP TABLE facts, dim_group_members, dim_tenant_members;
DROP EXTENSION pg_sift;
