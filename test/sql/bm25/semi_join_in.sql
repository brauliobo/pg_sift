\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE EXTENSION pg_sift;

CREATE TABLE ents (
  id int PRIMARY KEY,
  body_txt text NOT NULL
);

CREATE TABLE rel_a (
  g int NOT NULL,
  id int NOT NULL
);

INSERT INTO ents
SELECT g, 'alpha beta ' || CASE WHEN g % 5 = 0 THEN 'needle ' ELSE '' END || 'item' || g
FROM generate_series(1, 30000) g;

INSERT INTO rel_a
SELECT (g % 100) + 1, g
FROM generate_series(1, 30000) g;

CREATE INDEX bm25_idx ON ents USING sift (body_txt) INCLUDE (id);
ANALYZE ents;
ANALYZE rel_a;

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

SELECT plan_join_tests($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE e.id IN (SELECT id FROM rel_a WHERE g = 1)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) = 1 AS in_has_one_test;

SELECT plan_candidates($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE e.id IN (SELECT id FROM rel_a WHERE g = 1)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) <= 1000 AS in_reduced_candidates;

SELECT plan_join_tests($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id = e.id AND r.g = 1)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) = 1 AS exists_has_one_test;

SELECT plan_candidates($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id = e.id AND r.g = 1)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) <= 1000 AS exists_reduced_candidates;

-- LEFT JOIN must not push a join test
SELECT plan_join_tests($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  LEFT JOIN rel_a r ON r.id = e.id AND r.g = 1
  WHERE e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) = 0 AS left_join_not_pushed;

-- Anti join (NOT EXISTS) must not push a join test
SELECT plan_join_tests($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE NOT EXISTS (SELECT 1 FROM rel_a r WHERE r.id = e.id AND r.g = 1)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) = 0 AS anti_join_not_pushed;

-- Non-equality semi qual must not push a join test and must match heap
SELECT plan_join_tests($$
  SELECT e.id, sift.score(e.ctid)
  FROM ents e
  WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id > e.id AND r.g = 1 AND r.id <= 1000)
    AND e.body_txt @@> 'alpha'
  ORDER BY sift.score(e.ctid) DESC
  LIMIT 20
$$) = 0 AS non_eq_semi_not_pushed;

WITH
  semi_res AS (
    SELECT e.id
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id > e.id AND r.g = 1 AND r.id <= 1000)
      AND e.body_txt @@> 'alpha'
    ORDER BY e.id
  ),
  heap_res AS (
    SELECT e.id
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id > e.id AND r.g = 1 AND r.id <= 1000)
      AND to_tsvector('simple', e.body_txt) @@ to_tsquery('simple', 'alpha')
    ORDER BY e.id
  )
SELECT count(*) = 0 AS non_eq_semi_heap_parity
FROM (
  (SELECT * FROM semi_res EXCEPT ALL SELECT * FROM heap_res)
  UNION ALL
  (SELECT * FROM heap_res EXCEPT ALL SELECT * FROM semi_res)
) d;

-- Cross-type equality semi-join (int vs bigint) in both operand orders
CREATE TABLE rel_b (
  g int NOT NULL,
  id bigint NOT NULL
);

INSERT INTO rel_b SELECT g, id::bigint FROM rel_a;
ANALYZE rel_b;

WITH
  lr_res AS (
    SELECT e.id
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_b r WHERE e.id = r.id AND r.g = 1)
      AND e.body_txt @@> 'alpha'
    ORDER BY e.id
  ),
  rl_res AS (
    SELECT e.id
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_b r WHERE r.id = e.id AND r.g = 1)
      AND e.body_txt @@> 'alpha'
    ORDER BY e.id
  ),
  heap_res AS (
    SELECT e.id
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_b r WHERE r.id = e.id AND r.g = 1)
      AND to_tsvector('simple', e.body_txt) @@ to_tsquery('simple', 'alpha')
    ORDER BY e.id
  )
SELECT
  (SELECT count(*) FROM (
    (SELECT * FROM lr_res EXCEPT ALL SELECT * FROM heap_res)
    UNION ALL
    (SELECT * FROM heap_res EXCEPT ALL SELECT * FROM lr_res)
  ) d) = 0 AS xtype_lr_parity,
  (SELECT count(*) FROM (
    (SELECT * FROM rl_res EXCEPT ALL SELECT * FROM heap_res)
    UNION ALL
    (SELECT * FROM heap_res EXCEPT ALL SELECT * FROM rl_res)
  ) d) = 0 AS xtype_rl_parity;

DROP TABLE rel_b;

-- Parity in both directions against INNER JOIN / heap
WITH
  in_res AS (
    SELECT e.id, round(sift.score(e.ctid)::numeric, 6) AS sc
    FROM ents e
    WHERE e.id IN (SELECT id FROM rel_a WHERE g = 1)
      AND e.body_txt @@> 'alpha'
    ORDER BY sift.score(e.ctid) DESC, e.id
    LIMIT 20
  ),
  exists_res AS (
    SELECT e.id, round(sift.score(e.ctid)::numeric, 6) AS sc
    FROM ents e
    WHERE EXISTS (SELECT 1 FROM rel_a r WHERE r.id = e.id AND r.g = 1)
      AND e.body_txt @@> 'alpha'
    ORDER BY sift.score(e.ctid) DESC, e.id
    LIMIT 20
  ),
  inner_res AS (
    SELECT e.id, round(sift.score(e.ctid)::numeric, 6) AS sc
    FROM ents e
    JOIN rel_a r ON r.id = e.id
    WHERE r.g = 1
      AND e.body_txt @@> 'alpha'
    ORDER BY sift.score(e.ctid) DESC, e.id
    LIMIT 20
  )
SELECT
  (SELECT count(*) FROM (
    (SELECT * FROM in_res EXCEPT ALL SELECT * FROM inner_res)
    UNION ALL
    (SELECT * FROM inner_res EXCEPT ALL SELECT * FROM in_res)
  ) d) = 0 AS in_inner_parity,
  (SELECT count(*) FROM (
    (SELECT * FROM exists_res EXCEPT ALL SELECT * FROM inner_res)
    UNION ALL
    (SELECT * FROM inner_res EXCEPT ALL SELECT * FROM exists_res)
  ) d) = 0 AS exists_inner_parity;

DROP FUNCTION plan_candidates(text);
DROP FUNCTION plan_join_tests(text);
DROP TABLE rel_a, ents;
DROP EXTENSION pg_sift;
