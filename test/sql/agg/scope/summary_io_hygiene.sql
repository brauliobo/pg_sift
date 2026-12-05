-- The blocks a Sift Scope Summary read of a sift_table in key order reads, and its answers against the heap (sift.enable_agg off). A month or year the window cuts is
-- read from the day blocks of the summary, not from the granules of the month; once pairs are edited such a month is sliced from the granules of the key, the time
-- first and the measures only at the rows the window holds, never a wide column no aggregate names; and the granules of the pending deletes of a few statements are
-- named from a memo of the part when the overlay of the summary is read again, or asked for their own addresses when naming them costs more.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=512';
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + e % 4 FROM generate_series(1, 400) e;
CREATE TABLE groups_source (entity_id int);
CREATE INDEX groups_journal ON groups_source USING sift_col (entity_id)
	WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
ANALYZE entity_groups;

CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, deleted_at timestamptz, score int NOT NULL, amount float8,
	metrics jsonb, payload text) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('events', 'key_order', 'entity_id, event_date') IS NOT NULL AS keyed;
SELECT sift.table_set_option('events', 'paths', 'metrics.* float8') IS NOT NULL AS shredded;
SELECT sift.table_set_option('events', 'scope', 'group_id: entity_id -> entity_groups(entity_id, group_id)') IS NOT NULL AS scoped;
INSERT INTO events SELECT i, 1 + i % 400, DATE '2023-01-01' + (i * 7) % 900, NULL, i % 1000, (i % 89) * 0.125,
	jsonb_build_object('m1', (i % 97) * 0.25), repeat(md5(i::text), 8)
FROM generate_series(1, 120000) i; -- a month of a key spans hundreds of granules: a read of them is told from one of the day blocks
VACUUM (FREEZE, ANALYZE) events;
INSERT INTO events SELECT i, 1 + i % 400, DATE '2023-01-01' + (i * 7) % 900, NULL, i % 1000, (i % 89) * 0.125,
	jsonb_build_object('m1', (i % 97) * 0.25), repeat(md5(i::text), 8)
FROM generate_series(120001, 240000) i; -- a second part of as many
VACUUM (FREEZE, ANALYZE) events;
SELECT l2_parts > 1 AS parts, scopes = 1 AS summary FROM sift.status('events');

CREATE FUNCTION pg_temp.probe(q text, OUT same bool, OUT summary bool, OUT blocks bigint) LANGUAGE plpgsql AS $$
DECLARE plan jsonb; a jsonb; b jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	summary := plan::text LIKE '%Sift Scope Summary%';
	blocks := (plan -> 0 -> 'Plan' ->> 'Shared Hit Blocks')::bigint + (plan -> 0 -> 'Plan' ->> 'Shared Read Blocks')::bigint;
	EXECUTE 'SELECT jsonb_agg(r ORDER BY r::text) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r ORDER BY r::text) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a IS NOT DISTINCT FROM b;
END $$;

\set from ' FROM events e JOIN entity_groups g USING (entity_id) WHERE g.group_id = 2'
\set aggs 'count(*), sum(score), sum(amount), min(amount), max(score), avg(score)'
\set month 'SELECT date_trunc(''month'', event_date) AS m, ' :aggs :from
\set year 'SELECT date_trunc(''year'', event_date) AS y, ' :aggs :from
SELECT 'warm' AS q, same, summary FROM pg_temp.probe('SELECT ' || :'aggs' || :'from');

