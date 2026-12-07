-- Top-N entity subquery filter (IN / INNER JOIN) with periods + LATERAL jsonb_each:
-- Both the inner top-N subquery and the outer aggregation must run as Custom Scan (Sift Aggregate)
-- with zero PG heap/bitmap scans on facts, exact PG-vs-Sift parity, truthful sift.explain_why()
-- when an outer query genuinely refuses while an inner subquery uses Sift, and exact error parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
BEGIN;
CREATE SCHEMA r8_topn_subq;
SET LOCAL search_path = r8_topn_subq, public;
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL jit = off;
SET LOCAL client_min_messages = warning;

CREATE TABLE entities (
  id int PRIMARY KEY,
  name text NOT NULL
);
CREATE TABLE entity_clusters (
  cluster_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (cluster_id, entity_id)
);
CREATE TABLE facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  val float8 NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO entities SELECT g, 'e' || g FROM generate_series(1, 2000) g;
INSERT INTO entity_clusters SELECT 1, g FROM generate_series(1, 2000) g;
INSERT INTO facts
SELECT g,
       ((g - 1) % 2000) + 1,
       DATE '2024-01-01' + ((g * 7) % 730),
       ((g % 100) + 1)::float8 / 10.0,
       CASE WHEN g % 50 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00+00' ELSE NULL END,
       jsonb_build_object(
         'a', ((g % 10) + 1)::float8,
         'b', (((g * 3) % 10) + 1)::float8
       )
FROM generate_series(1, 20000) g;

CREATE INDEX facts_ent_dt_idx ON facts (entity_id, event_date);
CREATE INDEX facts_sift_idx ON facts USING sift_col (id, entity_id, event_date, val, deleted_at, doc)
  WITH (paths = 'doc.* float8');
ANALYZE entities, entity_clusters, facts;

-- Tables for safety negative tests (float8 avg overflow & NestLoop streaming SQLSTATE parity)
CREATE TABLE facts_empty (id bigint, entity_id int, val float8);
CREATE INDEX facts_empty_sift_idx ON facts_empty USING sift_col (id, entity_id, val);
CREATE TABLE dim_boom (entity_id int, val float8);
INSERT INTO dim_boom VALUES (1, 1e308), (1, 1e308);
CREATE TABLE facts_cast (id bigint, entity_id int, tag int, s text, pad text DEFAULT repeat('x', 200));
INSERT INTO facts_cast (id, entity_id, tag, s) VALUES (1, 1, 1, 'bad');
INSERT INTO facts_cast (id, entity_id, tag, s) SELECT g, 2 + (g % 1999), g % 5, '1' FROM generate_series(2, 20000) g;
CREATE INDEX facts_cast_ent_idx ON facts_cast USING hash (entity_id);
CREATE INDEX facts_cast_sift_idx ON facts_cast USING sift_col (id, entity_id, tag, s);
CREATE TABLE dim_div0 (entity_id int, denom int);
INSERT INTO dim_div0 VALUES (1, 1), (2, 0);
ANALYZE facts_empty, dim_boom, facts_cast, dim_div0;

CREATE FUNCTION run_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; p text := '';
BEGIN
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP p := p || l || E'\n'; END LOOP;
  RETURN p;
END $$;

CREATE FUNCTION run_outcome(q text, enable_sift bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
  PERFORM set_config('sift.enable_agg', enable_sift::text, true);
  EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text)::text, ''[]'') FROM (%s) t', q) INTO r;
  RETURN 'OK:' || r;
EXCEPTION WHEN OTHERS THEN
  RETURN 'ERR:' || SQLSTATE;
END $$;

CREATE FUNCTION check_target(lbl text, q text)
RETURNS TABLE(
  label text,
  outer_sift bool,
  inner_sift bool,
  no_pg_fact_scan bool,
  parity_ok bool,
  why_used bool,
  why_slug text
)
LANGUAGE plpgsql AS $$
DECLARE
  p text;
  first_line text;
  rest text;
  w record;
BEGIN
  p := run_plan(q);
  first_line := split_part(p, E'\n', 1);
  rest := substr(p, length(first_line) + 2);
  SELECT a.used, a.slug INTO w FROM sift.explain_why(q) a WHERE a.arm = 'single' LIMIT 1;
  RETURN QUERY SELECT
    lbl,
    first_line LIKE 'Custom Scan (Sift Aggregate)%',
    rest LIKE '%Custom Scan (Sift Aggregate)%',
    NOT (p ~ '(Seq Scan|Bitmap Heap Scan|Bitmap Index Scan|Index Scan|Index Only Scan) on facts\M'),
    run_outcome(q, false) = run_outcome(q, true),
    w.used,
    w.slug;
END $$;

-- GROUP A: Top-N entity subquery filter target cases
-- Target after fix: outer_sift=t, inner_sift=t, no_pg_fact_scan=t, parity_ok=t, why_used=t, why_slug=NULL
SELECT * FROM check_target('Q1_topn_avg_val', $q$
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01','2025-12-31','[]')),
         ('prev', daterange('2024-01-01','2024-12-31','[]'))
),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id
  ORDER BY avg(f.val) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$)
