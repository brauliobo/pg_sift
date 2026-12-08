SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET work_mem = '32MB';

CREATE TABLE stream_entities (id int PRIMARY KEY, entity_kind text NOT NULL, country_code varchar);
CREATE TABLE stream_codes (code char(2));
CREATE TABLE stream_sources (id int);
CREATE TABLE stream_item_mappings (
  id int PRIMARY KEY, entity_kind text, cat text, sub text, mapped_cat text, mapped_sub text,
  UNIQUE (entity_kind, cat, sub)
);
CREATE TABLE stream_facts (
  id bigint PRIMARY KEY, entity_id int NOT NULL, happened date NOT NULL,
  src_id int, kind_code int, doc jsonb
);
INSERT INTO stream_entities VALUES (1, 'a', 'a '), (2, 'a', 'bb'), (3, 'b', NULL);
INSERT INTO stream_codes VALUES ('a'), ('bb'), (NULL);
INSERT INTO stream_sources VALUES (0), (1), (NULL);
INSERT INTO stream_item_mappings VALUES
  (1, 'a', 'a', 'x', 'group_a', 'detail'), (2, 'a', 'a', 'y', 'group_a', 'detail'),
  (3, 'b', 'a', 'x', 'group_b', NULL), (4, 'b', 'a', 'y', NULL, NULL);
INSERT INTO stream_facts
SELECT g, 1 + g % 3, DATE '2025-01-01' + g % 365, g % 4,
       CASE WHEN g % 7 <> 0 THEN g % 5 END,
       CASE WHEN g % 3 = 0 THEN '{"mapped":null}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'a', 'sub', 'x', 'score', 8),
         jsonb_build_object('cat', 'a', 'sub', 'y', 'score', CASE WHEN g % 2 = 0 THEN 8 END),
         jsonb_build_object('cat', 'missing', 'sub', 'z', 'score', 8)))
FROM generate_series(1, 6144) g;
UPDATE stream_facts SET doc = jsonb_build_object('items', (
  SELECT jsonb_agg(jsonb_build_object('cat', 'a', 'sub', 'x', 'score', 8))
  FROM generate_series(1, 2051)
)) WHERE id = 3072;
VACUUM (FREEZE, ANALYZE) stream_facts, stream_entities, stream_item_mappings;
SELECT current_setting('sift.test_create_format1', true) IS DISTINCT FROM 'on' AS stream_f2 \gset
\if :stream_f2
CREATE INDEX stream_entities_journal ON stream_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX stream_mappings_journal ON stream_item_mappings USING sift_col (id) WITH (track_changes = 'id');
SELECT format(', list_lookup = %L', $$doc.items: entity_id -> stream_entities(id, entity_kind) | stream_item_mappings(entity_kind, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where mapped_cat IS NOT NULL bypass doc.mapped$$) AS stream_lookup \gset
\else
\set stream_lookup ''
\endif
CREATE INDEX stream_facts_col ON stream_facts USING sift_col (entity_id, happened, id, src_id, kind_code, doc)
WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}' :stream_lookup);

CREATE FUNCTION pg_temp.stream_query(bucket text, dim1 text, dim2 text, lookup_qual text DEFAULT 'true')
RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH periods(period, lo, hi) AS (
  VALUES ('a', DATE '2025-01-01', DATE '2025-07-31'),
         ('b', DATE '2025-05-01', DATE '2025-12-31')
),
base AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, e.entity_kind, f.doc, p.period, %1$s AS bucket, %2$s AS dim1, %3$s AS dim2
  FROM stream_facts f
  JOIN stream_entities e ON e.id = f.entity_id
  JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
),
mapped AS NOT MATERIALIZED (
  SELECT b.id, b.entity_id, b.period, b.bucket, b.dim1, b.dim2, i.score,
         CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mapped_cat END AS cat,
         CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.mapped_sub END AS sub
  FROM base b
  CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') i(cat text, sub text, score float8)
  LEFT JOIN LATERAL (
    SELECT mapped_cat, mapped_sub
    FROM stream_item_mappings m
    WHERE m.entity_kind = b.entity_kind AND m.cat = i.cat AND m.sub = i.sub
      AND m.mapped_cat IS NOT NULL AND NOT (b.doc ? 'mapped') AND (%4$s)
    LIMIT 1
  ) m ON true
  WHERE CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mapped_cat END IS NOT NULL
),
arms AS (
  SELECT id, entity_id, period, bucket, dim1, dim2, cat, sub, avg(score) score, count(*) n
  FROM mapped GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
  UNION ALL
  SELECT id, entity_id, period, bucket, dim1, dim2, cat, NULL::text, avg(score), count(*)
  FROM mapped GROUP BY 1, 2, 3, 4, 5, 6, 7
  UNION ALL
  SELECT b.id, b.entity_id, b.period, b.bucket, b.dim1, b.dim2, NULL::text, NULL::text, avg(i.score), count(*)
  FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') i(cat text, sub text, score float8)
  GROUP BY 1, 2, 3, 4, 5, 6
)
SELECT period, bucket, dim1, dim2, cat, sub, avg(score) score, sum(n) n,
       count(DISTINCT id) facts, count(DISTINCT entity_id) entities,
       count(DISTINCT id) FILTER (WHERE score >= 8) scored_facts,
       count(*) FILTER (WHERE score >= 8) scored_cells
