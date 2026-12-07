\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET timezone = 'UTC';
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE top_dims (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE top_map (id int PRIMARY KEY, kind text, cat text, sub text, mapped_cat text, mapped_sub text);
CREATE TABLE top_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb, metrics jsonb);
CREATE INDEX ON top_dims USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX ON top_map USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX ON top_map (kind, cat, sub);

INSERT INTO top_dims SELECT e, 'a' FROM generate_series(1, 6) e;
INSERT INTO top_map VALUES (1, 'a', 'x', 'a', 'combined', 'first'), (2, 'a', 'y', 'b', 'combined', 'second');
INSERT INTO top_facts
SELECT g, 1 + (g - 1) / 128,
       DATE '2025-01-01' + 181 * (g % 2),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'score', 6 + 2 * ((g - 1) / 128)),
         jsonb_build_object('cat', 'y', 'sub', 'b', 'score', 8 + 2 * ((g - 1) / 128)))),
       jsonb_build_object('overall', g % 4)
FROM generate_series(1, 768) g;
VACUUM (FREEZE, ANALYZE) top_dims, top_map, top_facts;

SELECT CASE WHEN current_setting('sift.test_create_format1') = 'off' THEN
  $lookup$, list_lookup = 'doc.items: entity_id -> top_dims(id, kind) | top_map(kind, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where mapped_cat IS NOT NULL bypass doc.mapped'$lookup$
  ELSE '' END AS lookup_option \gset
CREATE INDEX top_facts_col ON top_facts USING sift_col (id, entity_id, event_date, doc, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}, metrics.overall astext',
      buckets = 'doc.items[].score: [6, 8]' :lookup_option);

CREATE FUNCTION pg_temp.top_rollup(inline_filter bool, empty_facts bool DEFAULT false, entity_filter text DEFAULT NULL)
RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH dims AS NOT MATERIALIZED (SELECT id, kind FROM top_dims),
periods AS (
  SELECT * FROM (VALUES ('first', daterange('2025-01-01', '2025-06-30', '[]')),
                        ('second', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, dates)
),
%s
facts_cte AS (
  SELECT f.id, f.entity_id, p.period, d.kind, f.doc
  FROM top_facts f
  JOIN periods p ON f.event_date <@ p.dates
  JOIN dims d ON d.id = f.entity_id
  WHERE f.event_date BETWEEN %L AND '2025-12-31'
    AND (%s)
),
mapped_items AS MATERIALIZED (
  SELECT f.id, f.entity_id, f.period, mi.cat, mi.sub, mi.score
  FROM facts_cte f
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.cat ELSE m.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.sub ELSE m.mapped_sub END AS sub,
           it.score
    FROM LATERAL (
      SELECT cat, sub, score FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, score float8)
      WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub FROM top_map
      WHERE mapped_cat IS NOT NULL AND kind = f.kind AND cat = it.cat AND sub = it.sub
        AND NOT jsonb_exists(f.doc, 'mapped')
      LIMIT 1
    ) m ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
rollup AS (
  SELECT id, entity_id, period, cat, sub, avg(score) AS score, count(*) AS items
  FROM mapped_items GROUP BY id, entity_id, period, cat, sub
  UNION ALL
  SELECT id, entity_id, period, cat, NULL::text, avg(score), count(*)
  FROM mapped_items GROUP BY id, entity_id, period, cat
  UNION ALL
  SELECT f.id, f.entity_id, f.period, NULL::text, NULL::text, avg(it.score), count(*)
  FROM facts_cte f
  JOIN LATERAL (
    SELECT score FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, score float8)
    WHERE score IS NOT NULL
  ) it ON true
  GROUP BY f.id, f.entity_id, f.period
)
SELECT p.period, coalesce(r.cat, 'overall') AS cat, r.sub, avg(r.score), sum(r.items), count(DISTINCT r.id) AS facts, count(DISTINCT r.entity_id) AS entities
FROM (SELECT period FROM periods) p
LEFT JOIN rollup r ON r.period = p.period
GROUP BY p.period, r.cat, r.sub
ORDER BY 1, 2, 3 NULLS FIRST
$query$,
CASE WHEN inline_filter THEN '' ELSE 'top_entities AS MATERIALIZED (' || ranking || '),' END,
CASE WHEN empty_facts THEN DATE '2025-11-01' ELSE DATE '2025-01-01' END,
CASE WHEN inline_filter THEN 'f.entity_id IN (' || ranking || ')'
     ELSE coalesce(entity_filter, 'f.entity_id IN (SELECT entity_id FROM top_entities)') END)
