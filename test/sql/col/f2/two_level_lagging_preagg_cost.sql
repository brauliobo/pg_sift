-- A two-level aggregate over a derived preaggregate that lags its base prices the parts the preaggregate does not
-- link as raw reads, as the executor reads them: the plan costs about what the same query costs without the
-- preaggregate, drops back once maintenance links the new parts, and answers like PostgreSQL both ways.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE FUNCTION pg_temp.plan_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan;
	RETURN (plan -> 0 -> 'Plan' ->> 'Total Cost')::float8;
END $$;

CREATE FUNCTION pg_temp.stored_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
	RETURN coalesce((jsonb_path_query_first(plan, '$.**."Pre-Aggregated Granules"') #>> '{}')::int, 0);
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

-- the cost of q with the derived index, over the cost of q without it (the raw plan): near 1 when the index links few rows
CREATE FUNCTION pg_temp.cost_share(q text, derived regclass) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE with_index float8; without float8;
BEGIN
	with_index := pg_temp.plan_cost(q);
	BEGIN
		EXECUTE format('DROP INDEX %s', derived);
		without := pg_temp.plan_cost(q);
		RAISE EXCEPTION 'undo the drop';
	EXCEPTION WHEN raise_exception THEN
		NULL;
	END;
	RETURN with_index / without;
END $$;

CREATE TABLE lag_facts (id int PRIMARY KEY, bucket_id int NOT NULL, event_date date NOT NULL, items jsonb NOT NULL)
	WITH (autovacuum_enabled = off);
CREATE FUNCTION pg_temp.add_facts(lo int, hi int) RETURNS void LANGUAGE sql AS $$
	INSERT INTO lag_facts SELECT g, g % 4, DATE '2025-01-01' + (g % 60),
		jsonb_build_array(jsonb_build_object('kind', 'a' || (g % 4), 'val', (g % 10)::float8),
						  jsonb_build_object('kind', 'b', 'val', (g % 7)::float8))
	FROM generate_series(lo, hi) g
$$;
SELECT pg_temp.add_facts(1, 2048);
CREATE INDEX lag_facts_col ON lag_facts USING sift_col (id, bucket_id, event_date, items)
	WITH (key_order = 'bucket_id, event_date', paths = 'items[]{kind astext, val float8}', preagg = 'off');
CREATE INDEX lag_facts_kinds ON lag_facts USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
	WITH (unnest = 'items', dims = 'kind', measures = 'avg(val), count(val), per_fact', granularity = 'granule');
VACUUM ANALYZE lag_facts;

SELECT $$SELECT month, kind, round(avg(v)::numeric, 4), sum(n), count(*)
	FROM (SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS month, it.kind, avg(it.val) AS v, count(it.val) AS n
		  FROM lag_facts f, LATERAL jsonb_to_recordset(f.items) AS it(kind text, val float8)
		  WHERE it.val IS NOT NULL GROUP BY 1, 2, 3) s
	GROUP BY 1, 2$$ AS q \gset

-- linked: every granule answers from the preaggregate, far below the raw plan
SELECT pg_temp.stored_granules(:'q') AS stored, pg_temp.cost_share(:'q', 'lag_facts_kinds') < 0.8 AS cheap, pg_temp.parity(:'q') AS parity;

-- ten times the facts land while the preaggregate keeps no maintenance: its 4 granules answer, the 40 new ones are raw
ALTER INDEX lag_facts_kinds SET (maintenance_enabled = off);
SELECT pg_temp.add_facts(2049, 22528);
ANALYZE lag_facts;
SELECT busy FROM sift.maintain('lag_facts_col');
SELECT pg_temp.stored_granules(:'q') AS stored, pg_temp.cost_share(:'q', 'lag_facts_kinds') > 0.9 AS priced_raw, pg_temp.parity(:'q') AS parity;

-- maintenance links the new parts again: the plan is cheap again
ALTER INDEX lag_facts_kinds RESET (maintenance_enabled);
SELECT busy FROM sift.maintain('lag_facts_kinds');
SELECT pg_temp.stored_granules(:'q') AS stored, pg_temp.cost_share(:'q', 'lag_facts_kinds') < 0.8 AS cheap, pg_temp.parity(:'q') AS parity;

-- the same over a list preaggregate that maps its elements through lookup tables
CREATE TABLE lk_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE lk_map (id int PRIMARY KEY, etype text NOT NULL, cat text NOT NULL, sub text NOT NULL, mapped_cat text, mapped_sub text, scope_ids int[]);
CREATE TABLE lk_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = off);
CREATE INDEX lk_entities_journal ON lk_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX lk_map_journal ON lk_map USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX lk_map_key ON lk_map (etype, cat, sub);
INSERT INTO lk_entities SELECT g, 't' || (g % 2) FROM generate_series(1, 4) g;
INSERT INTO lk_map SELECT g, 't' || (g % 2), 'c' || (g / 2), 's0', 'mc' || (g % 3), 'ms', '{}' FROM generate_series(0, 7) g;
CREATE FUNCTION pg_temp.add_docs(lo int, hi int) RETURNS void LANGUAGE sql AS $$
	INSERT INTO lk_facts SELECT g, 1 + g % 4, DATE '2025-01-01' + (g % 60),
		jsonb_build_object('items', jsonb_build_array(
			jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's0', 'score', (g % 5) + 1.0),
			jsonb_build_object('cat', 'other', 'sub', 's0', 'score', 2.0)))
	FROM generate_series(lo, hi) g
