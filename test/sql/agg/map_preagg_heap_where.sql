\pset format unaligned
SET client_min_messages = warning;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE t_heap_where (id int PRIMARY KEY, doc jsonb, metrics jsonb, items jsonb, items_raw jsonb) USING sift_table;
SELECT sift.table_set_paths('t_heap_where', 'metrics', 'metrics.* float8') IS NOT NULL AS map_paths,
       sift.table_set_paths('t_heap_where', 'items', 'items[]{kind astext, score float8}') IS NOT NULL AS list_paths;
INSERT INTO t_heap_where
SELECT i, jsonb_build_object('k', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END, 'parts', '[{"val":"bad"}]'::jsonb),
       jsonb_build_object('m1', i), '[{"kind":"m1","score":2},{"kind":"m1","score":4}]'::jsonb,
       '[{"kind":"z"}]'::jsonb
FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) t_heap_where;

CREATE FUNCTION pg_temp.heap_where_outcome(q text, enabled bool) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  EXECUTE q INTO STRICT r;
  RETURN to_jsonb(r);
EXCEPTION WHEN invalid_text_representation THEN
  RETURN to_jsonb(SQLSTATE);
END $$;

SELECT name, pg_temp.heap_where_outcome(q, true) AS sift, pg_temp.heap_where_outcome(q, false) AS postgres
FROM (VALUES
  ('map filter', $q$
    SELECT r.key, count(*) FROM t_heap_where f CROSS JOIN LATERAL jsonb_each(f.metrics) r
    WHERE f.doc ->> 'k' = 'x' GROUP BY r.key $q$),
  ('map cast', $q$
    SELECT r.key, count(*) FROM t_heap_where f CROSS JOIN LATERAL jsonb_each(f.metrics) r
    WHERE (f.doc #>> '{parts,0,val}')::int >= 0 GROUP BY r.key $q$),
  ('recordset filter', $q$
    SELECT r.kind, count(*) FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
    WHERE f.doc ->> 'k' = 'x' GROUP BY r.kind $q$),
  ('recordset two-level filter', $q$
    SELECT kind, count(DISTINCT id) AS facts, avg(score) AS score, sum(n) AS items
    FROM (
      SELECT f.id, r.kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE f.doc ->> 'k' = 'x' GROUP BY f.id, r.kind
    ) a GROUP BY kind $q$),
  ('recordset two-level cast', $q$
    SELECT kind, count(DISTINCT id) AS facts, avg(score) AS score, sum(n) AS items
    FROM (
      SELECT f.id, r.kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE (f.doc #>> '{parts,0,val}')::int >= 0 GROUP BY f.id, r.kind
    ) a GROUP BY kind $q$),
  ('recordset two-level rollup filter', $q$
    WITH arms AS (
      SELECT f.id, r.kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE f.doc ->> 'k' = 'x' GROUP BY f.id, r.kind
      UNION ALL
      SELECT f.id, NULL::text AS kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE f.doc ->> 'k' = 'x' GROUP BY f.id
    )
    SELECT jsonb_agg(to_jsonb(t) ORDER BY kind) AS rows
    FROM (SELECT kind, count(DISTINCT id) AS facts, avg(score) AS score, sum(n) AS items FROM arms GROUP BY kind) t $q$),
  ('recordset two-level rollup cast', $q$
    WITH arms AS (
      SELECT f.id, r.kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE (f.doc #>> '{parts,0,val}')::int >= 0 GROUP BY f.id, r.kind
      UNION ALL
      SELECT f.id, NULL::text AS kind, avg(r.score) AS score, count(*) AS n
      FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items) r(kind text, score float8)
      WHERE (f.doc #>> '{parts,0,val}')::int >= 0 GROUP BY f.id
    )
    SELECT jsonb_agg(to_jsonb(t) ORDER BY kind) AS rows
    FROM (SELECT kind, count(DISTINCT id) AS facts, avg(score) AS score, sum(n) AS items FROM arms GROUP BY kind) t $q$),
  ('unshredded count', $q$
    SELECT count(*) AS n FROM t_heap_where f CROSS JOIN LATERAL jsonb_to_recordset(f.items_raw) r(kind text) $q$)
) AS cases(name, q) ORDER BY name;

DROP TABLE t_heap_where;
