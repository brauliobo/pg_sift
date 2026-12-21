\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE fcd_facts (
  id int PRIMARY KEY,
  k1 int NOT NULL,
  d date NOT NULL,
  doc jsonb NOT NULL
);

INSERT INTO fcd_facts
SELECT g,
       ((g - 1) % 20) + 1,
       DATE '2025-01-01' + ((g - 1) % 365),
       CASE WHEN g % 10 = 0
            THEN jsonb_build_object('m1', NULL, 'm2', 7.0)
            ELSE jsonb_build_object('m1', 5.0 + ((g % 50)::float8 / 10.0), 'm2', 8.0)
       END
FROM generate_series(1, 25000) g;

CREATE INDEX fcd_col_idx ON fcd_facts USING sift_col (id, k1, d, doc)
  WITH (key_order = 'k1, d', paths = 'doc.* float8');

CREATE INDEX fcd_by_month ON fcd_facts
  USING sift_preagg (k1, date_trunc('month', d::timestamp))
  WITH (base = fcd_col_idx, unnest = 'doc.*',
        measures = 'avg(value), count(distinct id), count(distinct k1), per_fact',
        granularity = granule);

ANALYZE fcd_facts;

-- Both FILTER and CASE forms must answer from stored aggregates with 0 granules scanned
DO $$
DECLARE
  plan_flt text := '';
  plan_case text := '';
  rec record;
  flt_stored int;
  case_stored int;
  flt_scanned int;
  case_scanned int;
  diff_cnt int;
BEGIN
  -- Parity: FILTER (WHERE value IS NOT NULL) vs heap
  CREATE TEMP TABLE fcd_flt_sift AS
  SELECT date_trunc('month', d::timestamp)::date AS m,
         e.key,
         count(distinct fcd_facts.k1) FILTER (WHERE (e.value #>> '{}')::float8 IS NOT NULL) AS n_k1,
         round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v
  FROM fcd_facts
  CROSS JOIN LATERAL jsonb_each(fcd_facts.doc) AS e(key, value)
  WHERE k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND d BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY 1, 2;

  -- Parity: CASE WHEN value IS NOT NULL THEN k1 END vs heap
  CREATE TEMP TABLE fcd_case_sift AS
  SELECT date_trunc('month', d::timestamp)::date AS m,
         e.key,
         count(distinct CASE WHEN (e.value #>> '{}')::float8 IS NOT NULL THEN fcd_facts.k1 END) AS n_k1,
         round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v
  FROM fcd_facts
  CROSS JOIN LATERAL jsonb_each(fcd_facts.doc) AS e(key, value)
  WHERE k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND d BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY 1, 2;

  PERFORM set_config('sift.enable_agg', 'off', true);
  CREATE TEMP TABLE fcd_flt_pg AS
  SELECT date_trunc('month', d::timestamp)::date AS m,
         e.key,
         count(distinct fcd_facts.k1) FILTER (WHERE (e.value #>> '{}')::float8 IS NOT NULL) AS n_k1,
         round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v
  FROM fcd_facts
  CROSS JOIN LATERAL jsonb_each(fcd_facts.doc) AS e(key, value)
  WHERE k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
    AND d BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY 1, 2;
  PERFORM set_config('sift.enable_agg', 'on', true);

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM fcd_flt_sift EXCEPT ALL SELECT * FROM fcd_flt_pg)
    UNION ALL
    (SELECT * FROM fcd_flt_pg EXCEPT ALL SELECT * FROM fcd_flt_sift)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'FILTER parity mismatch: % rows', diff_cnt;
  END IF;

  SELECT count(*) INTO diff_cnt FROM (
    (SELECT * FROM fcd_case_sift EXCEPT ALL SELECT * FROM fcd_flt_pg)
    UNION ALL
    (SELECT * FROM fcd_flt_pg EXCEPT ALL SELECT * FROM fcd_case_sift)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'CASE parity mismatch: % rows', diff_cnt;
  END IF;

  FOR rec IN EXECUTE $q$
    EXPLAIN (ANALYZE, BUFFERS, COSTS OFF)
    SELECT date_trunc('month', d::timestamp)::date AS m,
           e.key,
           count(distinct fcd_facts.k1) FILTER (WHERE (e.value #>> '{}')::float8 IS NOT NULL) AS n_k1,
           avg((e.value #>> '{}')::float8) AS avg_v
    FROM fcd_facts
    CROSS JOIN LATERAL jsonb_each(fcd_facts.doc) AS e(key, value)
    WHERE k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
      AND d BETWEEN '2025-01-01' AND '2025-12-31'
    GROUP BY 1, 2
  $q$ LOOP
    plan_flt := plan_flt || rec."QUERY PLAN" || E'\n';
  END LOOP;

  FOR rec IN EXECUTE $q$
    EXPLAIN (ANALYZE, BUFFERS, COSTS OFF)
    SELECT date_trunc('month', d::timestamp)::date AS m,
           e.key,
           count(distinct CASE WHEN (e.value #>> '{}')::float8 IS NOT NULL THEN fcd_facts.k1 END) AS n_k1,
           avg((e.value #>> '{}')::float8) AS avg_v
    FROM fcd_facts
    CROSS JOIN LATERAL jsonb_each(fcd_facts.doc) AS e(key, value)
    WHERE k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
      AND d BETWEEN '2025-01-01' AND '2025-12-31'
    GROUP BY 1, 2
  $q$ LOOP
    plan_case := plan_case || rec."QUERY PLAN" || E'\n';
  END LOOP;

  flt_stored := COALESCE((regexp_match(plan_flt, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
  case_stored := COALESCE((regexp_match(plan_case, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
  flt_scanned := COALESCE((regexp_match(plan_flt, 'Granules: ([0-9]+) scanned'))[1]::int, 0);
  case_scanned := COALESCE((regexp_match(plan_case, 'Granules: ([0-9]+) scanned'))[1]::int, 0);

  IF position('Derived Index: fcd_by_month' IN plan_flt) = 0 OR flt_stored <= 0 OR flt_scanned <> 0 THEN
    RAISE EXCEPTION 'FILTER refused preagg: stored=%, scanned=%\n%', flt_stored, flt_scanned, plan_flt;
  END IF;
  IF position('Derived Index: fcd_by_month' IN plan_case) = 0 OR case_stored <= 0 OR case_scanned <> 0 THEN
    RAISE EXCEPTION 'CASE refused preagg: stored=%, scanned=%\n%', case_stored, case_scanned, plan_case;
  END IF;
END $$;

DROP TABLE fcd_facts CASCADE;