-- 1. months and years the window cuts are read from the day blocks
SELECT 'month, partial start and end' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2024-02-20'' GROUP BY 1');
SELECT 'month, partial start' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2024-01-01'' GROUP BY 1');
SELECT 'month, partial end' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-03-01'' AND event_date < DATE ''2024-02-20'' GROUP BY 1');
SELECT 'month, one partial' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-05-03'' AND event_date < DATE ''2023-05-29'' GROUP BY 1');
SELECT 'month, count only' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe('SELECT date_trunc(''month'', event_date), count(*)' || :'from' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2024-02-20'' GROUP BY 1');
SELECT 'year, partial start and end' AS q, same, summary, blocks < 200 AS day_blocks
FROM pg_temp.probe(:'year' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2024-11-20'' GROUP BY 1');
SELECT 'month, empty' AS q, same, summary FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2030-03-10'' AND event_date < DATE ''2030-05-20'' GROUP BY 1');

-- 2. shredded float measures and a local time zone
SELECT 'month, shredded float' AS q, same
FROM pg_temp.probe('SELECT date_trunc(''month'', event_date) AS m, count(*), sum((metrics->>''m1'')::float8), max((metrics->>''m1'')::float8)' || :'from' || ' AND event_date >= DATE ''2023-05-03'' AND event_date < DATE ''2023-08-29'' GROUP BY 1');
SET TimeZone = 'America/Sao_Paulo';
SELECT 'month, local time zone' AS q, same
FROM pg_temp.probe('SELECT date_trunc(''month'', event_date::timestamptz) AS m, ' || :'aggs' || :'from' || ' AND event_date::timestamptz >= TIMESTAMPTZ ''2023-03-10 00:00'' AND event_date::timestamptz < TIMESTAMPTZ ''2023-11-20 00:00'' GROUP BY 1');
SET TimeZone = 'UTC';

-- 3. pending deletes of a few small statements (fewer rows than a bulk delete), and rows the summary lacks
DELETE FROM events WHERE id IN (SELECT id FROM events WHERE id % 997 = 0 ORDER BY id LIMIT 40);
DELETE FROM events WHERE id IN (SELECT id FROM events WHERE id % 991 = 0 ORDER BY id LIMIT 40);
DELETE FROM events WHERE id IN (SELECT id FROM events WHERE id % 983 = 0 ORDER BY id LIMIT 40);
INSERT INTO events SELECT i, 1 + i % 400, DATE '2024-06-01' + i % 20, NULL, i % 1000, 1.5, '{"m1":2.5}', 'x' FROM generate_series(240001, 240040) i;
SELECT 'all time, pending deletes' AS q, same, summary, blocks < 600 AS bounded FROM pg_temp.probe('SELECT ' || :'aggs' || :'from');
SELECT 'all time, pending deletes again' AS q, same, summary, blocks < 60 AS cached FROM pg_temp.probe('SELECT ' || :'aggs' || :'from');
SELECT 'month, pending deletes' AS q, same, summary
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2024-02-20'' GROUP BY 1');
SELECT 'year, pending deletes' AS q, same, summary FROM pg_temp.probe(:'year' || ' GROUP BY 1');

-- 4. edited pairs: a month the window cuts is sliced from the granules of the key, the time first and the measures only at the rows the window holds, the wide payload never
UPDATE entity_groups SET group_id = 2 WHERE entity_id IN (5, 9);
SELECT 'slice, pairs edited' AS q, same, summary, blocks < 2300 AS no_payload
FROM pg_temp.probe(:'month' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2023-06-20'' GROUP BY 1');
SELECT 'slice, float and extremes' AS q, same
FROM pg_temp.probe('SELECT date_trunc(''month'', event_date) AS m, min(amount), max(amount), sum((metrics->>''m1'')::float8)' || :'from' || ' AND event_date >= DATE ''2023-03-10'' AND event_date < DATE ''2023-06-20'' GROUP BY 1');
SELECT 'edited, all time' AS q, same, summary, blocks < 700 AS memo FROM pg_temp.probe('SELECT ' || :'aggs' || :'from');
SELECT 'edited, all time again' AS q, same, summary, blocks < 600 AS memo FROM pg_temp.probe('SELECT ' || :'aggs' || :'from');
SELECT 'edited, other group' AS q, same, summary, blocks < 760 AS bounded FROM pg_temp.probe('SELECT ' || :'aggs' || ' FROM events e JOIN entity_groups g USING (entity_id) WHERE g.group_id = 3');

DROP TABLE events, entity_groups, groups_source;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
