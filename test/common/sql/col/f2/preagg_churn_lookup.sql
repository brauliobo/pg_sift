CREATE TABLE events (id int PRIMARY KEY, tenant_id int, occurred date, doc jsonb);
INSERT INTO events
SELECT i, CASE WHEN i <= 64 THEN 1 ELSE 2 END, DATE '2025-01-01',
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13)))
FROM generate_series(1,:n) i;
VACUUM (FREEZE, ANALYZE) events, tenants, category_map;
CREATE INDEX events_col ON events USING sift_col (occurred, id, tenant_id, doc)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off', paths = 'doc.mapped astext, doc.items[]{key astext, score float8}');
CREATE INDEX events_items ON events USING sift_preagg (tenant_id)
WITH (unnest = 'doc.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'lookup');
UPDATE category_map SET category = 'changed' WHERE id = 1;
SELECT (jsonb_path_query_first(pg_temp.derived_plan(:'lookup_q'), '$.**."Pre-Aggregated Granules"') #>> '{}')::int AS granules_before_refresh,
       pg_temp.churn_parity(:'lookup_q') AS parity;
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS refreshed FROM sift.maintain('events_items');
SELECT :n AS rows, value AS base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT (jsonb_path_query_first(pg_temp.derived_plan(:'lookup_q'), '$.**."Pre-Aggregated Granules"') #>> '{}')::int AS granules_after_refresh,
       pg_temp.churn_parity(:'lookup_q') AS parity;
UPDATE tenants SET kind = 'b' WHERE id = 1;
SELECT sift.stats_reset() \g /dev/null
SELECT NOT busy AS refreshed FROM sift.maintain('events_items');
SELECT :n AS rows, value AS base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.churn_parity(:'lookup_q') AS entity_update_parity;
SELECT pg_temp.derived_clean('events_items') AS clean;
DROP TABLE events;
UPDATE tenants SET kind = 'a' WHERE id = 1;
UPDATE category_map SET category = 'first' WHERE id = 1;
