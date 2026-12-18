-- Scope input layout, generic-plan partition pruning (0 -> 1 -> 2 -> 0),
-- multi-period bounds, dim sets, INNER/LEFT empty inputs and substitutions,
-- deferred lookup + member cover rescans, per-run lookup release, error
-- cleanup, and native partitioned member_rollup under both rejection gates.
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

-- Shared scope pairs and dimensions.
CREATE TABLE bl_sets (
  set_id int NOT NULL,
  foreign_id int NOT NULL,
  PRIMARY KEY (set_id, foreign_id)
) WITH (autovacuum_enabled = false);
INSERT INTO bl_sets
  SELECT 10, i FROM generate_series(1, 8) i
  UNION ALL
  SELECT 20, i FROM generate_series(9, 12) i;

CREATE TABLE bl_dim_a (
  dim_a_id int PRIMARY KEY,
  label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO bl_dim_a VALUES (1, 'alpha'), (2, 'beta'), (3, 'gamma');

CREATE TABLE bl_dim_empty (
  dim_a_id int PRIMARY KEY,
  label text NOT NULL
) WITH (autovacuum_enabled = false);

-- Partitioned facts: 2024 and 2025 partitions; dim_a_id in 1..4 so 4 is unmatched in bl_dim_a.
CREATE TABLE bl_facts (
  id int NOT NULL,
  foreign_id int NOT NULL,
  event_date date NOT NULL,
  dim_a_id int NOT NULL,
  category_id int NOT NULL,
  value_num numeric(10,2) NOT NULL
) PARTITION BY RANGE (event_date);

CREATE TABLE bl_facts_2024 PARTITION OF bl_facts
  FOR VALUES FROM ('2024-01-01') TO ('2025-01-01') WITH (autovacuum_enabled = false);
CREATE TABLE bl_facts_2025 PARTITION OF bl_facts
  FOR VALUES FROM ('2025-01-01') TO ('2026-01-01') WITH (autovacuum_enabled = false);

INSERT INTO bl_facts
SELECT g, 1 + (g % 12),
       DATE '2024-01-01' + (g % 360),
       1 + (g % 4),
       1 + (g % 5),
       ((g % 30) + 1)::numeric(10,2)
FROM generate_series(1, 1024) g;

INSERT INTO bl_facts
SELECT 10000 + g, 1 + (g % 12),
       DATE '2025-01-01' + (g % 360),
       1 + (g % 4),
       1 + (g % 5),
       ((g % 30) + 2)::numeric(10,2)
FROM generate_series(1, 1024) g;

VACUUM (FREEZE, ANALYZE) bl_sets, bl_dim_a, bl_dim_empty, bl_facts;

CREATE INDEX bl_sets_log ON bl_sets USING sift_col (foreign_id, set_id)
  WITH (track_changes = 'ctid');
CREATE INDEX bl_facts_2024_col ON bl_facts_2024
  USING sift_col (id, foreign_id, event_date, dim_a_id, category_id, value_num)
  WITH (key_order = 'foreign_id, event_date', preagg = 'basic');
CREATE INDEX bl_facts_2025_col ON bl_facts_2025
  USING sift_col (id, foreign_id, event_date, dim_a_id, category_id, value_num)
  WITH (key_order = 'foreign_id, event_date', preagg = 'basic');
CREATE INDEX bl_facts_2024_scope ON bl_facts_2024 USING sift_scope (foreign_id, event_date)
  WITH (base = 'bl_facts_2024_col', pairs = 'bl_sets(foreign_id, set_id) using bl_sets_pkey',
        dims = 'dim_a_id, category_id', measures = 'value_num');
CREATE INDEX bl_facts_2025_scope ON bl_facts_2025 USING sift_scope (foreign_id, event_date)
  WITH (base = 'bl_facts_2025_col', pairs = 'bl_sets(foreign_id, set_id) using bl_sets_pkey',
        dims = 'dim_a_id, category_id', measures = 'value_num');

-- Non-partitioned facts for dim joins, deferred lookups, multi-period, member_cover & error cleanup.
CREATE TABLE bl_flat (
  id int PRIMARY KEY,
  foreign_id int NOT NULL,
  event_date date NOT NULL,
  dim_a_id int NOT NULL,
  category_id int NOT NULL,
  value_num numeric(10,2) NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO bl_flat
SELECT g, 1 + (g % 12),
       DATE '2024-01-01' + (g % 180),
       1 + (g % 4),
       1 + (g % 5),
       ((g % 25) + 1)::numeric(10,2)
FROM generate_series(1, 1536) g;

CREATE TABLE bl_lkp (
  dim_a_id int NOT NULL,
  category_id int NOT NULL,
  label text NOT NULL,
  PRIMARY KEY (dim_a_id, category_id)
) WITH (autovacuum_enabled = false);
INSERT INTO bl_lkp
SELECT d, c, 'L' || d || '_' || c
FROM generate_series(1, 3) d, generate_series(1, 4) c;

CREATE TABLE bl_lkp_empty (
  dim_a_id int NOT NULL,
  category_id int NOT NULL,
  label text NOT NULL,
  PRIMARY KEY (dim_a_id, category_id)
) WITH (autovacuum_enabled = false);

CREATE TABLE bl_witness (
  seq int PRIMARY KEY,
  foreign_id int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO bl_witness
SELECT g, 1 + ((g - 1) % 8) FROM generate_series(1, 24) g;

VACUUM (FREEZE, ANALYZE) bl_flat, bl_lkp, bl_lkp_empty, bl_witness;

CREATE INDEX bl_flat_col ON bl_flat
  USING sift_col (id, foreign_id, event_date, dim_a_id, category_id, value_num)
  WITH (key_order = 'foreign_id, event_date', preagg = 'basic');
CREATE INDEX bl_flat_scope ON bl_flat USING sift_scope (foreign_id, event_date)
  WITH (base = 'bl_flat_col', pairs = 'bl_sets(foreign_id, set_id) using bl_sets_pkey',
        dims = 'dim_a_id, category_id', measures = 'value_num');

-- Helper: run Sift first (so PREPARE caches the Sift generic plan), then compare
-- against native PG via bidirectional EXCEPT ALL.
CREATE FUNCTION pg_temp.check_pair(p_sift text, p_native text, p_expect_scope boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  p jsonb;
  d int;
  want_rows int;
  got_rows int;
  has_scope boolean;
  stored int;
  parts int;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE bl_got AS ' || p_sift INTO j;
  SELECT count(*) INTO got_rows FROM bl_got;

  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE bl_want AS ' || p_native;
  SELECT count(*) INTO want_rows FROM bl_want;

  SELECT count(*) INTO d FROM (
    (TABLE bl_want EXCEPT ALL TABLE bl_got)
    UNION ALL
    (TABLE bl_got EXCEPT ALL TABLE bl_want)
  ) delta;
  DROP TABLE bl_want, bl_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s want=%s got=%s', d, want_rows, got_rows);
  END IF;

  p := j #> '{0,Plan}';
  has_scope := EXISTS (
    SELECT 1 FROM jsonb_path_query(p, 'strict $.**."Custom Plan Provider"') v
    WHERE v #>> '{}' = 'Sift Scope Summary'
  );
  IF has_scope <> p_expect_scope THEN
    RETURN format('PROVIDER_MISMATCH expect_scope=%s got_scope=%s', p_expect_scope, has_scope);
  END IF;

  stored := coalesce((SELECT sum((v #>> '{}')::int)
    FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') v), 0);
  parts := coalesce((SELECT max((v #>> '{}')::int)
    FROM jsonb_path_query(p, 'strict $.**."Partitions Considered"') v), -1);
  RETURN format('ok rows=%s scope=%s stored=%s parts=%s', got_rows, has_scope, stored, parts);
END $$;

CREATE FUNCTION pg_temp.check_sql(p_sql text, p_expect_scope boolean) RETURNS text LANGUAGE sql AS $$
  SELECT pg_temp.check_pair(p_sql, p_sql, p_expect_scope);
$$;

SET plan_cache_mode = force_generic_plan;

-- 1. Generic-plan partitioned scalar: 0 -> 1 -> 2 -> 0 partitions.
PREPARE bl_part_scalar(int, date, date) AS
SELECT count(*) AS n, sum(f.value_num) AS s
FROM bl_facts f
JOIN bl_sets p ON p.foreign_id = f.foreign_id
WHERE p.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3;

SELECT 'part_scalar_0a', pg_temp.check_pair(
  'EXECUTE bl_part_scalar(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01''',
  true);
SELECT 'part_scalar_1', pg_temp.check_pair(
  'EXECUTE bl_part_scalar(10, ''2024-01-01'', ''2024-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-07-01''',
  true);
SELECT 'part_scalar_2', pg_temp.check_pair(
  'EXECUTE bl_part_scalar(10, ''2024-01-01'', ''2025-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2025-07-01''',
  true);
SELECT 'part_scalar_0b', pg_temp.check_pair(
  'EXECUTE bl_part_scalar(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01''',
  true);

-- 2. Generic-plan partitioned scalar with HAVING (> 0 and = 0): 0 -> 1 -> 2 -> 0.
PREPARE bl_part_having_gt0(int, date, date) AS
SELECT count(*) AS n, sum(f.value_num) AS s
FROM bl_facts f
JOIN bl_sets p ON p.foreign_id = f.foreign_id
WHERE p.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
HAVING count(*) > 0;

PREPARE bl_part_having_eq0(int, date, date) AS
SELECT count(*) AS n, sum(f.value_num) AS s
FROM bl_facts f
JOIN bl_sets p ON p.foreign_id = f.foreign_id
WHERE p.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
HAVING count(*) = 0;

SELECT 'part_hgt0_0a', pg_temp.check_pair(
  'EXECUTE bl_part_having_gt0(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' HAVING count(*) > 0',
  true);
SELECT 'part_hgt0_1', pg_temp.check_pair(
  'EXECUTE bl_part_having_gt0(10, ''2024-01-01'', ''2024-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-07-01'' HAVING count(*) > 0',
  true);
SELECT 'part_hgt0_2', pg_temp.check_pair(
  'EXECUTE bl_part_having_gt0(10, ''2024-01-01'', ''2025-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2025-07-01'' HAVING count(*) > 0',
  true);
SELECT 'part_hgt0_0b', pg_temp.check_pair(
  'EXECUTE bl_part_having_gt0(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' HAVING count(*) > 0',
  true);

SELECT 'part_heq0_0a', pg_temp.check_pair(
  'EXECUTE bl_part_having_eq0(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' HAVING count(*) = 0',
  true);
SELECT 'part_heq0_1', pg_temp.check_pair(
  'EXECUTE bl_part_having_eq0(10, ''2024-01-01'', ''2024-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-07-01'' HAVING count(*) = 0',
  true);
SELECT 'part_heq0_2', pg_temp.check_pair(
  'EXECUTE bl_part_having_eq0(10, ''2024-01-01'', ''2025-07-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2025-07-01'' HAVING count(*) = 0',
  true);
SELECT 'part_heq0_0b', pg_temp.check_pair(
  'EXECUTE bl_part_having_eq0(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets p ON p.foreign_id = f.foreign_id WHERE p.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' HAVING count(*) = 0',
  true);

-- 3. Generic-plan partitioned GROUP BY month: 0 -> 1 -> 2 -> 0 partitions.
PREPARE bl_part_month(int, date, date) AS
SELECT date_trunc('month', f.event_date) AS m, count(*) AS n, sum(f.value_num) AS s
FROM bl_facts f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
GROUP BY 1;

SELECT 'part_month_0a', pg_temp.check_pair(
  'EXECUTE bl_part_month(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' GROUP BY 1',
  true);
SELECT 'part_month_1', pg_temp.check_pair(
  'EXECUTE bl_part_month(10, ''2024-01-01'', ''2024-04-01'')',
  'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-04-01'' GROUP BY 1',
  true);
SELECT 'part_month_2', pg_temp.check_pair(
  'EXECUTE bl_part_month(10, ''2024-11-01'', ''2025-03-01'')',
  'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-11-01'' AND f.event_date < DATE ''2025-03-01'' GROUP BY 1',
  true);
SELECT 'part_month_0b', pg_temp.check_pair(
  'EXECUTE bl_part_month(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT date_trunc(''month'', f.event_date) AS m, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' GROUP BY 1',
  true);

-- 4. Partitioned member_rollup is rejected by both planner gates -> plans natively, matches PG.
PREPARE bl_part_rollup(int, date, date) AS
SELECT f.foreign_id, count(*) AS n, sum(f.value_num) AS s
FROM bl_facts f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
GROUP BY GROUPING SETS ((f.foreign_id), ());

SELECT 'part_rollup_0', pg_temp.check_pair(
  'EXECUTE bl_part_rollup(10, ''2026-01-01'', ''2026-02-01'')',
  'SELECT f.foreign_id, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' GROUP BY GROUPING SETS ((f.foreign_id), ())',
  false);
SELECT 'part_rollup_1', pg_temp.check_pair(
  'EXECUTE bl_part_rollup(10, ''2024-01-01'', ''2024-07-01'')',
  'SELECT f.foreign_id, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-07-01'' GROUP BY GROUPING SETS ((f.foreign_id), ())',
  false);
SELECT 'part_rollup_2', pg_temp.check_pair(
  'EXECUTE bl_part_rollup(10, ''2024-01-01'', ''2025-07-01'')',
  'SELECT f.foreign_id, count(*) AS n, sum(f.value_num) AS s FROM bl_facts f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2025-07-01'' GROUP BY GROUPING SETS ((f.foreign_id), ())',
  false);

-- 5. Generic-plan LEFT dim join with COALESCE substitution + dim_set + INNER empty dim input.
PREPARE bl_flat_left_dim(int, date, date, int[]) AS
SELECT coalesce(d.label, 'fallback') AS lbl, count(*) AS n, sum(f.value_num) AS s
FROM bl_flat f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
LEFT JOIN bl_dim_a d ON d.dim_a_id = f.dim_a_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
  AND f.category_id = ANY($4)
GROUP BY 1;

SELECT 'flat_left_dim_1', pg_temp.check_pair(
  'EXECUTE bl_flat_left_dim(10, ''2024-01-01'', ''2024-06-01'', ARRAY[1,3])',
  'SELECT coalesce(d.label, ''fallback'') AS lbl, count(*) AS n, sum(f.value_num) AS s FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_dim_a d ON d.dim_a_id = f.dim_a_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-06-01'' AND f.category_id = ANY(ARRAY[1,3]) GROUP BY 1',
  true);
SELECT 'flat_left_dim_empty', pg_temp.check_pair(
  'EXECUTE bl_flat_left_dim(10, ''2026-01-01'', ''2026-02-01'', ARRAY[1,3])',
  'SELECT coalesce(d.label, ''fallback'') AS lbl, count(*) AS n, sum(f.value_num) AS s FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_dim_a d ON d.dim_a_id = f.dim_a_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2026-01-01'' AND f.event_date < DATE ''2026-02-01'' AND f.category_id = ANY(ARRAY[1,3]) GROUP BY 1',
  true);

PREPARE bl_flat_inner_empty_scalar(int, date, date) AS
SELECT count(*) AS n, sum(f.value_num) AS s
FROM bl_flat f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
JOIN bl_dim_empty d ON d.dim_a_id = f.dim_a_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3;

PREPARE bl_flat_inner_empty_grp(int, date, date) AS
SELECT d.label, count(*) AS n
FROM bl_flat f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
JOIN bl_dim_empty d ON d.dim_a_id = f.dim_a_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
GROUP BY d.label;

SELECT 'flat_in_emp_sc', pg_temp.check_pair(
  'EXECUTE bl_flat_inner_empty_scalar(10, ''2024-01-01'', ''2024-06-01'')',
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_dim_empty d ON d.dim_a_id = f.dim_a_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-06-01''',
  true);
SELECT 'flat_in_emp_gr', pg_temp.check_pair(
  'EXECUTE bl_flat_inner_empty_grp(10, ''2024-01-01'', ''2024-06-01'')',
  'SELECT d.label, count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_dim_empty d ON d.dim_a_id = f.dim_a_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-06-01'' GROUP BY d.label',
  true);

-- 6. Combined layout: multi-period VALUES + deferred lookup + LEFT substitution + dim_set + member_cover array + rescans.
PREPARE bl_flat_combo_arr(int, date, date, int[], int[]) AS
SELECT w.p, coalesce(l.label, 'none') AS lbl, count(*) AS n, sum(f.value_num) AS s
FROM (VALUES (1, DATE '2024-01-01', DATE '2024-03-01'),
             (2, DATE '2024-03-01', DATE '2024-06-01')) AS w(p, lo, hi)
JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi
JOIN bl_sets s ON s.foreign_id = f.foreign_id
LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id
WHERE s.set_id = $1 AND f.event_date >= $2 AND f.event_date < $3
  AND f.category_id = ANY($4)
  AND f.foreign_id = ANY($5)
GROUP BY w.p, coalesce(l.label, 'none');

SELECT 'flat_combo_arr_1', pg_temp.check_pair(
  'EXECUTE bl_flat_combo_arr(10, ''2024-01-01'', ''2024-06-01'', ARRAY[1,2,5], ARRAY[1,2,3,4,5,6,7,8])',
  'SELECT w.p, coalesce(l.label, ''none'') AS lbl, count(*) AS n, sum(f.value_num) AS s FROM (VALUES (1, DATE ''2024-01-01'', DATE ''2024-03-01''), (2, DATE ''2024-03-01'', DATE ''2024-06-01'')) AS w(p, lo, hi) JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-06-01'' AND f.category_id = ANY(ARRAY[1,2,5]) AND f.foreign_id = ANY(ARRAY[1,2,3,4,5,6,7,8]) GROUP BY w.p, coalesce(l.label, ''none'')',
  true);
SELECT 'flat_combo_arr_2', pg_temp.check_pair(
  'EXECUTE bl_flat_combo_arr(10, ''2024-02-01'', ''2024-05-01'', ARRAY[2,3], ARRAY[1,2,3,4,5,6,7,8,99])',
  'SELECT w.p, coalesce(l.label, ''none'') AS lbl, count(*) AS n, sum(f.value_num) AS s FROM (VALUES (1, DATE ''2024-01-01'', DATE ''2024-03-01''), (2, DATE ''2024-03-01'', DATE ''2024-06-01'')) AS w(p, lo, hi) JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-02-01'' AND f.event_date < DATE ''2024-05-01'' AND f.category_id = ANY(ARRAY[2,3]) AND f.foreign_id = ANY(ARRAY[1,2,3,4,5,6,7,8,99]) GROUP BY w.p, coalesce(l.label, ''none'')',
  true);
-- Uncovered member array falls back cleanly to join and matches native PG.
SELECT 'flat_combo_arr_fb', pg_temp.check_pair(
  'EXECUTE bl_flat_combo_arr(10, ''2024-01-01'', ''2024-06-01'', ARRAY[1,2], ARRAY[1,2,3])',
  'SELECT w.p, coalesce(l.label, ''none'') AS lbl, count(*) AS n, sum(f.value_num) AS s FROM (VALUES (1, DATE ''2024-01-01'', DATE ''2024-03-01''), (2, DATE ''2024-03-01'', DATE ''2024-06-01'')) AS w(p, lo, hi) JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 AND f.event_date >= DATE ''2024-01-01'' AND f.event_date < DATE ''2024-06-01'' AND f.category_id = ANY(ARRAY[1,2]) AND f.foreign_id = ANY(ARRAY[1,2,3]) GROUP BY w.p, coalesce(l.label, ''none'')',
  true);

-- Covering semi-join witness rel + VALUES periods + dim_set (ps_member_rel + multiplied bounds + expr_dim_sets).
PREPARE bl_flat_combo_rel(int, int[]) AS
SELECT w.p, count(*) AS n, sum(f.value_num) AS s
FROM (VALUES (1, DATE '2024-01-01', DATE '2024-03-01'),
             (2, DATE '2024-03-01', DATE '2024-06-01')) AS w(p, lo, hi)
JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi
WHERE f.foreign_id IN (SELECT foreign_id FROM bl_sets WHERE set_id = $1)
  AND f.foreign_id IN (SELECT foreign_id FROM bl_witness)
  AND f.category_id = ANY($2)
GROUP BY w.p;

SELECT 'flat_combo_rel_1', pg_temp.check_pair(
  'EXECUTE bl_flat_combo_rel(10, ARRAY[1,2,5])',
  'SELECT w.p, count(*) AS n, sum(f.value_num) AS s FROM (VALUES (1, DATE ''2024-01-01'', DATE ''2024-03-01''), (2, DATE ''2024-03-01'', DATE ''2024-06-01'')) AS w(p, lo, hi) JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi WHERE f.foreign_id IN (SELECT foreign_id FROM bl_sets WHERE set_id = 10) AND f.foreign_id IN (SELECT foreign_id FROM bl_witness) AND f.category_id = ANY(ARRAY[1,2,5]) GROUP BY w.p',
  true);
SELECT 'flat_combo_rel_2', pg_temp.check_pair(
  'EXECUTE bl_flat_combo_rel(10, ARRAY[3,4])',
  'SELECT w.p, count(*) AS n, sum(f.value_num) AS s FROM (VALUES (1, DATE ''2024-01-01'', DATE ''2024-03-01''), (2, DATE ''2024-03-01'', DATE ''2024-06-01'')) AS w(p, lo, hi) JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi WHERE f.foreign_id IN (SELECT foreign_id FROM bl_sets WHERE set_id = 10) AND f.foreign_id IN (SELECT foreign_id FROM bl_witness) AND f.category_id = ANY(ARRAY[3,4]) GROUP BY w.p',
  true);

-- 7. Empty lookup parity (INNER empty, LEFT empty with COALESCE, scalar vs grouped, HAVING, merged-empty).
SELECT 'lkp_empty_inner_scalar', pg_temp.check_sql(
  'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10',
  true);
SELECT 'lkp_empty_inner_grp', pg_temp.check_sql(
  'SELECT l.label, count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 GROUP BY l.label',
  true);
SELECT 'lkp_empty_left_coalesce', pg_temp.check_sql(
  'SELECT coalesce(l.label, ''fallback'') AS lbl, count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 GROUP BY 1',
  true);
SELECT 'lkp_empty_having_eq0', pg_temp.check_sql(
  'SELECT count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = 10 HAVING count(*) = 0',
  true);
SELECT 'lkp_empty_merged_grp', pg_temp.check_sql(
  'SELECT l.label, count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = ANY(ARRAY[10, 20]) AND f.event_date >= DATE ''2026-01-01'' GROUP BY l.label',
  true);
SELECT 'lkp_empty_merged_scalar', pg_temp.check_sql(
  'SELECT count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id JOIN bl_lkp_empty l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = ANY(ARRAY[10, 20]) AND f.event_date >= DATE ''2026-01-01''',
  true);

-- 8. Per-run lookup release: sift agg scope lookup context is freed before first FETCH.
CREATE FUNCTION pg_temp.check_lookup_release() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  cur refcursor;
  rec record;
  lkp_bytes bigint;
BEGIN
  OPEN cur FOR
    SELECT w.p, coalesce(l.label, 'none') AS lbl, count(*) AS n
    FROM (VALUES (1, DATE '2024-01-01', DATE '2024-03-01'),
                 (2, DATE '2024-03-01', DATE '2024-06-01')) AS w(p, lo, hi)
    JOIN bl_flat f ON f.event_date >= w.lo AND f.event_date < w.hi
    JOIN bl_sets s ON s.foreign_id = f.foreign_id
    LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id
    WHERE s.set_id = 10
    GROUP BY w.p, coalesce(l.label, 'none')
    ORDER BY 1, 2;
  FETCH cur INTO rec;
  SELECT coalesce(sum(used_bytes), 0) INTO lkp_bytes
  FROM pg_backend_memory_contexts
  WHERE name = 'sift agg scope lookup';
  CLOSE cur;
  RETURN format('ok lkp_bytes=%s', lkp_bytes);
END $$;

SELECT 'lookup_release', pg_temp.check_lookup_release();

-- 9. Outer LATERAL rescan over scope summary with deferred lookup + dim_set.
SELECT 'lateral_rescan', pg_temp.check_sql(
  'SELECT q.sid, x.lbl, x.n FROM (VALUES (10), (20)) AS q(sid) CROSS JOIN LATERAL (SELECT coalesce(l.label, ''none'') AS lbl, count(*) AS n FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id LEFT JOIN bl_lkp l ON l.dim_a_id = f.dim_a_id AND l.category_id = f.category_id WHERE s.set_id = q.sid AND f.category_id = ANY(ARRAY[1,2]) GROUP BY 1) x ORDER BY 1, 2',
  true);

-- 10. Error cleanup during scope_run (raising member_cover expr after summary open), then clean re-execution.
PREPARE bl_err_cover(int, int) AS
SELECT count(*) AS n, sum(f.value_num) AS s
FROM bl_flat f
JOIN bl_sets s ON s.foreign_id = f.foreign_id
WHERE s.set_id = $1
  AND f.foreign_id = ANY(ARRAY[1, 2, 3, 4, 5, 6, 7, 8, 1 / $2]);

CREATE FUNCTION pg_temp.check_error_cleanup() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  st text := '00000';
  rec record;
BEGIN
  BEGIN
    EXECUTE 'EXECUTE bl_err_cover(10, 0)' INTO rec;
  EXCEPTION WHEN division_by_zero THEN
    st := SQLSTATE;
  END;
  IF st <> '22012' THEN
    RETURN format('UNEXPECTED_STATE=%s', st);
  END IF;
  RETURN pg_temp.check_pair(
    'EXECUTE bl_err_cover(10, 1)',
    'SELECT count(*) AS n, sum(f.value_num) AS s FROM bl_flat f JOIN bl_sets s ON s.foreign_id = f.foreign_id WHERE s.set_id = 10 AND f.foreign_id = ANY(ARRAY[1, 2, 3, 4, 5, 6, 7, 8, 1])',
    true);
END $$;

SELECT 'error_cleanup', pg_temp.check_error_cleanup();

RESET plan_cache_mode;
DEALLOCATE ALL;
DROP TABLE bl_flat, bl_lkp, bl_lkp_empty, bl_witness, bl_facts, bl_dim_a, bl_dim_empty, bl_sets CASCADE;
DROP EXTENSION pg_sift;
