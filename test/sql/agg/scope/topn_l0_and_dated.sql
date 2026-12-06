-- The newest live rows of a tenant (ORDER BY a nullable date DESC, id DESC LIMIT n, deleted facts and pairs left out, the pairs unique only while live) from the ring of the scope summary
-- while rows wait in the write buffers; the join answers once a row has no date or the rows the summary lacks pass the overlay limit, and then a columnar scan of the index is the join that answers
-- (Scope Fallback says why). With a date bound the ring answers down to the bound, over the Top-N scan of the join routed by the scope key, and a join on a computed key is the lookup
-- node's Top-N. Every answer equals the heap's, row for row.
\set ON_ERROR_STOP on
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;
-- small granules, so that the scope route of a tenant of few entities has granules to leave out
SET sift.test_limits = 'f2_granule_rows=1024';

CREATE TABLE tenant_entities (tenant_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
INSERT INTO tenant_entities SELECT 1 + e % 20, e, NULL FROM generate_series(1, 400) e;
INSERT INTO tenant_entities SELECT 21, e, NULL FROM generate_series(7, 400, 97) e;
INSERT INTO tenant_entities SELECT 22, e, TIMESTAMP '2025-01-01' FROM generate_series(1, 400, 13) e;
CREATE UNIQUE INDEX tenant_entities_active_pairs ON tenant_entities (tenant_id, entity_id) WHERE (deleted_at IS NULL);
CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, kind_id int NOT NULL, event_date date, deleted_at timestamp, metrics jsonb, payload text);
INSERT INTO events SELECT g, 1 + (g - 1) / 120, g % 9, DATE '2023-01-01' + (g * 7) % 900, CASE WHEN g % 17 = 0 THEN TIMESTAMP '2025-06-01' END, jsonb_build_object('v', g % 100), 'p' || g
FROM generate_series(1, 48000) g;
CREATE INDEX CONCURRENTLY events_scope ON events USING sift_col (id, entity_id, kind_id, event_date, deleted_at)
	WITH (key_order = 'entity_id, event_date', scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id) using tenant_entities_active_pairs max_multiplicity(3)');
VACUUM (ANALYZE) events;
ANALYZE tenant_entities;

CREATE FUNCTION pg_temp.newest(tenant int, since date DEFAULT NULL) RETURNS text LANGUAGE sql AS $$
	SELECT 'SELECT e.id, e.event_date FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id WHERE te.tenant_id = ' || tenant ||
		' AND te.deleted_at IS NULL AND e.deleted_at IS NULL' || coalesce(' AND e.event_date >= ' || quote_literal(since), '') || ' ORDER BY e.event_date DESC, e.id DESC LIMIT 20'
$$;

-- The nodes of the plan and what the scope did, without costs, timings or counts
CREATE FUNCTION pg_temp.plan_of(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF line ~ '(->|^ *Limit|Scope Source|Scope Fallback|Scope Route)' AND line !~ 'Index Scan|Bitmap|Seq Scan' THEN
			RETURN NEXT regexp_replace(line, ' \((actual|never).*$', '');
		END IF;
	END LOOP;
END $$;

-- The rows of the statement, then those of the heap with no Sift plan, the same row for row
CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual text; expected text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, '','') FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.agg_scope = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'SELECT string_agg(r::text, '','') FROM (' || q || ') r' INTO expected;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

-- The granules the scope route of the plan keeps, fewer than the index holds
CREATE FUNCTION pg_temp.route_prunes(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; kept int; total int;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		kept := coalesce(substring(line FROM 'Scope Granules Kept: (\d+)')::int, kept);
		total := coalesce(substring(line FROM 'Scope Granules Total: (\d+)')::int, total);
	END LOOP;
	RETURN kept < total;
END $$;

CREATE FUNCTION pg_temp.all_same() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FILTER (WHERE NOT pg_temp.same(pg_temp.newest(t))) FROM generate_series(1, 22) t
$$;

-- A1-L0: live rows in the write buffers, some deleted, many tied on a date (id DESC decides); the ring and the buffered rows answer
INSERT INTO events VALUES (90001, 4, 1, DATE '2026-01-01', NULL, NULL, 'l0');
INSERT INTO events VALUES (90002, 24, 1, DATE '2026-01-01', NULL, NULL, 'l0');
INSERT INTO events VALUES (90003, 44, 1, DATE '2026-01-01', TIMESTAMP '2026-01-02', NULL, 'l0');
INSERT INTO events SELECT 90100 + g, 4 + 20 * (g % 20), 2, DATE '2026-01-01' - g % 3, CASE WHEN g % 4 = 0 THEN TIMESTAMP '2026-01-02' END, NULL, 'l0'
FROM generate_series(1, 60) g;
SELECT * FROM pg_temp.plan_of(pg_temp.newest(5));
SELECT pg_temp.all_same() AS mismatches;

-- A1-fallback: a live row with no date sorts first; the columnar Top-N of the join answers
INSERT INTO events VALUES (90500, 46, 1, NULL, NULL, NULL, 'nodate');
SELECT * FROM pg_temp.plan_of(pg_temp.newest(7));
SELECT pg_temp.all_same() AS mismatches;

-- A1-fallback: more rows the summary lacks tie at the cut of the key than the overlay keeps
INSERT INTO events SELECT 100000 + g, 8 + 20 * (g % 20), 3, DATE '2026-02-01', NULL, NULL, 'burst' FROM generate_series(1, 5000) g;
SELECT * FROM pg_temp.plan_of(pg_temp.newest(9));
SELECT pg_temp.all_same() AS mismatches;

-- A2-dated: a bound on the date reads the ring of the summary down to the bound; the Top-N scan of the join, routed by the tenant, is the child that answers when the ring cannot
SELECT * FROM pg_temp.plan_of(pg_temp.newest(21, DATE '2025-01-01'));
SELECT pg_temp.route_prunes(pg_temp.newest(21, DATE '2025-01-01')) AS route_prunes;
SELECT t, pg_temp.same(pg_temp.newest(t, DATE '2025-01-01')) AS same FROM unnest(ARRAY[1, 6, 21, 22]) t;

-- A2-unique: a fact key the join computes takes the lookup node, which keeps a fact row only for a pair that is unique: the live pairs are, by a partial unique index whose tenant column
-- the statement fixes
SELECT replace(pg_temp.newest(21, DATE '2025-01-01'), '= e.entity_id', '= e.entity_id + 0') AS expr_sql \gset
SELECT * FROM pg_temp.plan_of(:'expr_sql');
SELECT pg_temp.same(:'expr_sql') AS same;

-- Each tenant of a list again, the newest rows of each read on a rescan of the inner plan
SELECT pg_temp.same('SELECT t, x.id FROM unnest(ARRAY[5, 7, 9, 21]) t, LATERAL (SELECT e.id FROM events e JOIN tenant_entities te ON te.entity_id = e.entity_id '
	|| 'WHERE te.tenant_id = t AND te.deleted_at IS NULL AND e.deleted_at IS NULL ORDER BY e.event_date DESC, e.id DESC LIMIT 5) x') AS lateral_same;

DROP TABLE events, tenant_entities;
