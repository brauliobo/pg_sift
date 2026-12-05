-- A granule whose strings the part's zstd dictionary does not shrink (all empty, or a few short ones) after the plan of its column chose the dictionary: the chunk is the plain
-- string list alone, never the refused list followed by the plain one. Every value is the heap's and the check decodes every string list.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE sd (id int, s text, t text, d jsonb) WITH (autovacuum_enabled = false);
INSERT INTO sd
SELECT i, CASE WHEN g = 3 THEN '' ELSE u END, CASE WHEN g = 3 THEN CASE WHEN i % 97 = 0 THEN chr(65 + i % 26) END ELSE u END,
	jsonb_build_object('p', CASE WHEN g = 3 THEN '' ELSE u END)
FROM (SELECT i, ((i - 1) / 1024) % 4 AS g,
		'{"vendor":"' || md5((i % 300)::text) || '","sku":"' || md5((i % 450 + 1000)::text) || '","region":"' || md5((i % 211 + 5000)::text) || '","n":' || i || '}' AS u
	  FROM generate_series(1, 32768) i) q;
VACUUM (FREEZE, ANALYZE) sd;

-- A ranged build trains a dictionary for each string column of the part
BEGIN;
SET LOCAL sift.test_limits = 'f2_granule_rows=512';
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL maintenance_work_mem = '1MB';
CREATE INDEX sd_idx ON sd USING sift_col (id, s, t, d) WITH (key_order = 'id', paths = 'd.p astext');
COMMIT;
SELECT bytes > 0 AS part_dicts FROM sift.index_size_breakdown('sd_idx') WHERE category = 'dicts';
SELECT count(*) AS problems FROM sift.check('sd_idx', true);
SELECT sift.col_verify('sd_idx', true);

SELECT n, sift_helpers.f2_same(q) AS parity FROM (VALUES
	(1, 'SELECT count(*), sum(length(s)), sum(length(t)), count(t), sum(length(d->>''p'')) FROM sd WHERE id > 0'),
	(2, 'SELECT id, s, t, d->>''p'' FROM sd WHERE id BETWEEN 3000 AND 4200'),
	(3, 'SELECT s = '''' AS empty, count(*), count(DISTINCT t) FROM sd WHERE id > 0 GROUP BY 1'),
	(4, 'SELECT id, t FROM sd WHERE id > 0 AND t IS NOT NULL AND length(t) = 1')
) v(n, q) ORDER BY n;

-- The columnar aggregate decodes every string chunk and answers as the heap does
CREATE FUNCTION agg_q() RETURNS text LANGUAGE sql AS $$
	SELECT 'SELECT s = '''' AS empty, count(*) AS n, sum(length(s)) AS s, sum(length(t)) AS t, count(t) AS nt, sum(length(d->>''p'')) AS p FROM sd WHERE id > 0 GROUP BY 1' $$;
SET enable_seqscan = off;
SELECT sift_helpers.plan_pushed(sift_helpers.plan_text(agg_q())) AS sift_aggregate;
SELECT sift_helpers.rows_md5(agg_q()) AS via_agg \gset
RESET enable_seqscan;
SET sift.enable_agg = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT sift_helpers.rows_md5(agg_q()) = :'via_agg' AS agg_parity;

RESET sift.enable_agg;
RESET enable_indexscan;
RESET enable_bitmapscan;
DROP TABLE sd;
DROP FUNCTION agg_q();
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
