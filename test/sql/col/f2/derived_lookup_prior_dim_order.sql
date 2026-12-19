\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE tenants (id int PRIMARY KEY, kind text);
CREATE TABLE category_map (id int PRIMARY KEY, kind text, raw_key text, category text);
CREATE INDEX tenants_col ON tenants USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_map_col ON category_map USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_map_key ON category_map (kind, raw_key);
INSERT INTO tenants SELECT 100000 + i, CASE WHEN i % 2 = 1 THEN 'a' ELSE 'b' END FROM generate_series(1, 8) i;
INSERT INTO category_map VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
CREATE TABLE events (id int PRIMARY KEY, tenant_id int, occurred date, events jsonb);
INSERT INTO events
SELECT i, 100001 + (i - 1) / 128, DATE '2025-01-01' + (i - 1) / 256,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13)))
FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) events, tenants, category_map;
CREATE INDEX events_col ON events USING sift_col (occurred, id, tenant_id, events)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off',
      paths = 'events.mapped astext, events.items[]{key astext, score float8}');
SELECT $$tenant_id -> tenants(id, kind) | category_map(kind, raw_key=key) -> (category)
  where category IS NOT NULL bypass events.mapped$$ AS events_lookup \gset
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

SET sift.test_lookup_reverse_dims = on;
CREATE INDEX events_items ON events USING sift_preagg (tenant_id)
WITH (unnest = 'events.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'events_lookup');
RESET sift.test_lookup_reverse_dims;
SELECT count(*) = 4 AND sum(rows) = 1024 AS reversed_records_written FROM sift.parts('events_items');

UPDATE tenants SET kind = 'b' WHERE id = 100001;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('events_items');
SELECT summary_granules_reused AS reused_from_reordered_prior, base_granules_decoded AS decoded_past_reordered_prior
FROM sift._test_f2_preagg_refresh_stats(true);
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '8' AS refreshed_parity, pg_temp.derived_clean('events_items') AS refreshed_clean;

UPDATE tenants SET kind = 'a' WHERE id = 100001;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('events_items');
SELECT summary_granules_reused AS reused_from_matching_prior, base_granules_decoded AS decoded_with_matching_prior
FROM sift._test_f2_preagg_refresh_stats(true);

SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '8' AS lookup_parity, pg_temp.derived_clean('events_items') AS clean;

DROP TABLE events, tenants, category_map;
DROP EXTENSION pg_sift_test, pg_sift;
