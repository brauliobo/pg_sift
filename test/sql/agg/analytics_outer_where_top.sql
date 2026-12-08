\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET cpu_tuple_cost = 0.1;

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE t_lmap (etype text, cat text, sub text, mapped_cat text, mapped_sub text, PRIMARY KEY (etype, cat, sub));
CREATE TABLE t_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb, metrics jsonb);
INSERT INTO t_entities SELECT e, 'a' FROM generate_series(1, 6) e;
INSERT INTO t_lmap VALUES ('a', 'x', 'a', 'k', 'a'), ('a', 'y', 'b', 'k', 'b'), ('a', 'z', 'c', 'j', 'c');
INSERT INTO t_facts
SELECT g, 1 + (g - 1) / 128, DATE '2025-01-01' + 181 * (g % 2),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'score', 6 + g % 2),
         jsonb_build_object('cat', 'y', 'sub', 'b', 'score', 8 + g % 2),
         jsonb_build_object('cat', 'z', 'sub', 'c', 'score', 4 + g % 2))),
       jsonb_build_object('k', 2 + g % 2, 'm', 4)
FROM generate_series(1, 768) g;
VACUUM (FREEZE, ANALYZE) t_entities, t_lmap, t_facts;
CREATE INDEX ON t_facts USING sift_col (id, entity_id, event_date, doc, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}, metrics.* float8');

CREATE FUNCTION pg_temp.rollup(qual text, use_top boolean) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods(period) AS (VALUES ('first'), ('second')),
%1$s
base_facts AS (
  SELECT f.id, f.entity_id, 'first'::text AS period, e.etype, f.doc, f.metrics
  FROM t_facts f
  JOIN t_entities e ON e.entity_id = f.entity_id
  %2$s
  WHERE f.event_date BETWEEN '2025-01-01' AND '2025-06-30'
  UNION ALL
  SELECT f.id, f.entity_id, 'second'::text AS period, e.etype, f.doc, f.metrics
  FROM t_facts f
  JOIN t_entities e ON e.entity_id = f.entity_id
  %2$s
  WHERE f.event_date BETWEEN '2025-07-01' AND '2025-12-31'
),
mapped_items AS MATERIALIZED (
  SELECT f.id, f.entity_id, f.period, mi.cat, mi.sub, mi.score
  FROM base_facts f
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub, it.score
    FROM LATERAL (
      SELECT cat, sub, score FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, score float8)
      WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub FROM t_lmap
      WHERE mapped_cat IS NOT NULL AND etype = f.etype AND cat = it.cat AND sub = it.sub
        AND NOT jsonb_exists(f.doc, 'mapped')
      LIMIT 1
    ) m ON true
  ) mi ON true
),
arms AS (
  SELECT id, entity_id, period, cat, sub, avg(score) AS score
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY id, entity_id, period, cat, sub
  UNION ALL
  SELECT id, entity_id, period, cat, NULL::text, avg(score)
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY id, entity_id, period, cat
  UNION ALL
  SELECT id, entity_id, period, NULL::text, NULL::text, avg(score)
  FROM mapped_items GROUP BY id, entity_id, period
),
parsed_metrics AS (
  SELECT f.period, m.k, m.v::float8 AS val
  FROM base_facts f JOIN LATERAL jsonb_each_text(f.metrics) m(k, v) ON true
),
items AS (
  SELECT coalesce(a.cat, 'all') AS cat, a.sub, p.period, avg(a.score) AS score, count(DISTINCT a.id) AS cnt
  FROM periods p LEFT JOIN arms a ON p.period = a.period
  GROUP BY a.cat, a.sub, p.period
),
metrics AS (
  SELECT p.period, m.k, m.val
  FROM periods p LEFT JOIN (
    SELECT period, k, avg(val) AS val FROM parsed_metrics GROUP BY period, k
  ) m ON p.period = m.period
),
combined AS (
  SELECT coalesce(a.cat, coalesce(m.k, 'all')) AS cat, a.sub, coalesce(a.period, m.period) AS period,
         a.cnt, coalesce(m.val, a.score) AS val, a.score
  FROM items a FULL JOIN metrics m ON a.period = m.period AND a.cat = coalesce(m.k, 'all')
),
windowed AS (
  SELECT *, lag(val) OVER (PARTITION BY cat, sub ORDER BY period) AS prev FROM combined
)
SELECT * FROM windowed %3$s ORDER BY cat, sub, period
$query$,
CASE WHEN use_top THEN $top$
top_entities AS MATERIALIZED (
  SELECT entity_id FROM (
    SELECT entity_id, row_number() OVER (ORDER BY n DESC, entity_id) AS rn
    FROM (
      SELECT entity_id, count(id) AS n
      FROM t_facts
      WHERE event_date BETWEEN '2025-01-01' AND '2025-12-31'
      GROUP BY entity_id
    ) grouped
  ) ranked ORDER BY rn LIMIT 5
),
$top$ ELSE '' END,
CASE WHEN use_top THEN 'JOIN top_entities t ON t.entity_id = f.entity_id' ELSE '' END,
CASE WHEN qual IS NOT NULL THEN 'WHERE ' || qual ELSE '' END);
$body$;

