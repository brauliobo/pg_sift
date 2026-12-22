\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE EXTENSION pg_sift;

CREATE TABLE dims (
  k1 int PRIMARY KEY,
  k2 int NOT NULL
);
INSERT INTO dims SELECT g, g % 100 FROM generate_series(1, 500) g;

CREATE TABLE dims2 (
  id int PRIMARY KEY,
  k3 int NOT NULL
);
INSERT INTO dims2 SELECT g, g % 50 FROM generate_series(1, 500) g;

CREATE TABLE docs (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  k2 int NOT NULL,
  body text NOT NULL
);
INSERT INTO docs
SELECT g,
       1 + (g % 500),
       g % 100,
       'alpha ' || CASE WHEN g % 500 = 1 THEN 'alpha alpha ' ELSE '' END || 'beta' || (g % 50)
FROM generate_series(1, 20000) g;

CREATE INDEX bm25_idx ON docs USING sift (body) INCLUDE (k1, k2);
ANALYZE docs, dims, dims2;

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

-- 1. INNER JOIN + unrelated LEFT JOIN: pushdown enabled and matches seqscan
SELECT plan_join_tests($$
  SELECT d.id, l.k3
  FROM docs d
  JOIN dims m ON m.k1 = d.k1
  LEFT JOIN dims2 l ON l.id = d.id
  WHERE d.body @@> 'alpha' AND m.k2 = 7
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) = 1 AS inner_with_left_pushed;

SELECT plan_candidates($$
  SELECT d.id, l.k3
  FROM docs d
  JOIN dims m ON m.k1 = d.k1
  LEFT JOIN dims2 l ON l.id = d.id
  WHERE d.body @@> 'alpha' AND m.k2 = 7
  ORDER BY sift.score(d.ctid) DESC
  LIMIT 10
$$) <= 50 AS inner_with_left_cands_ok;

