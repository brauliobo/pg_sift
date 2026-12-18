\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '64MB';
\set rows 16384
\set span 1024
\set regions 16
\ir test/common/sql/col/f2/map_batches.sql
SELECT 'source', count(*) = 16, sum(granules) = 128 FROM sift.parts('events_col');
CREATE INDEX events_pa ON events USING sift_preagg(entity, date_trunc('month', day::timestamp), grp, region)
    WITH (unnest = 'scores.*', granularity = 'granule', refresh = 'manual',
          measures = 'avg(value), count(value), count(distinct id), count(distinct entity), buckets(value, 6, 8)');
UPDATE events SET scores = '{"a":7,"b":6,"c":1}' WHERE (id - 1) % 4096 = 0;
VACUUM (FREEZE, ANALYZE) events;
CREATE FUNCTION pg_temp.q(w text) RETURNS text LANGUAGE sql AS $$
    SELECT format('SELECT entity, m.key, count(*), round(avg(m.value::float8)::numeric, 6), count(DISTINCT id)
        FROM events CROSS JOIN LATERAL jsonb_each_text(scores) m %s GROUP BY 1, 2', w)
$$;
CREATE FUNCTION pg_temp.blocks(q text) RETURNS int LANGUAGE sql AS $$
    SELECT (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int FROM pg_temp.derived_plan(q) p
$$;
CREATE FUNCTION pg_temp.native_blocks(q text) RETURNS int LANGUAGE sql
    SET sift.enable_agg = off SET sift.enable_scan = off SET sift.enable_col_scan = off
    RETURN pg_temp.blocks(q);
CREATE FUNCTION pg_temp.reads(w text, OUT same bool, OUT native int, OUT chosen int) LANGUAGE sql AS $$
    SELECT pg_temp.derived_same(pg_temp.q(w)), pg_temp.native_blocks(pg_temp.q(w)), pg_temp.blocks(pg_temp.q(w))
$$;
\set selective 'WHERE entity = 10 AND day = DATE ''2025-01-16'' AND region = ''AD'''
SELECT 'selective read', same, native > 0, chosen <= native + 2 FROM pg_temp.reads(:'selective');
SELECT 'whole entity', same FROM pg_temp.reads('WHERE entity = 10');
SELECT 'broad', same, chosen < native FROM pg_temp.reads('');
SELECT sift.maintain('events_pa') \g /dev/null
SELECT 'clean', pg_temp.derived_clean('events_pa');
SELECT 'clean selective read', same, chosen <= native + 2 FROM pg_temp.reads(:'selective');
SELECT 'clean broad', same, chosen < native FROM pg_temp.reads('');
DROP INDEX events_pa;
SELECT 'selective read without summary', same, chosen <= native + 2 FROM pg_temp.reads(:'selective');
DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
