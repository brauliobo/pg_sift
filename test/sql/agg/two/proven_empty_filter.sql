-- A two-level aggregate over an unnest answers nothing when its filter on the table is proven to match no row, as
-- PostgreSQL does, whether the stored summary of the index would serve the unfiltered query or not.
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE empty_filter_events (id int PRIMARY KEY, tenant int NOT NULL, region int NOT NULL, label text NOT NULL,
    items jsonb NOT NULL);
INSERT INTO empty_filter_events
SELECT g, (g % 4) + 1, (g % 3) + 1, 'l' || (g % 5),
       jsonb_build_array(jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8))
FROM generate_series(1, 512) g;
CREATE INDEX empty_filter_col ON empty_filter_events USING sift_col (id, tenant, region, label, items)
    WITH (key_order = 'tenant, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX empty_filter_summary ON empty_filter_events USING sift_preagg (tenant, region, label)
    WITH (base = 'empty_filter_col', unnest = 'items', dims = 'cat', measures = 'avg(val), count(val), per_fact',
          granularity = 'granule');
VACUUM ANALYZE empty_filter_events;
SET enable_seqscan = off;

\set head 'SELECT region, cat, round(avg(f_avg)::numeric, 6) AS average, count(*) AS events FROM (SELECT f.id, f.region, e->>''cat'' AS cat, avg((e->>''val'')::float8) AS f_avg FROM empty_filter_events f, LATERAL jsonb_array_elements(f.items) e'
\set tail 'GROUP BY f.id, f.region, e->>''cat'') s GROUP BY 1, 2 ORDER BY 1, 2'

CREATE FUNCTION pg_temp.provider(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan;
    RETURN jsonb_path_query_first(plan, '$.**."Custom Plan Provider"') #>> '{}';
END $$;

CREATE FUNCTION pg_temp.from_summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ', FORMAT JSON) ' || q INTO plan;
    RETURN (jsonb_path_query_first(plan, '$.**.Sift.Granules."Answered From Stored Aggregates"') #>> '{}')::int > 0;
END $$;

-- The stored summary answers the unfiltered query.
\set q :head ' ' :tail
SELECT pg_temp.from_summary(:'q');
:q;

\set q :head ' WHERE f.region = ANY ((SELECT ARRAY[]::int[])::int[]) ' :tail
SELECT pg_temp.provider(:'q');
:q;
\set q :head ' WHERE f.id = ANY ((SELECT ARRAY[]::int[])::int[]) ' :tail
SELECT pg_temp.provider(:'q');
:q;
\set q :head ' WHERE f.label = ANY ((SELECT ARRAY[]::text[])::text[]) ' :tail
SELECT pg_temp.provider(:'q');
:q;

DROP TABLE empty_filter_events;
DROP EXTENSION pg_sift;
