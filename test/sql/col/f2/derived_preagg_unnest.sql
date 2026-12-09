\pset format unaligned
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (id int, vendor int, metrics jsonb, items jsonb);
INSERT INTO events
SELECT i, i % 4, jsonb_build_object('amount', i % 10, 'rating', i % 5),
       jsonb_build_array(jsonb_build_object('kind', 'item', 'score', i % 10))
FROM generate_series(1, 16000) i;
CREATE INDEX events_base ON events USING sift_col (id, vendor, metrics, items)
WITH (preagg = 'off', paths = 'metrics.* float8, items[]{kind text, score float8}');
VACUUM (FREEZE, ANALYZE) events;

CREATE INDEX events_map ON events USING sift_preagg (vendor)
WITH (unnest = 'metrics.*', measures = 'avg(value), buckets(value, 4, 8)', granularity = 'granule');
CREATE INDEX events_list ON events USING sift_preagg (vendor)
WITH (unnest = 'items[]', dims = 'kind', measures = 'avg(score), buckets(score, 4, 8), per_fact', granularity = 'granule');
SELECT relation, state, live_rows > 0 AS populated FROM sift.status()
WHERE relation IN ('events_map'::regclass, 'events_list'::regclass) ORDER BY relation::text;
SELECT count(*) AS problems FROM sift.check('events_map');
SELECT count(*) AS problems FROM sift.check('events_list');
DO $$
BEGIN
	EXECUTE $sql$CREATE INDEX events_missing ON events USING sift_preagg (vendor)
		WITH (unnest = 'metrics.missing', measures = 'avg(value)')$sql$;
	RAISE EXCEPTION 'missing shredded path was accepted';
EXCEPTION WHEN invalid_object_definition THEN
	NULL;
END $$;

CREATE FUNCTION element_summary(q text, OUT parity bool, OUT stored bool)
LANGUAGE plpgsql AS $$
DECLARE
	native text;
	accel text;
	plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	stored := coalesce((jsonb_path_query_first(plan, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint > 0, false);
	EXECUTE 'SELECT string_agg(t::text, '','' ORDER BY t::text) FROM (' || q || ') t' INTO accel;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(t::text, '','' ORDER BY t::text) FROM (' || q || ') t' INTO native;
	SET LOCAL sift.enable_agg = on;
	parity := accel IS NOT DISTINCT FROM native;
END $$;
SELECT * FROM element_summary($q$SELECT m.key, count(*), sum(m.value::float8), count(*) FILTER (WHERE m.value::float8 >= 8)
	FROM events e, jsonb_each_text(e.metrics) m GROUP BY 1$q$);
SELECT * FROM element_summary($q$SELECT i.kind, count(*), sum(i.score), count(*) FILTER (WHERE i.score >= 8)
	FROM events e, jsonb_to_recordset(e.items) i(kind text, score float8) GROUP BY 1$q$);

DROP FUNCTION element_summary(text);
DROP TABLE events;
DROP EXTENSION pg_sift;
