-- A two-level aggregate over a scope summary that lags its base prices the base rows the summary does not cover as
-- raw reads, as the executor reads them: the plan costs about what the same query costs without the summary, drops
-- back once maintenance refreshes it, and answers like PostgreSQL both ways.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE FUNCTION pg_temp.plan_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan;
	RETURN (plan -> 0 -> 'Plan' ->> 'Total Cost')::float8;
END $$;

CREATE FUNCTION pg_temp.parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text[]; b text[];
BEGIN
	EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

-- the cost of q with the summary, over the cost of q without it (the raw plan): near 1 when the summary covers few rows
CREATE FUNCTION pg_temp.cost_share(q text, summary regclass) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE with_summary float8; without float8;
BEGIN
	with_summary := pg_temp.plan_cost(q);
	BEGIN
		EXECUTE format('DROP INDEX %s', summary);
		without := pg_temp.plan_cost(q);
		RAISE EXCEPTION 'undo the drop';
	EXCEPTION WHEN raise_exception THEN
		NULL;
	END;
	RETURN with_summary / without;
END $$;

CREATE FUNCTION pg_temp.serves_summary(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
	RETURN jsonb_path_exists(plan, '$.** ? (@."Scope Source" == "Stored summary")');
END $$;

CREATE TABLE sc_groups (id serial PRIMARY KEY, group_id int NOT NULL, entity_id int NOT NULL);
CREATE UNIQUE INDEX sc_groups_pairs ON sc_groups (entity_id, group_id);
INSERT INTO sc_groups (group_id, entity_id) SELECT 1 + (e - 1) / 4, e FROM generate_series(1, 16) e;
CREATE TABLE sc_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = off);
CREATE FUNCTION pg_temp.add_facts(lo int, hi int) RETURNS void LANGUAGE sql AS $$
	INSERT INTO sc_facts SELECT g, 1 + g % 16, DATE '2025-01-01' + (g % 60),
		jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c' || (g % 3), 'val', (g % 10)::float8),
													  jsonb_build_object('cat', 'c' || ((g + 1) % 3), 'val', (g % 7)::float8)))
	FROM generate_series(lo, hi) g
$$;
SELECT pg_temp.add_facts(1, 2048);
VACUUM (FREEZE, ANALYZE) sc_facts, sc_groups;
CREATE INDEX sc_facts_col ON sc_facts USING sift_col (entity_id, event_date, id, doc)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', paths = 'doc.items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX sc_facts_scope ON sc_facts USING sift_scope (entity_id, event_date)
	WITH (base = 'sc_facts_col', pairs = 'sc_groups(entity_id, group_id) using sc_groups_pairs', measures = 'doc.items[].val: [3, 6]');
VACUUM ANALYZE sc_facts;

\set q 'SELECT count(*), round(avg(val)::numeric, 6) FROM (SELECT f.id, avg(it.val) AS val FROM sc_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->''items'') AS it(cat text, val float8) WHERE it.val IS NOT NULL AND f.entity_id IN (SELECT entity_id FROM sc_groups WHERE group_id = 2) GROUP BY f.id) s'

-- covered: the summary covers every base row
SELECT live_rows AS covered_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.serves_summary(:'q') AS serves_summary, pg_temp.cost_share(:'q', 'sc_facts_scope') < 0.2 AS cheap,
	pg_temp.parity(:'q') AS parity;

-- lagging: ten times the rows land in the base while the summary keeps its parts
ALTER INDEX sc_facts_scope SET (maintenance_enabled = off);
SELECT pg_temp.add_facts(2049, 22528);
ANALYZE sc_facts;
SELECT busy FROM sift.maintain('sc_facts_col');
SELECT live_rows AS covered_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.serves_summary(:'q') AS serves_summary, pg_temp.cost_share(:'q', 'sc_facts_scope') > 0.9 AS priced_raw,
	pg_temp.parity(:'q') AS parity;

-- refreshed: maintenance covers the new parts again
ALTER INDEX sc_facts_scope RESET (maintenance_enabled);
SELECT busy FROM sift.maintain('sc_facts_scope');
SELECT live_rows AS covered_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.serves_summary(:'q') AS serves_summary, pg_temp.cost_share(:'q', 'sc_facts_scope') < 0.2 AS cheap,
	pg_temp.parity(:'q') AS parity;

DROP TABLE sc_facts, sc_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