FROM (VALUES ($rank$
  SELECT entity_id
  FROM (
    SELECT entity_id, row_number() OVER (ORDER BY n DESC, entity_id) AS rn
    FROM (
      SELECT entity_id, count(id) AS n, avg(CAST(metrics->>'overall' AS float8)) AS score
      FROM top_facts
      WHERE event_date BETWEEN '2025-01-01' AND '2025-12-31' AND entity_id IN (1, 3, 5, 6)
      GROUP BY entity_id
    ) totals
  ) ranked
  WHERE rn <= 3
$rank$)) q(ranking)
$body$;

CREATE FUNCTION pg_temp.check_top(inline_filter bool, entity_filter text DEFAULT NULL)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  q text := pg_temp.top_rollup(inline_filter, false, entity_filter);
  plan jsonb;
  two jsonb;
  ranking jsonb;
  rank_name text := CASE WHEN inline_filter THEN 'CTE sift_hoisted_1' ELSE 'CTE top_entities' END;
  format2 bool := current_setting('sift.test_create_format1') = 'off';
BEGIN
  SET LOCAL sift.enable_agg = on;
  IF format2 AND entity_filter IS NULL THEN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
    two := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    ranking := jsonb_path_query_first(plan, '$.** ? (@."Subplan Name" == $name)', jsonb_build_object('name', rank_name));
    IF (two->>'Input Aggregate Count')::int IS DISTINCT FROM 3
       OR (two->>'Pre-Aggregated Granules')::int IS DISTINCT FROM 9
       OR coalesce((two->>'Streamed Arms')::int, 0) <> 0
       OR (ranking->>'Actual Loops')::int IS DISTINCT FROM 1 THEN
      RAISE EXCEPTION 'expected one ranking and three pre-aggregated arms over three selected granules: %', plan;
    END IF;
  END IF;
  EXECUTE 'CREATE TEMP TABLE top_on ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE top_off ON COMMIT DROP AS ' || q;
  RETURN EXISTS (TABLE top_off) AND NOT EXISTS (
    (TABLE top_on EXCEPT ALL TABLE top_off) UNION ALL (TABLE top_off EXCEPT ALL TABLE top_on)
  );
END $$;

SELECT pg_temp.check_top(false) AS materialized;
SELECT pg_temp.check_top(true) AS hoisted;

\set VERBOSITY sqlstate
SELECT pg_temp.check_top(false, 'f.entity_id NOT IN (SELECT entity_id FROM top_entities)') AS not_in;
SELECT pg_temp.check_top(false, 'f.entity_id NOT IN (SELECT nullif(entity_id, 5) FROM top_entities)') AS not_in_with_null;
SELECT pg_temp.check_top(false, 'f.entity_id IN (SELECT entity_id FROM top_entities) OR f.entity_id = 6') AS or_filter;
SELECT pg_temp.check_top(false, 'CASE WHEN f.entity_id IN (SELECT entity_id FROM top_entities)
                                    THEN f.event_date < DATE ''2025-07-01'' ELSE f.entity_id = 6 END') AS case_filter;
\unset VERBOSITY

CREATE FUNCTION pg_temp.top_sqlstate(inline_filter bool, empty_facts bool, enabled bool)
RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE replace(pg_temp.top_rollup(inline_filter, empty_facts), 'ORDER BY n DESC', 'ORDER BY n DESC, score DESC');
  RETURN '00000';
EXCEPTION WHEN invalid_text_representation THEN
  RETURN SQLSTATE;
END $$;

UPDATE top_facts SET metrics = '{"overall":"invalid"}' WHERE id = 1;
SELECT inline_filter, empty_facts,
       pg_temp.top_sqlstate(inline_filter, empty_facts, false) AS postgres,
       pg_temp.top_sqlstate(inline_filter, empty_facts, true) AS sift
FROM (VALUES (false), (true)) i(inline_filter)
CROSS JOIN (VALUES (false), (true)) e(empty_facts)
ORDER BY 1, 2;

DROP TABLE top_facts, top_map, top_dims;
DROP EXTENSION pg_sift_test;
