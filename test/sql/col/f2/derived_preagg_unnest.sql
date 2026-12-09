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
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_preagg_unnest;
SET search_path = derived_preagg_unnest, public;

CREATE TABLE vendors (id int PRIMARY KEY, category text NOT NULL);
CREATE TABLE category_map (id int PRIMARY KEY, category text, kind text, subkind text, mapped_kind text NOT NULL, mapped_subkind text,
	UNIQUE (category, kind, subkind));
INSERT INTO vendors VALUES (1, 'retail'), (2, 'wholesale');
INSERT INTO category_map VALUES
	(1, 'retail', 'a', 'x', 'first', 'common'), (2, 'retail', 'b', 'y', 'first', 'common'),
	(3, 'wholesale', 'a', 'x', 'second', 'common'), (4, 'wholesale', 'b', 'y', 'second', 'other');
CREATE INDEX vendors_col ON vendors USING sift_col (id, category) WITH (track_changes = 'id');
CREATE INDEX category_map_col ON category_map USING sift_col (id, category, kind, subkind, mapped_kind, mapped_subkind)
	WITH (track_changes = 'id');

CREATE TABLE telemetry (id int PRIMARY KEY, vendor_id int, metrics jsonb, events jsonb) WITH (autovacuum_enabled = off);
INSERT INTO telemetry
SELECT i, 1 + i % 2,
	CASE i % 19 WHEN 0 THEN NULL WHEN 1 THEN '{}' ELSE jsonb_build_object('rate', i % 11, 'score', i % 7 + 4) END,
	CASE i % 13 WHEN 0 THEN NULL WHEN 1 THEN '{"items":[]}'
	ELSE CASE WHEN i % 5 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END
	|| jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object('kind', 'a', 'subkind', 'x', 'status', 'open', 'score', i % 11),
		jsonb_build_object('kind', 'b', 'subkind', 'y', 'status', 'open', 'score', (i + 4) % 11),
		jsonb_build_object('kind', 'a', 'subkind', 'x', 'status', 'open', 'score', (i + 2) % 11),
		jsonb_build_object('kind', 'b', 'subkind', 'y', 'status', 'closed', 'score', i % 7 + 4))) END
FROM generate_series(1, 8400) i;
VACUUM (FREEZE, ANALYZE) telemetry, vendors, category_map;
CREATE INDEX telemetry_col ON telemetry USING sift_col (id, vendor_id, metrics, events)
	WITH (key_order = 'id', preagg = 'off', paths = 'metrics.* float8, events.mapped astext, events.items[]{kind astext, subkind astext, status astext, score float8}');

DO $$
DECLARE detail text;
BEGIN
	BEGIN
		CREATE INDEX telemetry_missing ON telemetry USING sift_preagg (vendor_id)
			WITH (unnest = 'events.missing', dims = 'kind', measures = 'count(*)');
	EXCEPTION WHEN OTHERS THEN
		GET STACKED DIAGNOSTICS detail = PG_EXCEPTION_DETAIL;
		IF concat_ws(' ', SQLERRM, detail) ~ '(path|shred|cover)' AND concat_ws(' ', SQLERRM, detail) LIKE '%events%.missing%' THEN
			RETURN;
		END IF;
		RAISE;
	END;
	RAISE EXCEPTION 'sift_preagg accepted an unshredded path';
END $$;
\echo rejected unshredded path

CREATE INDEX telemetry_map ON telemetry USING sift_preagg (vendor_id)
	WITH (unnest = 'metrics.*', granularity = 'granule', measures = 'avg(value), buckets(value, 6.0, 8.0)');
CREATE INDEX telemetry_items ON telemetry USING sift_preagg (vendor_id)
	WITH (unnest = 'events.items', granularity = 'granule', dims = 'mapped_kind, mapped_subkind, status',
		measures = 'avg(score), buckets(score, 6.0, 8.0), per_fact',
		list_lookup = 'vendor_id -> vendors(id, category) | category_map(category, kind=kind, subkind=subkind) -> (mapped_kind, mapped_subkind) bypass events.mapped');

SELECT $$SELECT t.vendor_id, m.key, count(*), round(avg(m.value::float8)::numeric, 8),
	count(*) FILTER (WHERE m.value::float8 < 6),
	count(*) FILTER (WHERE m.value::float8 >= 6) - count(*) FILTER (WHERE m.value::float8 >= 8),
	count(*) FILTER (WHERE m.value::float8 >= 8)
FROM telemetry t CROSS JOIN LATERAL jsonb_each_text(t.metrics) m
GROUP BY 1, 2$$ AS map_q,
$$WITH mapped AS NOT MATERIALIZED (
	SELECT t.id, t.vendor_id, m.kind AS mapped_kind, m.subkind AS mapped_subkind, m.status, m.score
	FROM telemetry t JOIN vendors v ON v.id = t.vendor_id
	JOIN LATERAL (
		SELECT CASE WHEN jsonb_exists(t.events, 'mapped') THEN i.kind ELSE cm.mapped_kind END AS kind,
			CASE WHEN jsonb_exists(t.events, 'mapped') THEN i.subkind ELSE cm.mapped_subkind END AS subkind,
			i.status, i.score
		FROM LATERAL (
			SELECT it.kind, it.subkind, it.status, it.score
			FROM jsonb_to_recordset(t.events->'items') AS it(kind text, subkind text, status text, score float8)
			WHERE it.score IS NOT NULL
		) i
		LEFT JOIN LATERAL (
			SELECT mapped_kind, mapped_subkind FROM category_map
			WHERE category = v.category AND kind = i.kind AND subkind = i.subkind AND NOT jsonb_exists(t.events, 'mapped')
			LIMIT 1
		) cm ON true
	) m ON true
	WHERE m.kind IS NOT NULL
		AND m.subkind IS NOT NULL
)
SELECT vendor_id, mapped_kind, mapped_subkind, status, count(DISTINCT id), round(avg(score)::numeric, 8),
	count(*) FILTER (WHERE score < 6), count(*) FILTER (WHERE score >= 6 AND score < 8),
	count(*) FILTER (WHERE score >= 8)
FROM (
	SELECT id, vendor_id, mapped_kind, mapped_subkind, status, avg(score) AS score
	FROM mapped GROUP BY 1, 2, 3, 4, 5
) facts GROUP BY 1, 2, 3, 4$$ AS items_q \gset

SELECT pg_temp.derived_same(:'map_q') AS map_same, pg_temp.derived_same(:'items_q') AS items_same \gset
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'map rollup', :'map_same'::bool, pg_stat_get_numscans('telemetry_map'::regclass) > 0;
SELECT 'mapped array rollup', :'items_same'::bool, pg_stat_get_numscans('telemetry_items'::regclass) > 0;
SELECT 'storage integrity', pg_temp.derived_clean('telemetry_col', 'telemetry_map', 'telemetry_items');
DROP TABLE telemetry, category_map, vendors;
DROP SCHEMA derived_preagg_unnest;
DROP EXTENSION pg_sift;
