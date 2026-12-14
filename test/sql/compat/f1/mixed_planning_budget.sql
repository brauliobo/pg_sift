\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/work_bounds.sql
\ir test/common/sql/col/f2/mixed.sql
CREATE FUNCTION pg_temp.planning(q text, leaves int) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
    PERFORM pg_temp.work_plan(q);
    p := pg_temp.work_plan(q);
    PERFORM pg_temp.require(p->'Plan'->>'Custom Plan Provider' = 'Sift Aggregate' AND
        (p->'Plan'->>'Partitions Considered')::int = leaves, 'mixed aggregate');
    PERFORM pg_temp.require(pg_temp.derived_same(q) AND pg_temp.blocks(p->'Plan') > 0, 'mixed answers');
    PERFORM pg_temp.require((SELECT count(*) = leaves AND count(DISTINCT f.major) = 2
        FROM generate_series(0, leaves-1) i, LATERAL sift.index_format(('col'||i)::regclass) f), 'formats');
    RETURN pg_temp.blocks(p->'Planning');
END $$;
SET sift.backend_cache_kb = 0;
SELECT pg_temp.planning(:'q', 4) AS small \gset
CALL pg_temp.add_leaves(4, 15);
SELECT pg_temp.planning(:'q', 16) AS large \gset
SELECT :small > 0 AND :large <= 5.5 * :small;
DROP TABLE mixed;
DROP EXTENSION pg_sift_test, pg_sift;
