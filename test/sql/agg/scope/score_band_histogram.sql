-- Score-band CASE histograms:
-- 1) Reuse unguarded typed JSONB members across CASE branches (no heap rereads).
-- 2) Serve count-only GROUP BY CASE score-band histograms from stored sift_scope bin_n[5].
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE sbh_groups (
  group_id int NOT NULL,
  unit_id int NOT NULL,
  PRIMARY KEY (group_id, unit_id)
) WITH (autovacuum_enabled = false);

INSERT INTO sbh_groups
  SELECT 10, i FROM generate_series(1, 12) i
  UNION ALL
  SELECT 20, i FROM generate_series(13, 24) i;

CREATE TABLE sbh_facts (
  fact_id int PRIMARY KEY,
  unit_id int NOT NULL,
  event_date date NOT NULL,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO sbh_facts
  SELECT i,
         1 + ((i - 1) % 24),
         DATE '2025-01-01' + (((i - 1) / 32) % 365),
         CASE
           WHEN i % 40 = 0 THEN jsonb_build_object('secondary', (ARRAY[5.0, 6.0, 7.5, 8.0, 9.0])[1 + ((i + 1) % 5)])
           ELSE jsonb_build_object(
             'primary',   (ARRAY[4.0, 6.0, 7.0, 8.0, 9.5])[1 + (i % 5)],
             'secondary', (ARRAY[5.0, 6.0, 7.5, 8.0, 9.0])[1 + ((i + 1) % 5)]
           )
         END
  FROM generate_series(1, 8192) i;

VACUUM (FREEZE, ANALYZE) sbh_groups, sbh_facts;

CREATE INDEX sbh_groups_log ON sbh_groups
  USING sift_col(unit_id, group_id) WITH (track_changes = 'ctid');

CREATE INDEX sbh_facts_col ON sbh_facts
  USING sift_col(fact_id, unit_id, event_date, metrics)
  WITH (key_order = 'unit_id,event_date', paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]', preagg = 'off');

CREATE INDEX sbh_facts_scope ON sbh_facts
  USING sift_scope(unit_id, event_date)
  WITH (base = 'sbh_facts_col', pairs = 'sbh_groups(unit_id, group_id) using sbh_groups_pkey',
        measures = 'metrics.*: [6.0, 8.0]');

CREATE FUNCTION pg_temp.sbh_check(p_case text, p_sql text, p_expect_scope boolean)
RETURNS TABLE(case_name text, parity_ok boolean, scope_ok boolean, reread_ok boolean, raw_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  p jsonb;
  prov text;
  raw_g int;
  st_s int;
  rereads int;
  d int;
  has_sift_opt boolean := current_setting('server_version_num')::int >= 180000;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE sbh_want AS ' || p_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
    CASE WHEN has_sift_opt THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE sbh_got AS ' || p_sql INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE sbh_want EXCEPT ALL TABLE sbh_got)
    UNION ALL
    (TABLE sbh_got EXCEPT ALL TABLE sbh_want)
  ) diff;
  DROP TABLE sbh_want, sbh_got;

  p := j #> '{0,Plan}';
  SELECT coalesce(string_agg(DISTINCT val, ','), 'none') INTO prov
  FROM jsonb_path_query(p, 'strict $.**."Custom Plan Provider"') q(v),
       LATERAL (SELECT v #>> '{}') s(val);
  SELECT coalesce(sum((v #>> '{}')::int), 0) INTO raw_g
  FROM jsonb_path_query(p, 'strict $.**.Sift.Granules.Scanned') q(v);
  SELECT coalesce(sum((v #>> '{}')::int), 0) INTO st_s
  FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') q(v);
  SELECT coalesce(sum((v #>> '{}')::int), 0) INTO rereads
  FROM jsonb_path_query(p, 'strict $.**."Rows Reread From Heap"') q(v);

  case_name := p_case;
  parity_ok := (d = 0);
  IF p_expect_scope THEN
    scope_ok := (prov LIKE '%Sift Scope Summary%' AND st_s >= 1);
    raw_ok := (NOT has_sift_opt OR raw_g = 0);
  ELSE
    scope_ok := (prov LIKE '%Sift Aggregate%');
    raw_ok := true;
  END IF;
  reread_ok := (rereads = 0);
  RETURN NEXT;
END$$;

-- Control: FILTER-based bucket counts on Sift Scope Summary
SELECT * FROM pg_temp.sbh_check('control_filter_bins', $q$
  SELECT count(*) FILTER (WHERE (f.metrics->>'primary')::float8 >= 8.0) AS hi,
         count(*) FILTER (WHERE (f.metrics->>'primary')::float8 > 6.0 AND (f.metrics->>'primary')::float8 < 8.0) AS mid,
         count(*) FILTER (WHERE (f.metrics->>'primary')::float8 <= 6.0) AS lo
  FROM sbh_facts f
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
$q$, true);

-- Case 1: Single-key CASE band histogram (with NULL/missing keys falling into ELSE)
SELECT * FROM pg_temp.sbh_check('case_band_single_key', $q$
  SELECT CASE
           WHEN (f.metrics->>'primary')::float8 >= 8.0 THEN 'high'
           WHEN (f.metrics->>'primary')::float8 > 6.0 THEN 'mid'
           ELSE 'low'
         END AS band,
         count(*) AS n
  FROM sbh_facts f
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1
$q$, true);

-- Case 2: Single-key CASE band histogram with explicit IS NOT NULL qual
SELECT * FROM pg_temp.sbh_check('case_band_not_null', $q$
  SELECT CASE
           WHEN (f.metrics->>'primary')::float8 >= 8.0 THEN 'high'
           WHEN (f.metrics->>'primary')::float8 > 6.0 THEN 'mid'
           ELSE 'low'
         END AS band,
         count(*) AS n
  FROM sbh_facts f
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND (f.metrics->>'primary')::float8 IS NOT NULL
  GROUP BY 1
$q$, true);

-- Case 3: jsonb_each_text CASE band histogram over stored map bin_n[5]
SELECT * FROM pg_temp.sbh_check('case_band_map_each', $q$
  SELECT m.k AS label,
         CASE
           WHEN m.v::float8 >= 8.0 THEN 'high'
           WHEN m.v::float8 > 6.0 THEN 'mid'
           ELSE 'low'
         END AS band,
         count(*) AS n
  FROM sbh_facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1, 2
$q$, true);

-- Case 4: CASE without ELSE + count(val) alongside count(*)
SELECT * FROM pg_temp.sbh_check('case_band_no_else', $q$
  SELECT CASE
           WHEN (f.metrics->>'primary')::float8 >= 8.0 THEN 'high'
           WHEN (f.metrics->>'primary')::float8 > 6.0 THEN 'mid'
         END AS band,
         count(*) AS n_all,
         count((f.metrics->>'primary')::float8) AS n_nn
  FROM sbh_facts f
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1
$q$, true);

-- Case 5: Non-cut thresholds on raw Sift Aggregate must still avoid heap rereads
SELECT * FROM pg_temp.sbh_check('case_band_non_cut_raw', $q$
  SELECT CASE
           WHEN (f.metrics->>'primary')::float8 >= 7.5 THEN 'high'
           WHEN (f.metrics->>'primary')::float8 > 5.5 THEN 'mid'
           ELSE 'low'
         END AS band,
         count(*) AS n
  FROM sbh_facts f
  WHERE f.unit_id IN (SELECT unit_id FROM sbh_groups WHERE group_id = 10)
    AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
  GROUP BY 1
$q$, false);

DROP FUNCTION pg_temp.sbh_check(text, text, boolean);
DROP TABLE sbh_facts, sbh_groups;
DROP EXTENSION pg_sift;
