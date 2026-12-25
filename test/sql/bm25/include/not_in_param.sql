\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE EXTENSION pg_sift;

CREATE TABLE docs (
  id int PRIMARY KEY,
  k1 int,
  k2 int,
  body text NOT NULL
);

-- Include NULLs in k2 (every 200th row) and wide range in k1 (forces non-table fallback)
INSERT INTO docs
SELECT g,
       CASE WHEN g % 200 = 0 THEN NULL ELSE g * 100 END,
       CASE WHEN g % 200 = 0 THEN NULL ELSE g % 100 END,
       'alpha ' || CASE WHEN g % 500 = 1 THEN 'alpha alpha ' ELSE '' END || 'beta' || (g % 50)
FROM generate_series(1, 20000) g;

CREATE INDEX bm25_idx ON docs USING sift (body) INCLUDE (k1, k2);
ANALYZE docs;

CREATE FUNCTION plan_join_tests(sql text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  line text;
  m text[];
BEGIN
  FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || sql LOOP
    m := regexp_match(line, 'Included-Column and Join Tests: ([0-9]+)');
    IF m IS NOT NULL THEN
      RETURN m[1]::int;
    END IF;
  END LOOP;
  RETURN 0;
END;
$$;

CREATE FUNCTION plan_candidates(sql text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
  line text;
  m text[];
BEGIN
  FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || sql LOOP
    m := regexp_match(line, '([0-9]+) candidate rows');
    IF m IS NOT NULL THEN
      RETURN m[1]::int;
    END IF;
  END LOOP;
  RETURN -1;
END;
$$;

CREATE FUNCTION check_parity(sql text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  diff_cnt bigint;
BEGIN
  EXECUTE 'CREATE TEMP TABLE _p_on ON COMMIT DROP AS ' || sql;
  PERFORM set_config('sift.enable_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE _p_off ON COMMIT DROP AS ' || sql;
  PERFORM set_config('sift.enable_scan', 'on', true);
  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM _p_on EXCEPT ALL SELECT * FROM _p_off)
    UNION ALL
    (SELECT * FROM _p_off EXCEPT ALL SELECT * FROM _p_on)
  ) d;
  DROP TABLE _p_on, _p_off;
  RETURN diff_cnt = 0;
END;
$$;

-- 1. NOT IN on INCLUDE column (const list): pushdown enabled, excludes NULL column rows, parity with seqscan
SELECT plan_join_tests($$
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k2 NOT IN (0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98)
  ORDER BY sift.score(d.ctid) DESC
  LIMIT 10
$$) = 1 AS notin_pushed;

SELECT plan_candidates($$
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k2 NOT IN (0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98)
  ORDER BY sift.score(d.ctid) DESC
  LIMIT 10
$$) <= 50 AS notin_cands_ok;

SELECT check_parity($$
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k2 NOT IN (0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 20
$$) AS notin_parity;

-- 2. NOT IN with NULL in the list: must return 0 rows and match seqscan
SELECT count(*) = 0 AS notin_with_null_empty
FROM docs d
WHERE d.body @@> 'alpha'
  AND d.k2 NOT IN (1, NULL);

SELECT check_parity($$
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k2 NOT IN (1, 2, NULL)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS notin_with_null_parity;

-- 3. Empty <> ALL ('{}'): vacuously true even when k2 IS NULL
SELECT check_parity($$
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k2 <> ALL ('{}'::int[])
    AND d.k2 IS NULL
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS notin_empty_array_includes_nulls;

-- 4. NOT IN on wide-range column k1 (exercises decoded fallback path)
SELECT check_parity($$
  SELECT d.id, d.k1
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND d.k1 NOT IN (100, 200, 300, 50100)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 20
$$) AS notin_wide_col_parity;

-- 5. Generic-plan PARAM_EXTERN: k2 = $1 (including commuted $1 < k2 and NULL param)
SET plan_cache_mode = force_generic_plan;

PREPARE q_eq(int) AS
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha' AND d.k2 = $1
  ORDER BY sift.score(d.ctid) DESC
  LIMIT 10;

SELECT plan_join_tests('EXECUTE q_eq(99)') = 1 AS param_eq_pushed;
SELECT plan_candidates('EXECUTE q_eq(99)') <= 50 AS param_eq_cands_ok;

PREPARE q_eq_det(int) AS
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha' AND d.k2 = $1
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10;

SELECT check_parity('EXECUTE q_eq_det(99)') AS param_eq_99_parity;
SELECT check_parity('EXECUTE q_eq_det(7)') AS param_eq_7_parity;
SELECT check_parity('EXECUTE q_eq_det(NULL)') AS param_eq_null_parity;

-- Commuted operand order ($1 <= k2)
PREPARE q_comm(int) AS
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha' AND $1 <= d.k2
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10;

SELECT plan_join_tests('EXECUTE q_comm(98)') = 1 AS param_comm_pushed;
SELECT check_parity('EXECUTE q_comm(98)') AS param_comm_98_parity;
SELECT check_parity('EXECUTE q_comm(NULL)') AS param_comm_null_parity;

-- Parameterized ANY / NOT ALL (array Param)
PREPARE q_any(int[]) AS
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha' AND d.k2 = ANY($1)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10;

PREPARE q_notall(int[]) AS
  SELECT d.id, d.k2
  FROM docs d
  WHERE d.body @@> 'alpha' AND d.k2 <> ALL($1)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10;

SELECT plan_join_tests('EXECUTE q_any(ARRAY[99])') = 1 AS param_any_pushed;
SELECT check_parity('EXECUTE q_any(ARRAY[99])') AS param_any_99_parity;
SELECT check_parity('EXECUTE q_any(ARRAY[99, NULL])') AS param_any_with_null_parity;
SELECT check_parity('EXECUTE q_any(ARRAY[]::int[])') AS param_any_empty_parity;
SELECT check_parity('EXECUTE q_any(NULL::int[])') AS param_any_null_parity;

SELECT plan_join_tests('EXECUTE q_notall(ARRAY[0,1,2,3])') = 1 AS param_notall_pushed;
SELECT check_parity('EXECUTE q_notall(ARRAY[0,1,2,3])') AS param_notall_vals_parity;
SELECT check_parity('EXECUTE q_notall(ARRAY[0, NULL])') AS param_notall_with_null_parity;
SELECT check_parity('EXECUTE q_notall(ARRAY[]::int[])') AS param_notall_empty_parity;
SELECT check_parity('EXECUTE q_notall(NULL::int[])') AS param_notall_null_parity;

-- Parameterized COUNT(*)
PREPARE q_cnt(int) AS
  SELECT count(*)
  FROM docs d
  WHERE d.body @@> 'alpha' AND d.k2 = $1;

SELECT check_parity('EXECUTE q_cnt(99)') AS param_count_99_parity;
SELECT check_parity('EXECUTE q_cnt(NULL)') AS param_count_null_parity;

DEALLOCATE q_eq;
DEALLOCATE q_eq_det;
DEALLOCATE q_comm;
DEALLOCATE q_any;
DEALLOCATE q_notall;
DEALLOCATE q_cnt;
SET plan_cache_mode = auto;

-- 6. Correlated LATERAL rescan (PARAM_EXEC) across multiple values including NULL
SELECT check_parity($$
  SELECT v.target, d.id, d.k2
  FROM (VALUES (7), (99), (NULL::int)) AS v(target)
  JOIN LATERAL (
    SELECT d.id, d.k2
    FROM docs d
    WHERE d.body @@> 'alpha' AND d.k2 = v.target
    ORDER BY sift.score(d.ctid) DESC, d.id ASC
    LIMIT 5
  ) d ON true
  ORDER BY v.target NULLS LAST, d.id
$$) AS lateral_param_exec_parity;

DROP FUNCTION check_parity(text);
DROP FUNCTION plan_candidates(text);
DROP FUNCTION plan_join_tests(text);
DROP TABLE docs;
DROP EXTENSION pg_sift;
