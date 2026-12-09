\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE entities (id int PRIMARY KEY, class text NOT NULL);
CREATE TABLE labels (id int PRIMARY KEY, class text, cat text, sub text, label text, detail text);
CREATE TABLE sources (id int PRIMARY KEY, name text NOT NULL);
CREATE TABLE facts (
  id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamp,
  flag int, fixed text, empty int, doc jsonb, src_id int, kind_code text
);
CREATE INDEX entities_journal ON entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX labels_journal ON labels USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX labels_key ON labels (class, cat, sub);
INSERT INTO entities VALUES (1, 'a'), (2, 'a');
INSERT INTO sources VALUES (0, 'p'), (1, 'q'), (2, 'q');
INSERT INTO labels VALUES (1, 'a', 'x', 'u', 'm', 'n'), (2, 'a', 'y', 'v', 'm', 'o'), (3, 'a', 'z', 'w', 'm', 'o');
INSERT INTO facts
SELECT g + (e - 1) * 512, e, DATE '2025-01-01' + g * (1 + 2 * (e - 1)) / 20, NULL,
       1, 'fixed', NULL,
       jsonb_build_object('lang', CASE WHEN g % 11 <> 0 THEN chr(97 + g % 9) END, 'items',
         jsonb_build_array(jsonb_build_object('cat', 'x', 'sub', 'u', 'pol', 'yes', 'score', 8 + 2 * (g % 4)),
                           jsonb_build_object('cat', CASE WHEN g % 2 = 0 THEN 'y' ELSE 'z' END,
                                              'sub', CASE WHEN g % 2 = 0 THEN 'v' ELSE 'w' END, 'pol', 'no', 'score', 6))),
       CASE WHEN g < 128 THEN 1 WHEN g % 7 <> 0 THEN g % 4 END,
       CASE WHEN g % 5 <> 0 THEN chr(97 + g % 7) END
FROM generate_series(0, 511) g CROSS JOIN generate_series(1, 2) e;

VACUUM (FREEZE, ANALYZE) entities, labels, sources, facts;
CREATE INDEX facts_col ON facts USING sift_col
 (id, entity_id, event_date, deleted_at, flag, fixed, empty, doc, src_id, kind_code)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.lang astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6, 8]',
      preagg = 'cube(src_id: id; kind_code: id; doc.lang: id)',
      list_lookup = 'doc.items: entity_id -> entities(id, class) | labels(class, cat=cat, sub=sub) -> (label, detail) where label IS NOT NULL bypass doc.mapped');
SELECT count(*) AS errors FROM sift.check('facts_col');

CREATE FUNCTION pg_temp.rollup(dim text, source_join text DEFAULT '', unit text DEFAULT 'month')
RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods AS (SELECT * FROM (VALUES
  ('a', daterange('2025-01-01','2025-02-01')), ('b', daterange('2025-02-01','2025-04-01'))) p(period, rng)),
base AS NOT MATERIALIZED (
  SELECT f.id, f.doc, e.class, p.period, %s AS dim
  FROM facts f JOIN periods p ON f.event_date <@ p.rng JOIN entities e ON f.entity_id = e.id %s
  WHERE f.deleted_at IS NULL AND f.entity_id IN (1, 2)),
mapped AS NOT MATERIALIZED (
  SELECT b.id, b.period, b.dim, m.cat, m.sub, m.pol, m.score
  FROM base b CROSS JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN i.cat ELSE l.label END AS cat,
           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN i.sub ELSE l.detail END AS sub, i.pol, i.score
    FROM LATERAL (
      SELECT * FROM jsonb_to_recordset(b.doc->'items') AS i(cat text, sub text, pol text, score float8)
      WHERE i.score IS NOT NULL
    ) i
    LEFT JOIN LATERAL (
      SELECT label, detail FROM labels
      WHERE label IS NOT NULL AND class = b.class AND cat = i.cat AND sub = i.sub
        AND NOT jsonb_exists(b.doc, 'mapped')
      LIMIT 1
    ) l ON true
  ) m
  WHERE m.cat IS NOT NULL),
