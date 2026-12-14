\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/work_bounds.sql
\ir test/common/sql/col/f2/lifecycle.sql
CREATE INDEX totals ON facts USING sift_preagg (id, entity_id) INCLUDE (v)
    WITH (base = 'facts_col', granularity = 'granule', refresh = 'manual', measures = 'sum(v)');
SET sift.agg_force = on;
\set q 'SELECT entity_id, sum(v) FROM facts WHERE id < 4096 GROUP BY entity_id'
SELECT pg_temp.blocks(pg_temp.work_plan(:'q')->'Plan') AS warm \gset
UPDATE facts SET v = -v WHERE id BETWEEN 12289 AND 12320;
SELECT 'delta', sum(nblocks) > 0 FROM sift.col_extents('facts_col') WHERE what = 'col_delta';
CREATE FUNCTION pg_temp.locality(q text, baseline bigint) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb := pg_temp.work_plan(q)->'Plan'; c jsonb := p->'Sift'->'Derived Coverage';
BEGIN
    RETURN concat_ws('|', pg_temp.derived_same(q), p->>'Derived Index', c->>'Direct Granules',
        c->>'Corrected Granules', c->>'Column Delta Rows', pg_temp.blocks(p) BETWEEN 1 AND baseline + 16);
END $$;
SELECT 'remote', pg_temp.locality(:'q', :warm);
UPDATE facts SET v = -v WHERE id = 1;
SELECT 'local', pg_temp.locality(:'q', :warm);
DROP TABLE facts, dim_pairs, entities;
DROP EXTENSION pg_sift_test, pg_sift;