$$;
SELECT pg_temp.add_docs(1, 2048);
VACUUM (FREEZE, ANALYZE) lk_entities, lk_map, lk_facts;
CREATE INDEX lk_facts_col ON lk_facts USING sift_col (id, entity_id, event_date, doc)
	WITH (key_order = 'entity_id, event_date', paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}', preagg = 'off');
SELECT $$entity_id -> lk_entities(entity_id, etype) | lk_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX lk_facts_mapped ON lk_facts USING sift_preagg (entity_id)
	WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub', measures = 'avg(score), count(score), per_fact',
		  granularity = 'granule', list_lookup = :'lookup');
ANALYZE lk_facts;

SELECT $$WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, m.cat, m.sub, m.score
	FROM lk_facts f
	JOIN lk_entities e ON e.entity_id = f.entity_id
	JOIN LATERAL (
		SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE lm.mapped_cat END AS cat,
			   CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_sub ELSE lm.mapped_sub END AS sub, it.score
		FROM LATERAL (SELECT cat AS src_cat, sub AS src_sub, score
					  FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, score float8)
					  WHERE it.score IS NOT NULL) it
		LEFT JOIN LATERAL (SELECT mapped_cat, mapped_sub FROM lk_map
						   WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
							 AND lk_map.etype = e.etype AND lk_map.cat = it.src_cat AND lk_map.sub = it.src_sub
							 AND NOT jsonb_exists(f.doc, 'mapped')
						   LIMIT 1) lm ON true
	) m ON true
	WHERE m.cat IS NOT NULL)
SELECT a.entity_id, a.cat, a.sub, round(avg(a.score)::numeric, 6), count(*)
FROM (SELECT id, entity_id, cat, sub, avg(score) AS score FROM items GROUP BY id, entity_id, cat, sub) a
GROUP BY 1, 2, 3$$ AS lq \gset

SELECT pg_temp.stored_granules(:'lq') AS stored, pg_temp.cost_share(:'lq', 'lk_facts_mapped') < 0.8 AS cheap, pg_temp.parity(:'lq') AS parity;
ALTER INDEX lk_facts_mapped SET (maintenance_enabled = off);
SELECT pg_temp.add_docs(2049, 22528);
ANALYZE lk_facts;
SELECT busy FROM sift.maintain('lk_facts_col');
SELECT pg_temp.stored_granules(:'lq') AS stored, pg_temp.cost_share(:'lq', 'lk_facts_mapped') > 0.9 AS priced_raw, pg_temp.parity(:'lq') AS parity;
ALTER INDEX lk_facts_mapped RESET (maintenance_enabled);
SELECT busy FROM sift.maintain('lk_facts_mapped');
SELECT pg_temp.stored_granules(:'lq') AS stored, pg_temp.cost_share(:'lq', 'lk_facts_mapped') < 0.8 AS cheap, pg_temp.parity(:'lq') AS parity;

DROP TABLE lag_facts, lk_facts, lk_map, lk_entities;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