arms AS (
  SELECT id, period, dim, cat, sub, avg(score) AS score, count(*) FILTER (WHERE pol = 'yes') AS n
  FROM mapped GROUP BY id, period, dim, cat, sub
  UNION ALL
  SELECT id, period, dim, cat, NULL, avg(score), count(*) FILTER (WHERE pol = 'yes')
  FROM mapped GROUP BY id, period, dim, cat
  UNION ALL
  SELECT b.id, b.period, b.dim, NULL, NULL, avg(i.score), count(*) FILTER (WHERE i.pol = 'yes')
  FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc->'items') AS i(pol text, score float8)
  WHERE i.score IS NOT NULL GROUP BY b.id, b.period, b.dim)
SELECT p.period, a.dim, a.cat, a.sub, avg(a.score), sum(a.n), count(DISTINCT a.id)
FROM periods p LEFT JOIN arms a ON a.period = p.period
GROUP BY p.period, a.dim, a.cat, a.sub
$query$, CASE WHEN unit = 'month' THEN dim
              ELSE format('date_trunc(%L, f.event_date::timestamptz)::date', unit) END, source_join);
$body$;

CREATE FUNCTION pg_temp.check_rollup(label text, q text, expected_granules int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  two_level jsonb;
  matches bool;
  before_scans bigint;
  looked_up bool;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SELECT seq_scan + coalesce(idx_scan, 0) INTO before_scans FROM pg_stat_xact_user_tables WHERE relid = 'labels'::regclass;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  SELECT jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') INTO two_level;
  SELECT seq_scan + coalesce(idx_scan, 0) > before_scans INTO looked_up
  FROM pg_stat_xact_user_tables WHERE relid = 'labels'::regclass;
  EXECUTE 'CREATE TEMP TABLE actual AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE expected AS ' || q;
  SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL
                     (TABLE expected EXCEPT ALL TABLE actual)) INTO matches;
  DROP TABLE actual, expected;
  IF NOT matches OR two_level IS NULL OR (two_level->>'Input Aggregate Count')::int <> 3 OR
     coalesce((two_level->>'Pre-Aggregated Granules')::int, 0) <> expected_granules OR
     looked_up IS DISTINCT FROM (expected_granules < 24) OR
     (expected_granules = 24 AND coalesce((two_level->>'Streamed Arms')::int, 0) <> 0) THEN
    RAISE EXCEPTION '% parity % plan %', label, matches, two_level;
  END IF;
  RETURN label || ': ok';
END $$;

SELECT pg_temp.check_rollup('integer', pg_temp.rollup('f.src_id'), 24);
SELECT pg_temp.check_rollup('text', pg_temp.rollup('f.kind_code'), 24);
SELECT pg_temp.check_rollup('joined', pg_temp.rollup('s.name', 'JOIN sources s ON s.id = f.src_id'), 24);
SELECT pg_temp.check_rollup('astext', pg_temp.rollup('f.doc->>''lang'''), 24);
SELECT pg_temp.check_rollup('wrapped text', pg_temp.rollup($dim$CASE WHEN f.kind_code IS NOT NULL THEN jsonb_build_object('id', f.kind_code, 'type', 'kind') ELSE NULL END$dim$), 24);
SELECT pg_temp.check_rollup('wrapped astext', pg_temp.rollup($dim$CASE WHEN (f.doc->>'lang') IS NOT NULL THEN jsonb_build_object('id', f.doc->>'lang', 'type', 'lang') ELSE NULL END$dim$), 24);
SELECT pg_temp.check_rollup('wrapped source', pg_temp.rollup($dim$CASE WHEN f.src_id IN (SELECT id FROM sources) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END$dim$), 24);
SELECT pg_temp.check_rollup('day', pg_temp.rollup(NULL, '', 'day'), 0);
SELECT pg_temp.check_rollup('week', pg_temp.rollup(NULL, '', 'week'), 0);
UPDATE labels SET detail = 'new' WHERE id = 1;
SELECT pg_temp.check_rollup('lookup update', pg_temp.rollup('f.kind_code'), 8);
ALTER INDEX facts_col SET (key_order = 'event_date, entity_id');
REINDEX INDEX facts_col;
SELECT pg_temp.check_rollup('mixed entities and months', pg_temp.rollup(
  $dim$CASE WHEN f.kind_code IS NOT NULL THEN jsonb_build_object('id', f.kind_code, 'type', 'kind') ELSE NULL END$dim$), 24);
DROP TABLE facts, sources, labels, entities;
DROP EXTENSION pg_sift_test;
