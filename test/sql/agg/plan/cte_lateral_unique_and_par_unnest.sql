-- Plans the aggregate scan takes over shared CTEs, lookups and unnests, each with the rows of PostgreSQL's own plan:
-- - a tenant-key CTE several blocks read is inline in each of them, also when the shared CTE beside it stays one copy; MATERIALIZED keeps it one copy;
-- - a LEFT JOIN LATERAL (.. ORDER BY .. LIMIT 1) lookup of a table by its key is a lookup join, NULL for the rows without a match;
-- - a unique index on an expression proves a join on that expression matches one row: the best rows join it in the ordered scan;
-- - a parallel scan unnests the rows and joins them to their lookup tables, inner and left, as the serial scan and PostgreSQL do.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (id int, entity_id int, k text, amount int, items jsonb) WITH (autovacuum_enabled = off);
INSERT INTO events
SELECT i, i % 2000, CASE WHEN i % 301 = 0 THEN NULL ELSE 'K' || (i % 300) END, i % 1000,
	(SELECT jsonb_agg(jsonb_build_object('category', (ARRAY['a', 'b', 'c', 'd'])[1 + (i + n) % 4], 'qty', 1 + (i + n) % 5)) FROM generate_series(1, 1 + i % 4) n)
FROM generate_series(1, 48000) i;
CREATE TABLE events_heap (LIKE events) WITH (autovacuum_enabled = off);
INSERT INTO events_heap SELECT * FROM events;
CREATE INDEX events_col ON events USING sift_col (entity_id, id, k, amount, items) WITH (paths = 'items[]{category text, qty int4}');
CREATE TABLE tenant_entities (tenant_id int, entity_id int, deleted_at timestamptz);
INSERT INTO tenant_entities SELECT x % 50, x, CASE WHEN x % 7 = 0 THEN TIMESTAMPTZ '2024-01-01 00:00+00' END FROM generate_series(0, 1999) x;
CREATE INDEX tenant_entities_tenant ON tenant_entities (tenant_id);
CREATE TABLE lookup_map (code text, label text);
INSERT INTO lookup_map SELECT 'k' || x, 'l' || (x % 17) FROM generate_series(0, 249) x;
CREATE UNIQUE INDEX lookup_map_lower ON lookup_map (lower(code));
CREATE TABLE lookup_hist (k text NOT NULL, ver int NOT NULL, label text);
INSERT INTO lookup_hist SELECT 'K' || x, v, 'h' || x || '_' || v FROM generate_series(0, 249) x, generate_series(1, 3) v;
CREATE UNIQUE INDEX lookup_hist_key ON lookup_hist (k, ver);
CREATE TABLE tenants (id int PRIMARY KEY, kind text);
INSERT INTO tenants SELECT i, (ARRAY['x', 'y', 'z'])[1 + i % 3] FROM generate_series(0, 1799) i;
VACUUM (FREEZE, ANALYZE) events, events_heap, tenant_entities, lookup_map, lookup_hist, tenants;

-- the lines of the plan that name a node, a lookup join or a CTE; an InitPlan without its number (PostgreSQL 19 numbers them by kind: expr_1)
CREATE FUNCTION cl_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE
	l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ '(Custom Scan|CTE |InitPlan|Lookup Joins|Gather|Seq Scan|Nested Loop|Hash)' AND l !~ '(Hash Cond|Recheck Cond|Filter)' THEN
			RETURN NEXT regexp_replace(l, 'InitPlan [a-z_]*[0-9]+', 'InitPlan');
		END IF;
	END LOOP;
END $$;