SELECT check_parity($$
  SELECT d.id, l.k3
  FROM docs d
  JOIN dims m ON m.k1 = d.k1
  LEFT JOIN dims2 l ON l.id = d.id
  WHERE d.body @@> 'alpha' AND m.k2 = 7
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS inner_with_left_parity;

-- 2. JOIN_SEMI (IN) + unrelated LEFT JOIN: pushdown enabled and matches seqscan
SELECT plan_join_tests($$
  SELECT d.id, l.k3
  FROM docs d
  LEFT JOIN dims2 l ON l.id = d.id
  WHERE d.body @@> 'alpha'
    AND d.k1 IN (SELECT k1 FROM dims WHERE k2 = 7)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) = 1 AS semi_with_left_pushed;

SELECT check_parity($$
  SELECT d.id, l.k3
  FROM docs d
  LEFT JOIN dims2 l ON l.id = d.id
  WHERE d.body @@> 'alpha'
    AND d.k1 IN (SELECT k1 FROM dims WHERE k2 = 7)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS semi_with_left_parity;

-- 3. INNER JOIN + unrelated NOT EXISTS (JOIN_ANTI): inner partner pushed, anti partner not
SELECT plan_join_tests($$
  SELECT d.id
  FROM docs d
  JOIN dims m ON m.k1 = d.k1
  WHERE d.body @@> 'alpha' AND m.k2 = 7
    AND NOT EXISTS (SELECT 1 FROM dims2 l WHERE l.id = d.id AND l.k3 = 1)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) = 1 AS inner_with_anti_pushed;

SELECT check_parity($$
  SELECT d.id
  FROM docs d
  JOIN dims m ON m.k1 = d.k1
  WHERE d.body @@> 'alpha' AND m.k2 = 7
    AND NOT EXISTS (SELECT 1 FROM dims2 l WHERE l.id = d.id AND l.k3 = 1)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS inner_with_anti_parity;

-- 4. LEFT JOIN with filter on nullable RHS: must NOT push
SELECT plan_join_tests($$
  SELECT d.id, m.k2
  FROM docs d
  LEFT JOIN dims m ON m.k1 = d.k1 AND m.k2 = 7
  WHERE d.body @@> 'alpha'
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) = 0 AS left_nullable_rhs_not_pushed;

SELECT check_parity($$
  SELECT d.id, m.k2
  FROM docs d
  LEFT JOIN dims m ON m.k1 = d.k1 AND m.k2 = 7
  WHERE d.body @@> 'alpha'
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS left_nullable_rhs_parity;

-- 5. BM25 rel on nullable side of LEFT JOIN: must NOT push
SELECT plan_join_tests($$
  SELECT m.k1, d.id
  FROM dims m
  LEFT JOIN docs d ON m.k1 = d.k1 AND d.body @@> 'alpha'
  WHERE m.k2 = 7
  ORDER BY m.k1, d.id
  LIMIT 20
$$) = 0 AS bm25_on_nullable_rhs_not_pushed;

SELECT check_parity($$
  SELECT m.k1, d.id
  FROM dims m
  LEFT JOIN docs d ON m.k1 = d.k1 AND d.body @@> 'alpha'
  WHERE m.k2 = 7
  ORDER BY m.k1, d.id
  LIMIT 20
$$) AS bm25_on_nullable_rhs_parity;

-- 6. ANTI JOIN (NOT EXISTS): must NOT push
SELECT plan_join_tests($$
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND NOT EXISTS (SELECT 1 FROM dims m WHERE m.k1 = d.k1 AND m.k2 = 7)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) = 0 AS anti_join_not_pushed;

SELECT check_parity($$
  SELECT d.id
  FROM docs d
  WHERE d.body @@> 'alpha'
    AND NOT EXISTS (SELECT 1 FROM dims m WHERE m.k1 = d.k1 AND m.k2 = 7)
  ORDER BY sift.score(d.ctid) DESC, d.id ASC
  LIMIT 10
$$) AS anti_join_parity;

-- 7. FULL JOIN: must NOT push
SELECT plan_join_tests($$
  SELECT d.id, m.k1
  FROM docs d
  FULL JOIN dims m ON m.k1 = d.k1 AND d.body @@> 'alpha' AND m.k2 = 7
  ORDER BY d.id NULLS LAST, m.k1 NULLS LAST
  LIMIT 20
$$) = 0 AS full_join_not_pushed;

SELECT check_parity($$
  SELECT d.id, m.k1
  FROM docs d
  FULL JOIN dims m ON m.k1 = d.k1 AND d.body @@> 'alpha' AND m.k2 = 7
  ORDER BY d.id NULLS LAST, m.k1 NULLS LAST
  LIMIT 20
$$) AS full_join_parity;

-- 8. INNER JOIN nested inside nullable RHS of LEFT JOIN: must NOT push
SELECT plan_join_tests($$
  SELECT l.id, d.id AS doc_id
  FROM dims2 l
  LEFT JOIN (
    docs d JOIN dims m ON m.k1 = d.k1 AND m.k2 = 7 AND d.body @@> 'alpha'
  ) ON l.id = d.id
  WHERE l.k3 = 1
  ORDER BY l.id, d.id NULLS LAST
  LIMIT 20
$$) = 0 AS nested_inner_in_left_rhs_not_pushed;

SELECT check_parity($$
  SELECT l.id, d.id AS doc_id
  FROM dims2 l
  LEFT JOIN (
    docs d JOIN dims m ON m.k1 = d.k1 AND m.k2 = 7 AND d.body @@> 'alpha'
  ) ON l.id = d.id
  WHERE l.k3 = 1
  ORDER BY l.id, d.id NULLS LAST
  LIMIT 20
$$) AS nested_inner_in_left_rhs_parity;

DROP FUNCTION check_parity(text);
DROP FUNCTION plan_candidates(text);
DROP FUNCTION plan_join_tests(text);
DROP TABLE docs, dims, dims2;
DROP EXTENSION pg_sift;