FROM arms GROUP BY 1, 2, 3, 4, 5, 6
$q$, bucket, dim1, dim2, lookup_qual)
$body$;

CREATE FUNCTION pg_temp.stream_check(q text, expect_stream bool)
RETURNS TABLE (parity bool, plan_ok bool, parallel_ok bool) LANGUAGE plpgsql AS $$
DECLARE
  p jsonb;
  node jsonb;
  f2 bool := (SELECT format_major = 2 FROM sift.status('stream_facts_col') LIMIT 1);
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.parallel_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO p;
  node := jsonb_path_query_first(p, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  plan_ok := CASE WHEN f2 AND expect_stream THEN coalesce((node->>'Streamed Arms')::int = 3, false)
                   ELSE coalesce((node->>'Streamed Arms')::int, 0) = 0 END;
  parallel_ok := (coalesce((node->>'Parallel Stream Batches')::int, 0) > 0)
    = (f2 AND expect_stream AND current_setting('max_parallel_workers_per_gather')::int > 0);
  EXECUTE 'CREATE TEMP TABLE stream_actual ON COMMIT DROP AS ' || q;
  SET LOCAL sift.parallel_scan = off;
  EXECUTE 'CREATE TEMP TABLE stream_serial ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE stream_expected ON COMMIT DROP AS ' || q;
  parity := NOT EXISTS ((TABLE stream_actual EXCEPT ALL TABLE stream_expected)
                       UNION ALL (TABLE stream_expected EXCEPT ALL TABLE stream_actual)
                       UNION ALL (TABLE stream_serial EXCEPT ALL TABLE stream_expected)
                       UNION ALL (TABLE stream_expected EXCEPT ALL TABLE stream_serial));
  DROP TABLE stream_actual, stream_serial, stream_expected;
  RETURN NEXT;
END
$$;

\pset format unaligned
SELECT label, (pg_temp.stream_check(pg_temp.stream_query(bucket, dim1, dim2), true)).*
FROM (VALUES
  ('day', 'date_trunc(''day'', f.happened)::date', 'NULL::int', 'NULL::int'),
  ('week', 'date_trunc(''week'', f.happened)::date', 'NULL::int', 'NULL::int'),
  ('source and kind', 'NULL::int', 'f.src_id', 'f.kind_code'),
  ('country', 'NULL::int', 'e.country_code', 'NULL::int'),
  ('season', $$CASE WHEN extract(month FROM f.happened) = 12 THEN 1
                   ELSE extract(month FROM f.happened)::int / 3 + 1 END$$, 'NULL::int', 'NULL::int')
) cases(label, bucket, dim1, dim2);

SELECT 'volatile lookup' AS label, (pg_temp.stream_check(
  pg_temp.stream_query('f.happened', 'f.src_id', 'f.kind_code', 'random() >= 0'), false)).*;

SET max_parallel_workers_per_gather = 3;
SELECT label, (pg_temp.stream_check(pg_temp.stream_query('f.happened', dim, 'NULL::int'), true)).*
FROM (VALUES
  ('parallel day', 'NULL::int'),
  ('varchar membership', $$CASE WHEN e.country_code IN (SELECT code FROM stream_codes)
       THEN jsonb_build_object('code', e.country_code, 'type', 'k') END$$),
  ('array membership', $$jsonb_build_array(
       CASE WHEN f.src_id IN (SELECT id FROM stream_sources) THEN jsonb_build_object('id', f.src_id, 'type', 's') END,
       jsonb_build_object('kind', e.entity_kind))$$),
  ('jsonb numeric scale', $$jsonb_build_object('n', CASE WHEN f.id % 2 = 0 THEN 1.00 ELSE 1 END)$$)
) cases(label, dim);

CREATE FUNCTION pg_temp.stream_state(q text, enabled bool, parallel bool)
RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  PERFORM set_config('sift.parallel_scan', parallel::text, true);
  EXECUTE q;
  RETURN '00000';
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END
$$;

SELECT label, pg_temp.stream_state(q, false, false) AS pg,
       pg_temp.stream_state(q, true, false) AS serial,
       pg_temp.stream_state(q, true, true) AS parallel
FROM (VALUES
  ('invalid object key', $$jsonb_build_object(NULL, f.src_id)$$),
  ('invalid array input', $$jsonb_build_array(CASE WHEN f.id > 0 THEN jsonb_build_object(NULL, e.country_code) END,
       jsonb_build_object('kind', e.entity_kind))$$)
) cases(label, dim)
CROSS JOIN LATERAL pg_temp.stream_query('f.happened', dim, 'NULL::int') q;

DROP TABLE stream_facts, stream_entities, stream_item_mappings, stream_codes, stream_sources;
