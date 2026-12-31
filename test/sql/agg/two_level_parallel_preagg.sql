\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 3;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE events (
  id bigint PRIMARY KEY, entity_id bigint, token int, event_date date, doc jsonb
);
INSERT INTO events
SELECT g, 1 + g % 4, g % 61, date '2025-01-01' + g % 120,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('kind', 'high', 'score', 4 + 3 * (g / 61 % 3)),
         jsonb_build_object('kind', 'low', 'score', 4 + 3 * (g / 61 % 3))))
FROM generate_series(1, 8192) g;
VACUUM (FREEZE, ANALYZE) events;
SELECT CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 'auto'
            ELSE 'cube(entity_id; token; distinct(entity_id, token)); rollup(doc.items[].kind: doc.items[].score)' END AS events_preagg \gset
CREATE INDEX events_col ON events USING sift_col (id, entity_id, token, event_date, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.items[]{kind astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]', preagg = :'events_preagg');

CREATE FUNCTION pg_temp.check_rollup(q text, expected_granules int DEFAULT NULL) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  oracle jsonb;
  answer jsonb;
  plan jsonb;
  node jsonb;
BEGIN
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO oracle;
  SET LOCAL sift.enable_agg = on;
  FOR parallel_mode IN 0..1 LOOP
    PERFORM set_config('sift.parallel_scan', CASE parallel_mode WHEN 0 THEN 'off' ELSE 'on' END, true);
    EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (' || q || ') t' INTO answer;
    IF answer IS DISTINCT FROM oracle OR answer IS NULL THEN
      RAISE EXCEPTION 'result mismatch with parallel mode %', parallel_mode;
    END IF;
    IF current_setting('sift.test_create_format1') = 'off' THEN
      EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
      node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
      IF expected_granules IS NULL THEN
        IF coalesce((node->>'Pre-Aggregated Granules')::int, 0) < 8 THEN
          RAISE EXCEPTION 'rollup did not use enough pre-aggregated granules: %', plan;
        END IF;
      ELSIF (node->>'Input Aggregate Count')::int IS DISTINCT FROM 3
          OR (node->>'Pre-Aggregated Granules')::int IS DISTINCT FROM expected_granules
          OR coalesce((node->>'Streamed Arms')::int, 0) <> 0
          OR NOT jsonb_path_exists(node, '$.** ? (@."Node Type" == "CTE Scan" && @."CTE Name" == "periods")') THEN
        RAISE EXCEPTION 'expected % pre-aggregated granules: %', expected_granules, plan;
      END IF;
    END IF;
  END LOOP;
  RETURN 'ok';
END $$;

SELECT $q$
WITH periods(period, rng, iv) AS (
  VALUES ('current', daterange('2025-03-01', '2025-05-01'), interval '0 months'),
         ('prior', daterange('2025-01-01', '2025-03-01'), interval '2 months'),
         ('empty', daterange('2024-01-01', '2024-02-01'), interval '0 months')
),
all_dates AS (
  SELECT period, generate_series(date_trunc('month', lower(rng))::date + iv,
    date_trunc('month', upper(rng) - 1)::date + iv, interval '1 month')::date AS month
  FROM periods
),
mapped AS (
  SELECT f.id, f.entity_id, f.token, p.period,
         (date_trunc('month', f.event_date)::date + p.iv)::date AS month,
         avg(e.score) AS score, count(f.id) FILTER (WHERE e.kind = 'high') AS high_count
  FROM events f JOIN periods p ON f.event_date <@ p.rng
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS e(kind text, score float8)
  WHERE f.event_date BETWEEN '2025-01-01' AND '2025-04-30' AND e.score IS NOT NULL
  GROUP BY f.id, f.entity_id, f.token, p.period, (date_trunc('month', f.event_date)::date + p.iv)::date
)
SELECT d.period, d.month, round(avg(m.score)::numeric, 6),
       sum(m.high_count), count(DISTINCT m.id), count(DISTINCT m.entity_id), count(DISTINCT m.token),
       count(DISTINCT m.token) FILTER (WHERE m.score >= 8.0),
       count(DISTINCT m.token) FILTER (WHERE m.score < 6.0)
FROM all_dates d
LEFT JOIN mapped m ON m.period = d.period AND m.month = d.month
GROUP BY d.period, d.month
$q$ AS rollup \gset
SELECT pg_temp.check_rollup(:'rollup');
SELECT pg_temp.check_rollup(replace(replace(:'rollup', ' + p.iv', ''), ' + iv', ''));
SELECT $q$
SELECT month, kind, count(*), round(avg(score)::numeric, 6)
FROM (SELECT f.id, f.token, date_trunc('month', f.event_date)::date AS month, e.kind, avg(e.score) AS score
      FROM events f CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS e(kind text, score float8)
      GROUP BY f.id, f.token, date_trunc('month', f.event_date)::date, e.kind) s
GROUP BY month, kind
$q$ AS by_kind \gset
SELECT pg_temp.check_rollup(:'by_kind');
-- other sessions hold every helper thread
SET sift.test_limits = 'f2_granule_rows=256,pool_helpers=0';
SELECT pg_temp.check_rollup(:'by_kind');
SET sift.test_limits = 'f2_granule_rows=256';

DROP TABLE events;

CREATE TABLE t_entities (id bigint PRIMARY KEY, a text, b text);
CREATE TABLE t_group_members (entity_id bigint, group_id int);
CREATE TABLE t_channels (id int PRIMARY KEY);
CREATE TABLE t_lmap (id int PRIMARY KEY, a text, cat text, sub text, mapped_cat text, mapped_sub text);
CREATE TABLE t_facts (id bigint PRIMARY KEY, entity_id bigint, src_id int, day date, doc jsonb);
INSERT INTO t_entities VALUES (1, 'x', 'p'), (2, 'x', NULL), (3, 'y', 'q'), (4, 'y', 'q');
INSERT INTO t_group_members VALUES (1, 1), (1, 2), (2, 1), (3, 1), (4, 1);
INSERT INTO t_channels VALUES (1), (3);
INSERT INTO t_lmap
SELECT row_number() OVER (), a, 'x', sub, 'y', sub
FROM (VALUES ('x'), ('y')) t(a), (VALUES ('p'), ('q')) s(sub);
CREATE INDEX t_lmap_key ON t_lmap (a, cat, sub);
INSERT INTO t_facts
SELECT g, 1 + g % 4, CASE WHEN g % 9 <> 0 THEN 1 + g % 3 END, date '2025-01-01' + g % 120,
       jsonb_build_object('a', CASE g % 3 WHEN 0 THEN 'x' WHEN 1 THEN 'y' END, 'items',
         jsonb_build_array(jsonb_build_object('cat', 'x', 'sub', 'p', 'pol', 'p', 'score', 4 + g % 7),
                           jsonb_build_object('cat', 'x', 'sub', 'q', 'pol', 'q', 'score', 4 + g % 7)))
FROM generate_series(1, 4096) g;
VACUUM (FREEZE, ANALYZE) t_facts, t_entities, t_group_members, t_channels, t_lmap;
SELECT current_setting('sift.test_create_format1') = 'off' AS format2 \gset
\if :format2
CREATE INDEX t_entities_journal ON t_entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX t_lmap_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
SELECT $$, list_lookup = 'doc.items: entity_id -> t_entities(id, a) | t_lmap(a, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where mapped_cat IS NOT NULL bypass doc.mapped'$$ AS lookup \gset
\else
\set lookup ''
\endif
SELECT CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 'auto'
            ELSE 'cube(src_id; doc.a); rollup(doc.items[].pol: doc.items[].score)' END AS facts_preagg \gset
CREATE INDEX t_facts_col ON t_facts USING sift_col (id, entity_id, src_id, day, doc)
WITH (key_order = 'entity_id, day', paths = 'doc.a astext, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6, 8]', preagg = :'facts_preagg' :lookup);

CREATE FUNCTION pg_temp.rollup(dim text) RETURNS text LANGUAGE sql AS $body$
SELECT format($q$
WITH entities AS MATERIALIZED (
  SELECT * FROM t_entities WHERE id IN (SELECT entity_id FROM t_group_members WHERE group_id = 1)
),
periods(period) AS MATERIALIZED (VALUES ('a'::text), ('b'), ('c')),
base_facts AS (
  SELECT f.id, f.entity_id, f.doc, e.a, %1$s AS dim, 'a'::text AS period
  FROM t_facts f JOIN entities e ON e.id = f.entity_id WHERE f.day BETWEEN '2025-01-01' AND '2025-02-28'
  UNION ALL
  SELECT f.id, f.entity_id, f.doc, e.a, %1$s, 'b'::text
  FROM t_facts f JOIN entities e ON e.id = f.entity_id WHERE f.day BETWEEN '2025-03-01' AND '2025-04-30'
),
mapped_items AS MATERIALIZED (
  SELECT f.id, f.entity_id, f.period, f.dim, i.pol, i.score,
         CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.cat ELSE m.mapped_cat END AS cat,
         CASE WHEN jsonb_exists(f.doc, 'mapped') THEN i.sub ELSE m.mapped_sub END AS sub
  FROM base_facts f
  CROSS JOIN LATERAL (
    SELECT * FROM jsonb_to_recordset(f.doc -> 'items') AS i(cat text, sub text, pol text, score float8)
    WHERE i.score IS NOT NULL
  ) i
  LEFT JOIN LATERAL (
    SELECT mapped_cat, mapped_sub FROM t_lmap
    WHERE a = f.a AND cat = i.cat AND sub = i.sub AND mapped_cat IS NOT NULL AND NOT jsonb_exists(f.doc, 'mapped')
    LIMIT 1
  ) m ON true
),
arms AS (
  SELECT id, entity_id, period, dim, cat, sub, avg(score) AS score, count(id) FILTER (WHERE pol = 'p') AS n
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY id, entity_id, period, dim, cat, sub
  UNION ALL
  SELECT id, entity_id, period, dim, cat, NULL::text, avg(score), count(id) FILTER (WHERE pol = 'p')
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY id, entity_id, period, dim, cat
  UNION ALL
  SELECT id, entity_id, period, dim, NULL::text, NULL::text, avg(score), count(id) FILTER (WHERE pol = 'p')
  FROM mapped_items GROUP BY id, entity_id, period, dim
),
grouped AS (
  SELECT p.period, coalesce(a.cat, 'overall') AS cat, a.sub, a.dim, avg(a.score) AS score,
         sum(a.n), count(DISTINCT a.id) AS n, count(DISTINCT a.entity_id) AS entities,
         count(DISTINCT a.id) FILTER (WHERE a.score >= 8) AS hi
  FROM periods p LEFT JOIN arms a USING (period)
  GROUP BY p.period, a.cat, a.sub, a.dim
)
SELECT g.*, p.period AS matched_period FROM grouped g FULL JOIN periods p ON g.period = p.period
$q$, dim)
$body$;

\if :format2
SELECT (3 * sum(granules))::int AS expected_granules FROM sift.parts('t_facts_col') \gset
\else
\set expected_granules 0
\endif
SELECT label, pg_temp.check_rollup(pg_temp.rollup(dim), :expected_granules)
FROM (VALUES
  (1, 'shared periods', 'NULL::jsonb'),
  (2, 'lookup key', $$jsonb_build_object('a', e.a, 'b', e.b)$$),
  (3, 'hashed key', $$CASE WHEN f.src_id IN (SELECT id FROM t_channels) THEN jsonb_build_object('id', f.src_id) END$$),
  (4, 'document key', $$CASE WHEN f.doc->>'a' IS NOT NULL THEN jsonb_build_object('a', f.doc->>'a') END$$)
) t(ord, label, dim)
ORDER BY ord;

DROP TABLE t_facts, t_entities, t_group_members, t_channels, t_lmap;
DROP EXTENSION pg_sift_test;
