-- A scope whose ledger still links the keys of its summary, as libraries before the covered base rows wrote it,
-- gets the base rows it covers from the next maintenance step without new rows in the base: the step reads only
-- metadata (no granule decoded, no rebuild), the plan prices the summary as stored again, and sift.check stays clean.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE FUNCTION pg_temp.scope_key_rows(regclass) RETURNS int8
	AS '$libdir/pg_sift', 'sift_test_derived_scope_key_rows' LANGUAGE C STRICT;
CREATE FUNCTION pg_temp.clear_meta_flags(regclass, int8, int8) RETURNS void
	AS '$libdir/pg_sift', 'sift_test_f2_clear_meta_flags' LANGUAGE C STRICT;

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

CREATE TABLE sc_groups (id serial PRIMARY KEY, group_id int NOT NULL, entity_id int NOT NULL);
CREATE UNIQUE INDEX sc_groups_pairs ON sc_groups (entity_id, group_id);
INSERT INTO sc_groups (group_id, entity_id) SELECT 1 + (e - 1) / 4, e FROM generate_series(1, 16) e;
CREATE TABLE sc_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = off);
INSERT INTO sc_facts SELECT g, 1 + g % 16, DATE '2025-01-01' + (g % 60),
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('cat', 'c' || (g % 3), 'val', (g % 10)::float8),
												  jsonb_build_object('cat', 'c' || ((g + 1) % 3), 'val', (g % 7)::float8)))
FROM generate_series(1, 2048) g;
VACUUM (FREEZE, ANALYZE) sc_facts, sc_groups;
CREATE INDEX sc_facts_col ON sc_facts USING sift_col (entity_id, event_date, id, doc)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid', paths = 'doc.items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX sc_facts_scope ON sc_facts USING sift_scope (entity_id, event_date)
	WITH (base = 'sc_facts_col', pairs = 'sc_groups(entity_id, group_id) using sc_groups_pairs', measures = 'doc.items[].val: [3, 6]');
VACUUM ANALYZE sc_facts;

\set q 'SELECT count(*), round(avg(val)::numeric, 6) FROM (SELECT f.id, avg(it.val) AS val FROM sc_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->''items'') AS it(cat text, val float8) WHERE it.val IS NOT NULL AND f.entity_id IN (SELECT entity_id FROM sc_groups WHERE group_id = 2) GROUP BY f.id) s'

SELECT live_rows AS covered_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.cost_share(:'q', 'sc_facts_scope') < 0.2 AS cheap;

-- the ledger as an older library left it: the keys of the summary, without the flag that names base rows
SELECT pg_temp.scope_key_rows('sc_facts_scope') AS key_rows;
SELECT pg_temp.clear_meta_flags('sc_facts_scope', 0, 1::int8 << 10);
SELECT live_rows AS key_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.cost_share(:'q', 'sc_facts_scope') > 0.9 AS priced_raw, pg_temp.parity(:'q') AS parity;
SELECT count(*) AS findings FROM sift.check('sc_facts_scope', true);

-- one maintenance step, no new rows: the figure comes from metadata alone
SELECT 1 FROM sift._test_f2_scope_build_stats(true), sift._test_f2_scope_refresh_stats(true);
SELECT busy FROM sift.maintain('sc_facts_scope');
SELECT granules, row_decodes, physical_granule_visits FROM sift._test_f2_scope_build_stats(true);
SELECT full_builds, decoded_rows_by_partition FROM sift._test_f2_scope_refresh_stats(true);
SELECT live_rows AS covered_rows FROM sift.status('sc_facts_scope');
SELECT pg_temp.cost_share(:'q', 'sc_facts_scope') < 0.2 AS cheap, pg_temp.parity(:'q') AS parity;
SELECT count(*) AS findings FROM sift.check('sc_facts_scope', true);

DROP TABLE sc_facts, sc_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