UNION ALL
SELECT * FROM check_target('Q2_topn_jsonb_avg_hashagg', $q$
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01','2025-12-31','[]')),
         ('prev', daterange('2024-01-01','2024-12-31','[]'))
),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  JOIN entities e ON e.id = f.entity_id
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id, e.name
  ORDER BY avg((f.doc->>'a')::float8) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$)
UNION ALL
SELECT * FROM check_target('Q3_topn_sum_val', $q$
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01','2025-12-31','[]')),
         ('prev', daterange('2024-01-01','2024-12-31','[]'))
),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id
  ORDER BY sum(f.val) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$)
UNION ALL
SELECT * FROM check_target('Q4_topn_star_inner_join', $q$
WITH top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id
  ORDER BY avg(f.val) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT f.entity_id, count(DISTINCT f.id), round(avg(f.val)::numeric, 6)
FROM facts f
JOIN top_entities te ON te.entity_id = f.entity_id
WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
GROUP BY 1
$q$)
UNION ALL
SELECT * FROM check_target('Q5_topn_bounded_date_trunc', $q$
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01','2025-12-31','[]')),
         ('prev', daterange('2024-01-01','2024-12-31','[]'))
),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id, date_trunc('month', f.event_date::timestamp)
  ORDER BY count(DISTINCT f.id) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$)
UNION ALL
SELECT * FROM check_target('Q6_topn_baseline_count_distinct', $q$
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01','2025-12-31','[]')),
         ('prev', daterange('2024-01-01','2024-12-31','[]'))
),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id
  ORDER BY count(DISTINCT f.id) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$);

-- GROUP B: sift.explain_why() truthfulness on genuine PARTIAL_SIFT vs plain wrapper / CTE+join
-- Target after fix:
--   W1: outer_sift=f, inner_sift=t, why_used=f, why_slug IS NOT NULL (outer refusal NOT masked by inner!)
--   W2: why_used=t, why_slug IS NULL (plain wrapper with no outer agg stays used=t)
--   W3/W4: why_used=t, why_slug IS NULL (CTE agg joined at top level does not crash or misclassify)
SELECT label, outer_sift, inner_sift, no_pg_fact_scan, parity_ok, why_used,
       why_slug IS NOT NULL AS has_why_slug