-- the plan of q as it ran
CREATE FUNCTION cl_plan_run(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q;
END $$;

-- the rows of q on the index and on its heap twin (%s is the fact table), the same with the aggregate scan off, and whether all three agree
CREATE FUNCTION cl_same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	scan text;
	heap text;
	native text;
BEGIN
	EXECUTE format('SELECT coalesce(array_agg(x ORDER BY x::text)::text, '''') FROM (%s) x', format(q, 'events')) INTO scan;
	EXECUTE format('SELECT coalesce(array_agg(x ORDER BY x::text)::text, '''') FROM (%s) x', format(q, 'events_heap')) INTO heap;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT coalesce(array_agg(x ORDER BY x::text)::text, '''') FROM (%s) x', format(q, 'events')) INTO native;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN scan = heap AND scan = native;
END $$;

-- the tenant keys inline in both readers while the shared grouped CTE stays one copy
SELECT cl_plan($$WITH scope_keys AS (SELECT entity_id FROM tenant_entities WHERE tenant_id = 3 AND deleted_at IS NULL),
	a AS (SELECT entity_id, sum(amount) s FROM events WHERE entity_id IN (SELECT entity_id FROM scope_keys) GROUP BY 1)
	SELECT (SELECT count(*) FROM a), (SELECT max(s) FROM a), (SELECT count(*) FROM events WHERE entity_id IN (SELECT entity_id FROM scope_keys))$$);
SELECT cl_same($$WITH scope_keys AS (SELECT entity_id FROM tenant_entities WHERE tenant_id = 3 AND deleted_at IS NULL),
	a AS (SELECT entity_id, sum(amount) s FROM %1$s WHERE entity_id IN (SELECT entity_id FROM scope_keys) GROUP BY 1)
	SELECT (SELECT count(*) FROM a) c, (SELECT max(s) FROM a) m, (SELECT count(*) FROM %1$s WHERE entity_id IN (SELECT entity_id FROM scope_keys)) n$$) AS same;
-- MATERIALIZED keeps the tenant keys one copy
SELECT cl_plan($$WITH scope_keys AS MATERIALIZED (SELECT entity_id FROM tenant_entities WHERE tenant_id = 3 AND deleted_at IS NULL),
	a AS (SELECT entity_id, sum(amount) s FROM events WHERE entity_id IN (SELECT entity_id FROM scope_keys) GROUP BY 1)
	SELECT (SELECT count(*) FROM a), (SELECT max(s) FROM a), (SELECT count(*) FROM events WHERE entity_id IN (SELECT entity_id FROM scope_keys))$$);

-- the latest version of each key, NULL for the keys the table does not have
SELECT cl_plan($$SELECT lm.label, count(*) FROM events e LEFT JOIN LATERAL (SELECT h.label FROM lookup_hist h WHERE h.k = e.k ORDER BY h.ver DESC LIMIT 1) lm ON true
	GROUP BY 1$$);
SELECT cl_same($$SELECT lm.label, count(*) FROM %s e LEFT JOIN LATERAL (SELECT h.label FROM lookup_hist h WHERE h.k = e.k ORDER BY h.ver DESC LIMIT 1) lm ON true
	GROUP BY 1$$) AS same;

-- lower(code) is unique: the best rows join it once each
SELECT cl_plan($$SELECT e.id, m.label FROM events e LEFT JOIN lookup_map m ON lower(m.code) = lower(e.k) ORDER BY e.amount DESC, e.id LIMIT 5$$);
SELECT e.id, m.label FROM events e LEFT JOIN lookup_map m ON lower(m.code) = lower(e.k) ORDER BY e.amount DESC, e.id LIMIT 5;
SELECT cl_same($$SELECT e.id, m.label FROM %s e LEFT JOIN lookup_map m ON lower(m.code) = lower(e.k) ORDER BY e.amount DESC, e.id LIMIT 5$$) AS same;
-- a plain index on the expression proves nothing
BEGIN;
DROP INDEX lookup_map_lower;
CREATE INDEX lookup_map_lower_any ON lookup_map (lower(code));
SELECT cl_plan($$SELECT e.id, m.label FROM events e LEFT JOIN lookup_map m ON lower(m.code) = lower(e.k) ORDER BY e.amount DESC, e.id LIMIT 5$$);
ROLLBACK;

-- the unnested items joined to their tenant, inner and left (entities 1800 to 1999 have none), in parallel
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 4;
SELECT cl_plan($$SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM events e LEFT JOIN tenants t ON t.id = e.entity_id,
	jsonb_array_elements(e.items) it GROUP BY 1, 2$$);
SELECT j, cl_same(format($$SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM %%s e %s JOIN tenants t ON t.id = e.entity_id,
	jsonb_array_elements(e.items) it GROUP BY 1, 2$$, j)) AS same
FROM unnest(ARRAY['LEFT', 'INNER']) j;
-- the parallel scan launches its workers and answers as the serial scan and the heap twin
SELECT count(*) > 0 AS launched FROM cl_plan_run($$SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM events e LEFT JOIN tenants t ON t.id = e.entity_id,
	jsonb_array_elements(e.items) it GROUP BY 1, 2$$) l WHERE l ~ 'Workers Launched: [1-9]';
SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM events e LEFT JOIN tenants t ON t.id = e.entity_id, jsonb_array_elements(e.items) it
GROUP BY 1, 2 ORDER BY 1, 2;
SET max_parallel_workers_per_gather = 0;
SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM events e LEFT JOIN tenants t ON t.id = e.entity_id, jsonb_array_elements(e.items) it
GROUP BY 1, 2 ORDER BY 1, 2;
SELECT t.kind, it->>'category' c, count(*), sum((it->>'qty')::int) FROM events_heap e LEFT JOIN tenants t ON t.id = e.entity_id, jsonb_array_elements(e.items) it
GROUP BY 1, 2 ORDER BY 1, 2;

DROP TABLE events, events_heap, tenant_entities, lookup_map, lookup_hist, tenants;
DROP FUNCTION cl_plan(text), cl_plan_run(text), cl_same(text);
