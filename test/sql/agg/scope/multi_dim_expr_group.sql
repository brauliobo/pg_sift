\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE mdeg_facts (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  d date NOT NULL,
  t1 text,
  t2 text,
  t3 text,
  extra text,
  val float8 NOT NULL
);

CREATE TABLE mdeg_rel (
  g int NOT NULL,
  k1 int NOT NULL
);

INSERT INTO mdeg_facts
SELECT g,
       ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 365),
       CASE WHEN g % 17 = 0 THEN NULL ELSE 'a' || ((g % 4) + 1) END,
       CASE WHEN g % 23 = 0 THEN NULL ELSE 'b' || ((g % 3) + 1) END,
       'c' || ((g % 2) + 1),
       'x' || (g % 5),
       5.0 + ((g % 50)::float8 / 10.0)
FROM generate_series(1, 30000) g;

INSERT INTO mdeg_rel SELECT 1, k FROM generate_series(1, 10) k;
CREATE UNIQUE INDEX mdeg_rel_pairs ON mdeg_rel (k1, g);

CREATE INDEX mdeg_col_idx ON mdeg_facts USING sift_col (id, k1, d, t1, t2, t3, extra, val)
  WITH (key_order = 'k1, d');

CREATE INDEX mdeg_scope_idx ON mdeg_facts USING sift_scope (k1, d)
  WITH (base = mdeg_col_idx, pairs = 'mdeg_rel(k1, g) using mdeg_rel_pairs',
        dims = 't1, t2, t3', measures = 'val: [6.0, 8.0]');

ANALYZE mdeg_facts;
ANALYZE mdeg_rel;

CREATE OR REPLACE FUNCTION pg_temp.check_mdeg_case(
  label text,
  expr_sql text,
  expect_summary boolean
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text;
  plan text := '';
  rec record;
  summaries int;
  diff_cnt int;
  has_summary boolean;
BEGIN
  q := format(
    $f$SELECT %s AS grp, count(*) AS n, round(avg(val)::numeric, 6) AS avg_v
       FROM mdeg_facts
       WHERE k1 IN (SELECT k1 FROM mdeg_rel WHERE g = 1)
         AND d BETWEEN '2025-01-01' AND '2025-12-31'
       GROUP BY 1$f$,
    expr_sql
  );

  FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
    plan := plan || rec."QUERY PLAN" || E'\n';
  END LOOP;

  summaries := COALESCE((regexp_match(plan, 'Stored Summaries Read: ([0-9]+)'))[1]::int, 0);
  has_summary := position('Sift Scope Summary' IN plan) > 0 AND summaries > 0;

  IF has_summary <> expect_summary THEN
    RAISE EXCEPTION '%: expected summary=%, got summary=% (summaries=%). Plan:\n%',
      label, expect_summary, has_summary, summaries, plan;
  END IF;

  IF expect_summary THEN
    DROP TABLE IF EXISTS _mdeg_sift;
    DROP TABLE IF EXISTS _mdeg_pg;
    EXECUTE 'CREATE TEMP TABLE _mdeg_sift AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _mdeg_pg AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
      (SELECT * FROM _mdeg_sift EXCEPT ALL SELECT * FROM _mdeg_pg)
      UNION ALL
      (SELECT * FROM _mdeg_pg EXCEPT ALL SELECT * FROM _mdeg_sift)
    ) d;
    IF diff_cnt <> 0 THEN
      RAISE EXCEPTION '%: parity mismatch (% differing rows)', label, diff_cnt;
    END IF;
  END IF;
END $$;

-- 1 dim derived expression
SELECT pg_temp.check_mdeg_case(
  'dim1_obj',
  $$jsonb_build_object('t1', t1)$$,
  true
);

-- 2 dims derived expression
SELECT pg_temp.check_mdeg_case(
  'dim2_arr',
  $$jsonb_build_array(jsonb_build_object('t1', t1), jsonb_build_object('t2', t2))$$,
  true
);

-- 3 dims derived expression: default scope rollup only covers 2-dim tuples,
-- so it refuses Sift Scope Summary just like direct GROUP BY t1, t2, t3.
SELECT pg_temp.check_mdeg_case(
  'dim3_arr',
  $$jsonb_build_array(jsonb_build_object('t1', t1), jsonb_build_object('t2', t2), jsonb_build_object('t3', t3))$$,
  false
);

-- non-dim column mixed with scope dims must refuse scope summary
SELECT pg_temp.check_mdeg_case(
  'nondim_refuse',
  $$jsonb_build_array(jsonb_build_object('t1', t1), jsonb_build_object('extra', extra))$$,
  false
);

-- volatile expression over scope dims must refuse scope summary
SELECT pg_temp.check_mdeg_case(
  'volatile_refuse',
  $$jsonb_build_array(jsonb_build_object('t1', t1), jsonb_build_object('r', random()))$$,
  false
);

DROP TABLE mdeg_rel CASCADE;
DROP TABLE mdeg_facts CASCADE;