FROM check_target('W1_outer_refused_inner_used', $q$
WITH periods(p, rng) AS (VALUES ('cur', daterange('2025-01-01','2025-12-31','[]'))),
top_entities AS (
  SELECT f.entity_id
  FROM facts f
  JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1
  WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
  GROUP BY f.entity_id
  ORDER BY count(DISTINCT f.id) DESC, f.entity_id ASC
  LIMIT 5
)
SELECT periods.p, r.key, round(avg((r.value #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
WHERE f.deleted_at IS NULL AND (f.doc->>'a')::float8 > 0 AND f.entity_id IN (SELECT entity_id FROM top_entities)
GROUP BY 1, 2
$q$)
UNION ALL
(SELECT 'W2_wrapper_subquery_used', false, true, true,
        run_outcome($q$SELECT * FROM (SELECT entity_id, count(*) FROM facts WHERE deleted_at IS NULL GROUP BY 1 OFFSET 0) sub$q$, false) =
        run_outcome($q$SELECT * FROM (SELECT entity_id, count(*) FROM facts WHERE deleted_at IS NULL GROUP BY 1 OFFSET 0) sub$q$, true),
        w.used, w.slug IS NOT NULL
 FROM sift.explain_why($q$SELECT * FROM (SELECT entity_id, count(*) FROM facts WHERE deleted_at IS NULL GROUP BY 1 OFFSET 0) sub$q$) w
 WHERE w.arm = 'single' LIMIT 1)
UNION ALL
(SELECT 'W3_cte_agg_top_join_used', false,
        run_plan($q$WITH agg_cte AS (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.cnt DESC, a.entity_id ASC LIMIT 10$q$) LIKE '%Custom Scan (Sift Aggregate)%',
        true,
        run_outcome($q$WITH agg_cte AS (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.cnt DESC, a.entity_id ASC LIMIT 10$q$, false) =
        run_outcome($q$WITH agg_cte AS (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.cnt DESC, a.entity_id ASC LIMIT 10$q$, true),
        w.used, w.slug IS NOT NULL
 FROM sift.explain_why($q$WITH agg_cte AS (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.cnt DESC, a.entity_id ASC LIMIT 10$q$) w
 WHERE w.arm = 'single' LIMIT 1)
UNION ALL
(SELECT 'W4_cte_agg_mat_top_join_used', false,
        run_plan($q$WITH agg_cte AS MATERIALIZED (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.entity_id LIMIT 10$q$) LIKE '%Custom Scan (Sift Aggregate)%',
        true,
        run_outcome($q$WITH agg_cte AS MATERIALIZED (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.entity_id LIMIT 10$q$, false) =
        run_outcome($q$WITH agg_cte AS MATERIALIZED (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.entity_id LIMIT 10$q$, true),
        w.used, w.slug IS NOT NULL
 FROM sift.explain_why($q$WITH agg_cte AS MATERIALIZED (SELECT entity_id, count(*) AS cnt FROM facts WHERE deleted_at IS NULL GROUP BY entity_id) SELECT a.entity_id, a.cnt, e.name FROM agg_cte a JOIN entities e ON e.id = a.entity_id ORDER BY a.entity_id LIMIT 10$q$) w
 WHERE w.arm = 'single' LIMIT 1)
UNION ALL
(SELECT 'W5_distinct_groupby_used', false,
        run_plan($q$SELECT DISTINCT entity_id, count(*) FROM facts GROUP BY entity_id$q$) LIKE '%Custom Scan (Sift Aggregate)%',
        NOT (run_plan($q$SELECT DISTINCT entity_id, count(*) FROM facts GROUP BY entity_id$q$) ~ '(Seq Scan|Bitmap Heap Scan|Bitmap Index Scan|Index Scan|Index Only Scan) on facts\M'),
        run_outcome($q$SELECT DISTINCT entity_id, count(*) FROM facts GROUP BY entity_id$q$, false) =
        run_outcome($q$SELECT DISTINCT entity_id, count(*) FROM facts GROUP BY entity_id$q$, true),
        w.used, w.slug IS NOT NULL
 FROM sift.explain_why($q$SELECT DISTINCT entity_id, count(*) FROM facts GROUP BY entity_id$q$) w
 WHERE w.arm = 'single' LIMIT 1);

-- GROUP C: Safety negative tests (error parity when facts returns 0 rows or NestLoop streams outer)
-- S1: Hash Join(outer=facts_empty, inner=dim_boom) short-circuits in PG -> both PG & Sift return OK:[]
-- S2: Nested Loop(outer=dim_boom, inner=Bitmap Heap Scan on facts) runs dim_boom first -> both raise ERR:22003
-- S3: Nested Loop(outer=dim_div0, inner=facts_cast) streams row 1 -> sum(f.s::int) raises ERR:22P02 before dim row 2 raises 22012
SELECT label, pg_res, sift_res, pg_res = sift_res AS parity_ok
FROM (
  SELECT 'S1_hashjoin_empty_facts_no_spurious_overflow' AS label,
         run_outcome($q$
           SELECT f.entity_id, count(*)
           FROM facts_empty f
           WHERE f.entity_id IN (SELECT b.entity_id FROM dim_boom b GROUP BY b.entity_id ORDER BY avg(b.val) DESC LIMIT 5)
           GROUP BY 1
         $q$, false) AS pg_res,
         run_outcome($q$
           SELECT f.entity_id, count(*)
           FROM facts_empty f
           WHERE f.entity_id IN (SELECT b.entity_id FROM dim_boom b GROUP BY b.entity_id ORDER BY avg(b.val) DESC LIMIT 5)
           GROUP BY 1
         $q$, true) AS sift_res
  UNION ALL
  SELECT 'S2_nestloop_outer_boom_same_error' AS label,
         run_outcome($q$
           SELECT f.entity_id, count(*)
           FROM facts f
           WHERE f.event_date = DATE '1999-01-01'
             AND f.entity_id IN (SELECT b.entity_id FROM dim_boom b GROUP BY b.entity_id ORDER BY avg(b.val) DESC LIMIT 5)
           GROUP BY 1
         $q$, false) AS pg_res,
         run_outcome($q$
           SELECT f.entity_id, count(*)
           FROM facts f
           WHERE f.event_date = DATE '1999-01-01'
             AND f.entity_id IN (SELECT b.entity_id FROM dim_boom b GROUP BY b.entity_id ORDER BY avg(b.val) DESC LIMIT 5)
           GROUP BY 1
         $q$, true) AS sift_res
  UNION ALL
  SELECT 'S3_nestloop_agg_plain_22p02_before_22012' AS label,
         run_outcome($q$
           SELECT sum(f.s::int)
           FROM facts_cast f
           JOIN dim_div0 d ON d.entity_id = f.entity_id
           WHERE 1 / d.denom > 0
         $q$, false) AS pg_res,
         run_outcome($q$
           SELECT sum(f.s::int)
           FROM facts_cast f
           JOIN dim_div0 d ON d.entity_id = f.entity_id
           WHERE 1 / d.denom > 0
         $q$, true) AS sift_res
  UNION ALL
  SELECT 'S4_nestloop_sort_where_22p02_before_22012' AS label,
         run_outcome($q$
           SELECT f.tag, count(*)
           FROM facts_cast f
           JOIN dim_div0 d ON d.entity_id = f.entity_id
           WHERE 1 / d.denom > 0 AND f.s::int >= 0
           GROUP BY 1
         $q$, false) AS pg_res,
         run_outcome($q$
           SELECT f.tag, count(*)
           FROM facts_cast f
           JOIN dim_div0 d ON d.entity_id = f.entity_id
           WHERE 1 / d.denom > 0 AND f.s::int >= 0
           GROUP BY 1
         $q$, true) AS sift_res
) s;

ROLLBACK;
