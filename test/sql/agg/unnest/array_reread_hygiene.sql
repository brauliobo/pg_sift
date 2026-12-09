-- LATERAL jsonb_array_elements over a scope routed sift_col index reads no heap row it does not need:
-- 1. a granule whose array column holds no array (all rows absent or SQL NULL) has an empty layout, not one
--    the heap has to give again row by row;
-- 2. the rows of the other members of a kept granule leave the batch on the join key before their arrays or
--    heap rows are read: their malformed arrays are never read and raise nothing;
-- 3. a row of the scope whose array the index cannot hold is read from the heap alone, unless the WHERE leaves it out,
--    and a JSON null array raises the error of PostgreSQL, in a slab or a compacted granule of no array.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET sift.agg_force = on;

CREATE TABLE tenant_entities (
	tenant_id  int NOT NULL,
	entity_id  int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
-- tenant 1 holds the entities 1, 5, 9, ..., 57; entity 5 is also tenant 3's; a soft deleted pair is no pair
INSERT INTO tenant_entities SELECT 1 + ((e + 3) % 4), e, NULL FROM generate_series(1, 60) e;
INSERT INTO tenant_entities VALUES (3, 5, NULL), (1, 2, timestamptz '2025-01-01 00:00:00+00');
CREATE UNIQUE INDEX tenant_entities_active_pairs ON tenant_entities (tenant_id, entity_id) WHERE (deleted_at IS NULL);

CREATE TABLE events (
	id         int PRIMARY KEY,
	entity_id  int NOT NULL,
	kind_id    int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	metrics    jsonb,
	payload    jsonb
) WITH (autovacuum_enabled = false);
-- entities 41..60 have no items (absent key or NULL payload); of 1..40, tenant 1's have clean objects (a JSON
-- null score among them), the others a scalar, a non-numeric score or long arrays
INSERT INTO events
SELECT i, e, i % 5, date '2025-01-01' + (i % 30), NULL,
	jsonb_build_object('m_a', (i % 7)::float8),
	CASE WHEN e > 40 AND i % 3 = 0 THEN NULL
	     WHEN e > 40 THEN jsonb_build_object('note', 'n' || (i % 3))
	     WHEN e % 4 = 1 THEN jsonb_build_object('items', jsonb_build_array(
	         jsonb_build_object('category', 'c' || (i % 3), 'polarity', 'pos', 'score', (i % 10)::float8),
	         CASE WHEN i % 5 = 0 THEN jsonb_build_object('category', 'c9', 'score', NULL)
	              ELSE jsonb_build_object('category', 'c' || (i % 2), 'polarity', 'neg', 'score', 0.5) END))
	     WHEN e % 4 = 2 THEN jsonb_build_object('items', 42)
	     WHEN e % 4 = 3 THEN jsonb_build_object('items', jsonb_build_array(jsonb_build_object('category', 'cx', 'score', 'abc')))
	     ELSE jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('category', 'big', 'score', k)) FROM generate_series(1, 40 + i % 200) k)) END
FROM generate_series(1, 12000) i, LATERAL (SELECT 1 + (i % 60) AS e) x;

CREATE INDEX events_col ON events USING sift_col (id, entity_id, kind_id, event_date, deleted_at, metrics, payload)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, payload.items[]{category astext, polarity astext, score float8}',
      scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id) using tenant_entities_active_pairs max_multiplicity(3)');
VACUUM (FREEZE, ANALYZE) events, tenant_entities;

-- granules of no array and enough granules to route
SELECT (SELECT value ~ 'all_null x[0-9]+' FROM sift.index_choices('events_col') WHERE choice = 'encoding(payload.items[])') AS all_null_items,
       (SELECT count(*) FROM sift.parts('events_col') WHERE kind = 'immutable') > 0 AS compacted;

-- the plan, the rows and granules read again from the heap, and the same rows as PostgreSQL's own plan
CREATE FUNCTION pg_temp.reread_check(q text, OUT provider text, OUT routed boolean, OUT many_granules boolean, OUT rows_reread bigint, OUT grans_reread bigint, OUT same boolean)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	provider := coalesce(jsonb_path_query_first(p, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	routed := jsonb_path_exists(p, '$.**."Scope Route"');
	many_granules := (jsonb_path_query_first(p, '$.**."Scope Granules Total"') #>> '{}')::int >= 20;
	rows_reread := (jsonb_path_query_first(p, '$.**."Rows Reread From Heap"') #>> '{}')::bigint;
	grans_reread := coalesce((jsonb_path_query_first(p, '$.**."Granules"."Reread From Heap"') #>> '{}')::bigint, 0);
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	same := a IS NOT DISTINCT FROM b;
END $$;

\set q 'SELECT it->>''category'' AS category, count(*) AS n, sum((it->>''score'')::float8) AS score FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id CROSS JOIN LATERAL jsonb_array_elements(e.payload->''items'') it WHERE te.tenant_id = 1 AND te.deleted_at IS NULL AND e.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_absent 'SELECT count(*) AS n FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id CROSS JOIN LATERAL jsonb_array_elements(e.payload->''items'') it WHERE te.tenant_id = 1 AND te.deleted_at IS NULL AND e.entity_id > 40'

SELECT * FROM pg_temp.reread_check(:'q');
SELECT * FROM pg_temp.reread_check(:'q_absent');
:q;

-- a JSON null array of the scope raises as PostgreSQL does
INSERT INTO events VALUES (20001, 9, 0, date '2025-01-15', NULL, '{}', '{"items": null}');
:q;
SET sift.enable_agg = off;
:q;
RESET sift.enable_agg;
-- a WHERE on the columns of the row leaves it out before its array is read: it is not read from the heap, and raises nothing
SELECT * FROM pg_temp.reread_check(replace(:'q', 'e.deleted_at IS NULL', 'e.deleted_at IS NULL AND e.kind_id = 1'));
DELETE FROM events WHERE id = 20001;

-- one row of the scope whose array the index cannot hold is the only one read from the heap
INSERT INTO events VALUES (20002, 9, 0, date '2025-01-15', NULL, '{}', '{"items": [{"category": "c1", "score": 2}, "loose", [1]]}');
VACUUM (FREEZE, ANALYZE) events;
SELECT * FROM pg_temp.reread_check(:'q');
:q;
DELETE FROM events WHERE id = 20002;

-- a JSON null array in a compacted granule whose array column holds no array raises too
SELECT substring(value FROM 'all_null x([0-9]+)')::int AS empty_granules
FROM sift.index_choices('events_col') WHERE choice = 'encoding(payload.items[])' \gset
INSERT INTO events VALUES (20003, 45, 0, date '2025-01-15', NULL, '{}', '{"items": null}');
VACUUM (FREEZE, ANALYZE) events;
SELECT (SELECT substring(value FROM 'all_null x([0-9]+)')::int = :empty_granules + 1
        FROM sift.index_choices('events_col') WHERE choice = 'encoding(payload.items[])') AS new_all_null_granule,
       (SELECT count(*) FROM sift.parts('events_col') WHERE kind <> 'immutable') AS uncompacted;
:q;
SET sift.enable_agg = off;
:q;
RESET sift.enable_agg;

DROP TABLE events, tenant_entities;
DROP EXTENSION pg_sift_test;
