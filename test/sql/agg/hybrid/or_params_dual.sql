\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET work_mem = '64kB';
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE docs (id int, value_num numeric(8, 2), counter_a float8, body text);
INSERT INTO docs SELECT i, i % 13, i % 7, CASE WHEN i % 437 = 0 THEN 'alpha' ELSE 'beta' END
FROM generate_series(1, 2400) i;
CREATE INDEX docs_search ON docs USING sift (body);
CREATE INDEX docs_col ON docs USING sift_col (id, value_num, counter_a);
VACUUM (FREEZE, ANALYZE) docs;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET effective_cache_size = '8kB';
SET plan_cache_mode = force_generic_plan;
SET statement_timeout = '2s';

PREPARE docs_rows(numeric, float8) AS SELECT id FROM docs
WHERE body @@> 'alpha' OR (value_num > $1 AND counter_a >= $2);
SELECT (sift_helpers.plan_text('EXECUTE docs_rows(10, 2)') LIKE '%Custom Scan (Sift Hybrid Scan)%')
	= (current_setting('sift.test_create_format1', true) IS DISTINCT FROM 'on') AS expected_plan;
CREATE TEMP TABLE facts AS EXECUTE docs_rows(10, 2);
WITH reference AS (
	SELECT id FROM docs WHERE to_tsvector('simple', body) @@ 'alpha'::tsquery OR (value_num > 10 AND counter_a >= 2)
)
SELECT NOT EXISTS (TABLE facts EXCEPT ALL TABLE reference) AND NOT EXISTS (TABLE reference EXCEPT ALL TABLE facts) AS matching;
DROP TABLE facts;
CREATE TEMP TABLE facts AS EXECUTE docs_rows(NULL, 2);
WITH reference AS (
	SELECT id FROM docs WHERE to_tsvector('simple', body) @@ 'alpha'::tsquery
)
SELECT NOT EXISTS (TABLE facts EXCEPT ALL TABLE reference) AND NOT EXISTS (TABLE reference EXCEPT ALL TABLE facts) AS matching;
DROP TABLE facts;
DEALLOCATE docs_rows;
DROP TABLE docs;
DROP EXTENSION pg_sift_helpers, pg_sift;