CREATE FUNCTION pg_temp.check_rollup(q text, use_top bool) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  IF NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Actual Loops" > 0)')
    OR NOT jsonb_path_exists(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" &&
                                   @."Expanded Value Source" == "metrics.*.value" && @."Actual Loops" > 0)')
    OR jsonb_path_exists(plan, '$.** ? (@."CTE Name" == "base_facts" || @."CTE Name" == "mapped_items")')
    OR (use_top AND NOT jsonb_path_exists(plan, '$.** ? (@."Subplan Name" == "CTE top_entities" && @."Actual Loops" == 1)'))
  THEN
    RAISE EXCEPTION 'unexpected rollup plan: %', plan;
  END IF;
  EXECUTE 'CREATE TEMP TABLE t_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE t_off ON COMMIT DROP AS ' || q;
  RETURN EXISTS (TABLE t_off) AND NOT EXISTS (
    (TABLE t_on EXCEPT ALL TABLE t_off) UNION ALL (TABLE t_off EXCEPT ALL TABLE t_on)
  );
END $$;

SELECT pg_temp.check_rollup(pg_temp.rollup(NULL, false), false) AS baseline;
SELECT pg_temp.check_rollup(pg_temp.rollup('cnt BETWEEN 5 AND 50000', false), false) AS count_filter;
SELECT pg_temp.check_rollup(pg_temp.rollup('cnt BETWEEN 5 AND 50000 AND val::float8 >= 6', false), false) AS value_filter;
SELECT pg_temp.check_rollup(pg_temp.rollup('((val - prev) / nullif(prev, 0))::float8 >= 0', false), false) AS trend_filter;
SELECT pg_temp.check_rollup(pg_temp.rollup('coalesce(score, 0)::float8 >= 6', false), false) AS score_filter;
SELECT pg_temp.check_rollup(pg_temp.rollup(NULL, true), true) AS top_filter;

CREATE FUNCTION pg_temp.rollup_sqlstate(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN data_exception THEN
  RETURN SQLSTATE;
END $$;

DO $$
DECLARE
  q text;
  plain text;
  actual text;
BEGIN
  FOR mask IN 1..3 LOOP
    UPDATE t_facts SET
      doc = CASE WHEN mask & 1 <> 0 THEN '{"items":{}}'::jsonb ELSE NULL END,
      metrics = CASE WHEN mask & 2 <> 0 THEN '{"k":"invalid"}'::jsonb ELSE '{"k":2}' END
    WHERE id = 1;
    FOREACH q IN ARRAY ARRAY[
      pg_temp.rollup('cnt BETWEEN 5 AND 50000 AND val::float8 >= 6', false),
      pg_temp.rollup('((val - prev) / nullif(prev, 0))::float8 >= 0', false),
      pg_temp.rollup('coalesce(score, 0)::float8 >= 6', false),
      pg_temp.rollup(NULL, true)
    ] LOOP
      plain := pg_temp.rollup_sqlstate(q, false);
      actual := pg_temp.rollup_sqlstate(q, true);
      IF plain <> actual OR plain NOT IN ('22023', '22P02') OR
         (mask = 1 AND plain <> '22023') OR (mask = 2 AND plain <> '22P02') THEN
        RAISE EXCEPTION 'rollup SQLSTATE with mask %: PostgreSQL %, Sift %', mask, plain, actual;
      END IF;
    END LOOP;
  END LOOP;
  q := pg_temp.rollup('cnt BETWEEN 50000 AND 60000', false);
  plain := pg_temp.rollup_sqlstate(q, false);
  IF plain NOT IN ('22023', '22P02') OR pg_temp.rollup_sqlstate(q, true) <> plain THEN
    RAISE EXCEPTION 'post-filter changed the branch SQLSTATE';
  END IF;
  q := pg_temp.rollup('false', false);
  IF pg_temp.rollup_sqlstate(q, false) <> '00000' OR pg_temp.rollup_sqlstate(q, true) <> '00000' THEN
    RAISE EXCEPTION 'constant-false filter evaluated a branch';
  END IF;
  UPDATE t_facts SET doc = NULL, metrics = '{"k":2.5}' WHERE id = 1;
  UPDATE t_facts SET doc = '{"items":{}}', metrics = '{"k":"invalid"}' WHERE id = 768;
  q := replace(pg_temp.rollup(NULL, true), 'count(id) AS n',
               $expr$count(id) AS n, avg((metrics->>'k')::int) AS score$expr$);
  IF pg_temp.rollup_sqlstate(q, false) <> '00000' OR pg_temp.rollup_sqlstate(q, true) <> '00000' THEN
    RAISE EXCEPTION 'top filter evaluated an excluded row or an unused ranking column';
  END IF;
END $$;

DROP TABLE t_facts, t_lmap, t_entities;
DROP EXTENSION pg_sift_test;
