\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;

CREATE TABLE samples (id int, entity_id int, code text, amount int);
INSERT INTO samples SELECT i, i % 96, 'a' || ((i % 96) * 3 + (i / 96) % 3) % 250, i % 13 FROM generate_series(1, 8192) i;
VACUUM (FREEZE, ANALYZE) samples;
CREATE INDEX samples_base ON samples USING sift_col (id, entity_id, code, amount) WITH (key_order = 'entity_id', preagg = 'off');
SELECT 'prefixed codes are promoted', bool_and(enc = 'STR_PROMO')
	FROM sift._test_f2_col_codec_stats('samples_base') WHERE col = 2;
CREATE INDEX samples_by_code ON samples USING sift_preagg (entity_id, code) INCLUDE (amount)
	WITH (base = 'samples_base', granularity = 'granule', refresh = 'manual', measures = 'count(*), sum(amount), count(DISTINCT code)');

SELECT $$SELECT entity_id, code, count(*), sum(amount) FROM samples GROUP BY 1, 2$$ AS q,
	$$SELECT entity_id, count(DISTINCT code), sum(amount) FROM samples WHERE code IN ('a5', 'a17', 'a249') GROUP BY 1$$ AS dq \gset
CREATE FUNCTION pg_temp.served(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE c jsonb := pg_temp.derived_plan(q)->'Sift'->'Derived Coverage';
BEGIN
	RETURN concat_ws('|', pg_temp.derived_same(q), c->>'Planned Source', c->>'Actual Source', (c->>'Direct Granules')::int > 0,
		c->>'Fallback Reason');
END $$;

SELECT 'serial build', pg_temp.served(:'q'), pg_temp.served(:'dq');
INSERT INTO samples SELECT i, i % 96, 'a' || (i % 250), i % 7 FROM generate_series(8193, 12288) i;
SELECT 'refresh', sift.maintain('samples_by_code') IS NOT NULL, pg_temp.served(:'q'), pg_temp.served(:'dq');
SET max_parallel_maintenance_workers = 2;
REINDEX INDEX samples_by_code;
SELECT 'parts built', count(*) > 1 FROM sift.parts('samples_base');
RESET max_parallel_maintenance_workers;
SELECT 'parallel rebuild', pg_temp.served(:'q'), pg_temp.served(:'dq');
SELECT 'index integrity', pg_temp.derived_clean('samples_by_code');
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
