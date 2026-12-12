\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE tenants (id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE category_map (id int PRIMARY KEY, kind text, raw_key text, category text);
CREATE INDEX tenants_col ON tenants USING sift_col (kind, id);
CREATE INDEX category_map_col ON category_map USING sift_col (kind);
CREATE INDEX category_map_key ON category_map (kind, raw_key);
INSERT INTO tenants VALUES (1, 'a'), (2, 'b');
INSERT INTO category_map VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
CREATE TABLE events (id int PRIMARY KEY, tenant_id int, occurred date, events jsonb, amount int);
INSERT INTO events
SELECT i, 1 + i % 2, DATE '2025-01-01' + (i - 1) / 256,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13))) ||
       CASE WHEN (i - 1) % 256 >= 128 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END,
       i
FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) events, tenants, category_map;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX events_col ON events USING sift_col (occurred, id, tenant_id, events, amount)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off',
      paths = 'events.mapped astext, events.items[]{key astext, score float8}');
SELECT $$tenant_id -> tenants(id, kind) | category_map(kind, raw_key=key) -> (category)
  where category IS NOT NULL bypass events.mapped$$ AS events_lookup \gset
CREATE INDEX events_items_granule ON events USING sift_preagg (tenant_id)
WITH (unnest = 'events.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'events_lookup');
SELECT $$WITH mapped AS NOT MATERIALIZED (
  SELECT e.id, e.tenant_id, m.category, m.score
  FROM events e JOIN tenants t ON t.id = e.tenant_id
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(e.events, 'mapped') THEN it.key ELSE cm.category END AS category, it.score
    FROM LATERAL (
      SELECT key, score FROM jsonb_to_recordset(e.events->'items') r(key text, score float8) WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT category FROM category_map
      WHERE kind = t.kind AND raw_key = it.key AND category IS NOT NULL AND NOT jsonb_exists(e.events, 'mapped')
      LIMIT 1
    ) cm ON true
  ) m ON true
  WHERE m.category IS NOT NULL
)
SELECT tenant_id, category, count(DISTINCT id), round(avg(score)::numeric, 6)
FROM (SELECT id, tenant_id, category, avg(score) AS score FROM mapped GROUP BY 1, 2, 3) f
GROUP BY 1, 2$$ AS events_q \gset
CREATE TABLE members (tenant_id int REFERENCES tenants, grp int, PRIMARY KEY (tenant_id, grp));
INSERT INTO members VALUES (1, 7), (2, 8);
CREATE INDEX CONCURRENTLY events_scope ON events USING sift_scope (tenant_id, occurred)
  WITH (base = 'events_col', pairs = 'members(tenant_id, grp) using members_pkey', measures = 'amount');
SELECT $$SELECT count(*), sum(amount) FROM events JOIN members USING (tenant_id) WHERE grp = 7$$ AS scope_q \gset
SELECT pg_temp.derived_same(:'events_q'), pg_temp.derived_same(:'scope_q');
REINDEX INDEX category_map_col;
DO $$
BEGIN
  ALTER TABLE category_map DROP CONSTRAINT category_map_pkey;
  RAISE EXCEPTION 'lost the journal key';
EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
END $$;
DO $$
BEGIN
  ALTER TABLE category_map ALTER COLUMN id TYPE bigint;
  RAISE EXCEPTION 'changed the journal key type';
EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
END $$;
UPDATE category_map SET id = 3, category = 'third' WHERE id = 1;
DELETE FROM category_map WHERE id = 2;
INSERT INTO category_map VALUES (4, 'b', 'x', 'fourth');
UPDATE events SET id = 600, tenant_id = 2 WHERE id = 2;
DELETE FROM events WHERE id = 1;
INSERT INTO events SELECT 601, 1, occurred, events, 42 FROM events WHERE id = 3;
UPDATE members SET grp = 7 WHERE tenant_id = 2;
SELECT busy FROM sift.maintain('events_items_granule');
SELECT busy FROM sift.maintain('events_scope');
SELECT pg_temp.derived_same(:'events_q'), pg_temp.derived_same(:'scope_q');
SELECT pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' IS NOT NULL AS stored_lookup,
       pg_temp.derived_plan(:'scope_q')->>'Scope Source' AS scope_source;
CREATE TABLE edits (map_id int REFERENCES category_map);
CREATE INDEX edits_col ON edits USING sift_col (map_id) WITH (connect = 'auto');
SELECT stamp FROM sift.col_connections WHERE child = 'edits_col'::regclass;
DROP TABLE edits, events, members, tenants, category_map;
DROP EXTENSION pg_sift CASCADE;
