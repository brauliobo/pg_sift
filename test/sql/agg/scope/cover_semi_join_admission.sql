-- Scope covering semi-join admission: generic-plan witness removal and restore
-- across plain, VALUES-period, and map-each shapes; current-snapshot proof;
-- standalone vs nested IN; deferred lookup ordinary-only; F1 refusal; and
-- deferred CTE fence sibling error order.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET TimeZone = 'UTC';

CREATE TABLE csa_groups (
  set_id int NOT NULL,
  foreign_id int NOT NULL,
  PRIMARY KEY (set_id, foreign_id)
) WITH (autovacuum_enabled = false);
INSERT INTO csa_groups
  SELECT 10, i FROM generate_series(1, 4) i
  UNION ALL
  SELECT 20, i FROM generate_series(5, 6) i;

-- Wider witness set covering {1,2,3,4} with duplicates, an extra member, and NULL.
CREATE TABLE csa_witness (
  seq int PRIMARY KEY,
  foreign_id int
) WITH (autovacuum_enabled = false);
INSERT INTO csa_witness VALUES
  (1, 1), (2, 2), (3, 3), (4, 4), (5, 2), (6, 5), (7, NULL);

CREATE TABLE csa_lookup (
  dim_a_id int PRIMARY KEY,
  label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO csa_lookup VALUES (1, 'L1'), (2, 'L2'), (3, 'L3'), (4, 'L4');

CREATE TABLE csa_facts (
  id int PRIMARY KEY,
  foreign_id int NOT NULL,
  event_date date NOT NULL,
  dim_a_id int NOT NULL,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO csa_facts
  SELECT i,
         1 + ((i - 1) % 6),
         DATE '2025-01-01' + (((i - 1) * 5) % 360),
         1 + ((i - 1) % 4),
         jsonb_build_object('a', (i % 5) * 2 + 1, 'b', ((i + 2) % 5) * 2 + 1)
  FROM generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) csa_groups, csa_witness, csa_lookup, csa_facts;

CREATE INDEX csa_groups_log ON csa_groups
  USING sift_col (foreign_id, set_id) WITH (track_changes = 'ctid');
CREATE INDEX csa_facts_col ON csa_facts
  USING sift_col (id, foreign_id, event_date, dim_a_id, metrics)
  WITH (key_order = 'foreign_id, event_date', paths = 'metrics.* float8', preagg = 'off');
CREATE INDEX csa_facts_scope ON csa_facts
  USING sift_scope (foreign_id, event_date)
  WITH (base = 'csa_facts_col',
        pairs = 'csa_groups(foreign_id, set_id) using csa_groups_pkey',
        dims = 'dim_a_id',
        measures = 'metrics.*');

-- Verify a prepared generic plan's Scope Source and bidirectional EXCEPT ALL parity vs native.
CREATE FUNCTION pg_temp.check_exec(
  p_exec text,
  p_native_sql text,
  p_expect_src text
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  j jsonb;
  p jsonb;
  src text;
  stored int;
  raw_g int := 0;
  d int;
BEGIN
  SET LOCAL plan_cache_mode = force_generic_plan;

  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE csa_want AS ' || p_native_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN pg18 THEN ', SIFT' ELSE '' END || ') ' || p_exec INTO j;
  EXECUTE 'CREATE TEMP TABLE csa_got AS ' || p_exec;

  SELECT count(*) INTO d FROM (
    (TABLE csa_want EXCEPT ALL TABLE csa_got)
    UNION ALL
    (TABLE csa_got EXCEPT ALL TABLE csa_want)
  ) delta;
  DROP TABLE csa_want, csa_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;

  p := j #> '{0,Plan}';
  SELECT string_agg(DISTINCT v #>> '{}', ',') INTO src
    FROM jsonb_path_query(p, 'strict $.**."Scope Source"') v;
  stored := coalesce((SELECT sum((v #>> '{}')::int)
    FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') v), 0);
  IF pg18 THEN
    raw_g := coalesce((SELECT sum((v #>> '{}')::int)
      FROM jsonb_path_query(p, 'strict $.**.Sift.Granules.Scanned') v), 0);
  END IF;

  IF src IS DISTINCT FROM p_expect_src THEN
    RETURN format('BAD_SRC got=%s expect=%s stored=%s', coalesce(src, 'none'), p_expect_src, stored);
  END IF;
  IF p_expect_src = 'Stored summary' AND (stored < 1 OR (pg18 AND raw_g > 0)) THEN
    RETURN format('BAD_STORED stored=%s raw=%s', stored, raw_g);
  END IF;
  RETURN 'ok';
END $$;

-- Verify ad-hoc query provider and bidirectional EXCEPT ALL parity vs native.
CREATE FUNCTION pg_temp.check_query(
  p_sql text,
  p_expect_scope boolean
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  j jsonb;
  p jsonb;
  prov text;
  src text;
  d int;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE csa_want AS ' || p_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN pg18 THEN ', SIFT' ELSE '' END || ') CREATE TEMP TABLE csa_got AS ' || p_sql INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE csa_want EXCEPT ALL TABLE csa_got)
    UNION ALL
    (TABLE csa_got EXCEPT ALL TABLE csa_want)
  ) delta;
  DROP TABLE csa_want, csa_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;

  p := j #> '{0,Plan}';
  SELECT coalesce(string_agg(DISTINCT v #>> '{}', ','), 'none') INTO prov
    FROM jsonb_path_query(p, 'strict $.**."Custom Plan Provider"') v;
  SELECT coalesce(string_agg(DISTINCT v #>> '{}', ','), 'none') INTO src
    FROM jsonb_path_query(p, 'strict $.**."Scope Source"') v;

  IF p_expect_scope AND (prov NOT LIKE '%Sift Scope Summary%' OR src <> 'Stored summary') THEN
    RETURN format('NO_SCOPE prov=%s src=%s', prov, src);
  END IF;
  IF NOT p_expect_scope AND prov LIKE '%Sift Scope Summary%' THEN
    RETURN format('UNEXPECTED_SCOPE prov=%s src=%s', prov, src);
  END IF;
  RETURN 'ok';
END $$;

-- 1. Prepared generic plans for plain, VALUES-period, and map-each intersected semi-joins.
SET plan_cache_mode = force_generic_plan;

PREPARE q_plain(int) AS
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = $1)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness);

PREPARE q_periods(int) AS
  SELECT w.p, count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM (VALUES ('h1', DATE '2025-01-01', DATE '2025-07-01'),
               ('h2', DATE '2025-07-01', DATE '2026-01-01')) AS w(p, lo, hi)
  JOIN csa_facts f ON f.event_date >= w.lo AND f.event_date < w.hi
  WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = $1)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY w.p
  ORDER BY w.p;

PREPARE q_map_each(int) AS
  SELECT m.k, count(*) AS n, round(avg(m.v::float8)::numeric, 6) AS avg_v
  FROM csa_facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = $1)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY m.k
  ORDER BY m.k;

-- 1a. Full witness: all three serve from Stored summary.
SELECT 'plain_full' AS case_name, pg_temp.check_exec('EXECUTE q_plain(10)', $q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
$q$, 'Stored summary');

SELECT 'periods_full' AS case_name, pg_temp.check_exec('EXECUTE q_periods(10)', $q$
  SELECT w.p, count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM (VALUES ('h1', DATE '2025-01-01', DATE '2025-07-01'),
               ('h2', DATE '2025-07-01', DATE '2026-01-01')) AS w(p, lo, hi)
  JOIN csa_facts f ON f.event_date >= w.lo AND f.event_date < w.hi
  WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY w.p
  ORDER BY w.p
$q$, 'Stored summary');

SELECT 'map_each_full' AS case_name, pg_temp.check_exec('EXECUTE q_map_each(10)', $q$
  SELECT m.k, count(*) AS n, round(avg(m.v::float8)::numeric, 6) AS avg_v
  FROM csa_facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY m.k
  ORDER BY m.k
$q$, 'Stored summary');

-- 1b. Current-snapshot proof: uncommitted DELETE inside a transaction forces native Join fallback;
-- ROLLBACK restores Stored summary on the exact same generic plan.
BEGIN;
DELETE FROM csa_witness WHERE foreign_id = 4;
SELECT 'plain_tx_deleted' AS case_name, pg_temp.check_exec('EXECUTE q_plain(10)', $q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
$q$, 'Join');
ROLLBACK;

SELECT 'plain_after_rollback' AS case_name, pg_temp.check_exec('EXECUTE q_plain(10)', $q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
$q$, 'Stored summary');

-- 1c. Committed witness removal -> native Join fallback across all three shapes.
DELETE FROM csa_witness WHERE foreign_id = 4;

SELECT 'plain_revoked' AS case_name, pg_temp.check_exec('EXECUTE q_plain(10)', $q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
$q$, 'Join');

SELECT 'periods_revoked' AS case_name, pg_temp.check_exec('EXECUTE q_periods(10)', $q$
  SELECT w.p, count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM (VALUES ('h1', DATE '2025-01-01', DATE '2025-07-01'),
               ('h2', DATE '2025-07-01', DATE '2026-01-01')) AS w(p, lo, hi)
  JOIN csa_facts f ON f.event_date >= w.lo AND f.event_date < w.hi
  WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY w.p
  ORDER BY w.p
$q$, 'Join');

SELECT 'map_each_revoked' AS case_name, pg_temp.check_exec('EXECUTE q_map_each(10)', $q$
  SELECT m.k, count(*) AS n, round(avg(m.v::float8)::numeric, 6) AS avg_v
  FROM csa_facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY m.k
  ORDER BY m.k
$q$, 'Join');

-- 1d. Witness restore -> back to Stored summary on the same generic plans.
INSERT INTO csa_witness VALUES (4, 4);

SELECT 'plain_restored' AS case_name, pg_temp.check_exec('EXECUTE q_plain(10)', $q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
$q$, 'Stored summary');

SELECT 'periods_restored' AS case_name, pg_temp.check_exec('EXECUTE q_periods(10)', $q$
  SELECT w.p, count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM (VALUES ('h1', DATE '2025-01-01', DATE '2025-07-01'),
               ('h2', DATE '2025-07-01', DATE '2026-01-01')) AS w(p, lo, hi)
  JOIN csa_facts f ON f.event_date >= w.lo AND f.event_date < w.hi
  WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY w.p
  ORDER BY w.p
$q$, 'Stored summary');

SELECT 'map_each_restored' AS case_name, pg_temp.check_exec('EXECUTE q_map_each(10)', $q$
  SELECT m.k, count(*) AS n, round(avg(m.v::float8)::numeric, 6) AS avg_v
  FROM csa_facts f
  CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY m.k
  ORDER BY m.k
$q$, 'Stored summary');

DEALLOCATE q_plain;
DEALLOCATE q_periods;
DEALLOCATE q_map_each;
RESET plan_cache_mode;

-- 2. Standalone IN vs nested IN.
SELECT 'standalone_in' AS case_name, pg_temp.check_query($q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
$q$, true);

SELECT 'nested_in_refused' AS case_name, pg_temp.check_query($q$
  SELECT count(*) AS n, round(avg((f.metrics->>'a')::float8)::numeric, 6) AS avg_a
  FROM csa_facts f
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (
      SELECT o.foreign_id FROM csa_facts o
      WHERE o.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    )
$q$, false);

-- 3. Deferred lookup reuses resolved SiftScopeSemi: both single IN and intersected cover-IN use Stored summary.
SELECT 'lookup_ordinary_in' AS case_name, pg_temp.check_query($q$
  SELECT l.label, count(*) AS n
  FROM csa_facts f
  JOIN csa_lookup l ON l.dim_a_id = f.dim_a_id
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
  GROUP BY l.label
  ORDER BY l.label
$q$, true);

SELECT 'lookup_cover_in_refused' AS case_name, pg_temp.check_query($q$
  SELECT l.label, count(*) AS n
  FROM csa_facts f
  JOIN csa_lookup l ON l.dim_a_id = f.dim_a_id
  WHERE f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    AND f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
    AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  GROUP BY l.label
  ORDER BY l.label
$q$, true);

-- 4. F1 refusal: scope->exec is NULL on Format 1, so intersected cover-IN must stay refused.
CREATE FUNCTION pg_temp.check_f1_refusal() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
    SELECT count(*) AS n
    FROM csa_f1_facts f
    WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
      AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
  $q$;
  plan jsonb;
  prov text;
  why text;
BEGIN
  IF current_setting('sift.test_create_format1', true) IS NULL THEN
    RETURN 'ok';
  END IF;
  PERFORM set_config('sift.test_create_format1', 'on', true);
  CREATE TABLE csa_f1_facts (
    id int PRIMARY KEY,
    foreign_id int NOT NULL,
    amount int NOT NULL
  ) WITH (autovacuum_enabled = false);
  INSERT INTO csa_f1_facts SELECT i, 1 + (i % 6), i % 10 FROM generate_series(1, 512) i;
  CREATE INDEX csa_f1_facts_col ON csa_f1_facts USING sift_col (id, foreign_id, amount)
    WITH (scope = 'set_id: foreign_id -> csa_groups(foreign_id, set_id)');
  ANALYZE csa_f1_facts;

  EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO plan;
  SELECT coalesce(string_agg(DISTINCT v #>> '{}', ','), 'none') INTO prov
    FROM jsonb_path_query(plan #> '{0,Plan}', 'strict $.**."Custom Plan Provider"') v;
  SELECT reason INTO why FROM sift.explain_why(q) WHERE arm = 'scope' LIMIT 1;

  DROP TABLE csa_f1_facts;
  IF prov LIKE '%Sift Scope Summary%' THEN
    RETURN format('UNEXPECTED_F1_SUMMARY prov=%s', prov);
  END IF;
  IF why IS NULL THEN
    RETURN 'MISSING_F1_REFUSAL_REASON';
  END IF;
  RETURN 'ok';
END $$;

SELECT 'f1_cover_refusal' AS case_name, pg_temp.check_f1_refusal();

-- 5. Deferred CTE fence + sibling error order under intersected semi-join.
CREATE FUNCTION pg_temp.check_cte_fence() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
    WITH periods(p, lo, hi) AS (
      VALUES ('h1', DATE '2025-01-01', DATE '2025-07-01'),
             ('h2', DATE '2025-07-01', DATE '2026-01-01')
    ),
    base_facts AS MATERIALIZED (
      SELECT f.id, p.p AS period, f.metrics
      FROM csa_facts f
      JOIN periods p ON f.event_date >= p.lo AND f.event_date < p.hi
      WHERE f.foreign_id IN (SELECT foreign_id FROM csa_groups WHERE set_id = 10)
        AND f.foreign_id IN (SELECT foreign_id FROM csa_witness)
    ),
    parsed AS (
      SELECT period, k, CAST(v AS float8) AS val
      FROM base_facts JOIN LATERAL jsonb_each_text(metrics) r(k, v) ON true
    ),
    a1 AS (
      SELECT period, k, round(avg(val)::numeric, 6) AS avg_v FROM parsed GROUP BY period, k
    ),
    a2 AS (
      SELECT period, k, round(sum(val)::numeric, 6) AS sum_v FROM parsed GROUP BY period, k
    )
    SELECT a1.period, a1.k, a1.avg_v, a2.sum_v
    FROM a1 FULL JOIN a2 ON a1.period = a2.period AND a1.k = a2.k
    ORDER BY 1, 2
  $q$;
  plan jsonb;
  pg_st text := '00000';
  sift_st text := '00000';
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
  IF jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts")') THEN
    RETURN 'BASE_FACTS_MATERIALIZED';
  END IF;

  -- Inject a raising metric value and compare SQLSTATE vs native PostgreSQL.
  UPDATE csa_facts SET metrics = '{"a":"bad"}' WHERE id = 1;
  BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE q;
  EXCEPTION WHEN invalid_parameter_value OR invalid_text_representation THEN
    pg_st := SQLSTATE;
  END;
  BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE q;
  EXCEPTION WHEN invalid_parameter_value OR invalid_text_representation THEN
    sift_st := SQLSTATE;
  END;
  IF pg_st <> sift_st OR pg_st = '00000' THEN
    RETURN format('SQLSTATE_MISMATCH pg=%s sift=%s', pg_st, sift_st);
  END IF;
  RETURN 'ok';
END $$;

SELECT 'cte_fence_error_order' AS case_name, pg_temp.check_cte_fence();

DROP TABLE csa_facts, csa_lookup, csa_witness, csa_groups CASCADE;
DROP EXTENSION pg_sift;
