-- An internal sift_scope journal index (*_sift_journal) must never be offered
-- or chosen as a Sift Aggregate source (driving or lookup).
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE jns_facts (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  k2 int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL,
  doc_arr jsonb NOT NULL
);

CREATE TABLE jns_rel_a (
  g int NOT NULL,
  k1 int NOT NULL
);

CREATE TABLE jns_dim_b (
  id int PRIMARY KEY,
  mode text NOT NULL
);

INSERT INTO jns_dim_b VALUES (1, 'all'), (2, 'wc'), (3, 'none');

INSERT INTO jns_facts
SELECT g,
       ((g - 1) % 20) + 1,
       ((g - 1) % 3) + 1,
       DATE '2025-01-01' + ((g - 1) % 365),
       jsonb_build_object('m1', 5.0 + ((g % 50)::float8 / 10.0)),
       CASE WHEN g % 5 = 0 THEN '[]'::jsonb ELSE '[{"t":"a"}]'::jsonb END
FROM generate_series(1, 3000) g;

INSERT INTO jns_rel_a SELECT 1, k FROM generate_series(1, 10) k;
CREATE UNIQUE INDEX jns_rel_a_pairs ON jns_rel_a (k1, g);

CREATE INDEX jns_col_idx ON jns_facts USING sift_col (id, k1, k2, d, doc, doc_arr)
  WITH (key_order = 'k1, d', paths = 'doc.* float8, doc_arr[]{t text}');

-- Creating jns_scope_a creates the internal change-tracking journal
-- jns_rel_a_k1_g_sift_journal on jns_rel_a.
CREATE INDEX jns_scope_a ON jns_facts USING sift_scope (k1, d)
  WITH (base = jns_col_idx, pairs = 'jns_rel_a(k1, g) using jns_rel_a_pairs',
        dims = 'k2', measures = 'doc.*: [6.0, 8.0]');

ANALYZE jns_facts;
ANALYZE jns_rel_a;
ANALYZE jns_dim_b;

DO $$
DECLARE
  plan_txt text := '';
  rec record;
  diff_cnt int;
BEGIN
  CREATE TEMP TABLE jns_sift_res AS
  SELECT CASE WHEN (f.doc->>'m1')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
         count(f.id) AS total,
         count(f.id) FILTER (
           WHERE dim_b.mode <> 'none'
             AND (dim_b.mode = 'all' OR NOT (dim_b.mode = 'wc' AND jsonb_array_length(f.doc_arr) = 0))
         ) AS resp
  FROM jns_facts f
  JOIN jns_dim_b dim_b ON dim_b.id = f.k2
  WHERE f.k1 IN (SELECT k1 FROM jns_rel_a WHERE g = 1)
    AND f.d BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY 1;

  PERFORM set_config('sift.enable_agg', 'off', true);
  CREATE TEMP TABLE jns_pg_res AS
  SELECT CASE WHEN (f.doc->>'m1')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
         count(f.id) AS total,
         count(f.id) FILTER (
           WHERE dim_b.mode <> 'none'
             AND (dim_b.mode = 'all' OR NOT (dim_b.mode = 'wc' AND jsonb_array_length(f.doc_arr) = 0))
         ) AS resp
  FROM jns_facts f
  JOIN jns_dim_b dim_b ON dim_b.id = f.k2
  WHERE f.k1 IN (SELECT k1 FROM jns_rel_a WHERE g = 1)
    AND f.d BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY 1;
  PERFORM set_config('sift.enable_agg', 'on', true);

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM jns_sift_res EXCEPT ALL SELECT * FROM jns_pg_res)
    UNION ALL
    (SELECT * FROM jns_pg_res EXCEPT ALL SELECT * FROM jns_sift_res)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: % differing rows', diff_cnt;
  END IF;

  FOR rec IN EXECUTE $q$
    EXPLAIN (COSTS OFF)
    SELECT CASE WHEN (f.doc->>'m1')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
           count(f.id) AS total,
           count(f.id) FILTER (
             WHERE dim_b.mode <> 'none'
               AND (dim_b.mode = 'all' OR NOT (dim_b.mode = 'wc' AND jsonb_array_length(f.doc_arr) = 0))
           ) AS resp
    FROM jns_facts f
    JOIN jns_dim_b dim_b ON dim_b.id = f.k2
    WHERE f.k1 IN (SELECT k1 FROM jns_rel_a WHERE g = 1)
      AND f.d BETWEEN '2025-01-01' AND '2025-12-31'
    GROUP BY 1
  $q$ LOOP
    plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
  END LOOP;

  IF position('_sift_journal' IN plan_txt) > 0 THEN
    RAISE EXCEPTION 'internal sift_scope journal index appeared in plan:%', E'\n' || plan_txt;
  END IF;
END $$;

DROP TABLE jns_sift_res;
DROP TABLE jns_pg_res;
DROP TABLE jns_facts CASCADE;
DROP TABLE jns_rel_a CASCADE;
DROP TABLE jns_dim_b CASCADE;
