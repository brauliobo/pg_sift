\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET effective_cache_size = '8kB';
SET enable_seqscan = off;
SET enable_bitmapscan = off;

CREATE TABLE docs_heap (id int PRIMARY KEY, k1 int NOT NULL, k2 int NOT NULL, score int NOT NULL, body text NOT NULL) USING heap;
CREATE TABLE docs_col (LIKE docs_heap INCLUDING ALL) USING heap;
CREATE TABLE docs_tbl (LIKE docs_heap INCLUDING ALL) USING sift_table;
INSERT INTO docs_heap
SELECT i, i % 8, i % 13, i % 97,
	concat_ws(' ', CASE WHEN i % 3 = 0 THEN 'alpha' END, CASE WHEN i % 7 = 0 THEN 'beta' END,
		CASE WHEN i % 31 = 0 THEN 'gamma' END, repeat('delta ', i % 4), md5(i::text))
FROM generate_series(1, 960) i;
INSERT INTO docs_col SELECT * FROM docs_heap;
INSERT INTO docs_tbl SELECT * FROM docs_heap;
CREATE INDEX docs_heap_bm ON docs_heap USING sift (body);
CREATE INDEX docs_col_bm ON docs_col USING sift (body);
CREATE INDEX docs_tbl_bm ON docs_tbl USING sift (body);
CREATE INDEX docs_col_idx ON docs_col USING sift_col (id, k1, k2, score);
VACUUM (FREEZE, ANALYZE) docs_heap, docs_col, docs_tbl;

CREATE FUNCTION pg_temp.search_rows(q text, ordered boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE rows text;
BEGIN
	IF NOT ordered THEN RETURN sift_helpers.sorted_rows(q); END IF;
	EXECUTE format('SELECT array_agg(r::text)::text FROM (%s) r', q) INTO rows;
	RETURN rows;
END $$;

CREATE FUNCTION pg_temp.search_same(q text, ordered boolean) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE heap_rows text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	heap_rows := pg_temp.search_rows(format(q, 'docs_heap'), ordered);
	SET LOCAL sift.enable_agg = on;
	RETURN heap_rows IS NOT NULL
		AND heap_rows = pg_temp.search_rows(format(q, 'docs_col'), ordered)
		AND heap_rows = pg_temp.search_rows(format(q, 'docs_tbl'), ordered);
END $$;

CREATE TEMP TABLE search_cases (name text PRIMARY KEY, q text, ordered boolean DEFAULT false);
INSERT INTO search_cases (name, q) VALUES
	('facets', $$SELECT k1, k2, count(*), sum(score) FROM %I WHERE body @@> 'alpha' AND k1 >= 4 AND score < 60 GROUP BY k1, k2$$),
	('hits', $$SELECT id, score FROM %I WHERE body @@> 'alpha beta' AND k2 IN (1, 3, 5, 7)$$),
	('term or filter', $$SELECT k1, count(*), sum(score) FROM %I WHERE body @@> 'gamma' OR k2 = 2 GROUP BY k1$$),
	('term or term', $$SELECT k1, count(*), max(score) FROM %I WHERE body @@> 'alpha OR beta' AND score >= 90 GROUP BY k1$$);
INSERT INTO search_cases VALUES
	('score top k', $$SELECT id, sift.score(ctid) AS rank FROM %I WHERE body @@> 'alpha OR beta' AND k1 >= 4
		ORDER BY rank DESC NULLS LAST, id LIMIT 15$$, true);

SELECT name, pg_temp.search_same(q, ordered) AS matching FROM search_cases ORDER BY name;
SET sift.enable_agg = off;
SELECT count(*) = 15 AND min(rank) > 0 AS scored
FROM (SELECT sift.score(ctid) AS rank FROM docs_heap WHERE body @@> 'alpha OR beta' AND k1 >= 4
	ORDER BY rank DESC NULLS LAST, id LIMIT 15) r;
SET sift.enable_agg = on;
SELECT name, sift_helpers.plan_text(format(q, 'docs_col')) LIKE '%Custom Scan (Sift Hybrid %' AS col_hybrid,
       sift_helpers.plan_text(format(q, 'docs_tbl')) LIKE '%Custom Scan (Sift Hybrid %' AS tbl_hybrid
FROM search_cases WHERE name = 'term or filter' ORDER BY name;

DO $$
DECLARE docs text;
BEGIN
	FOREACH docs IN ARRAY ARRAY['docs_heap', 'docs_col', 'docs_tbl'] LOOP
		EXECUTE format($q$INSERT INTO %I VALUES (961, 7, 3, 9, 'alpha alpha gamma'), (962, 4, 2, 91, 'beta delta')$q$, docs);
		EXECUTE format($q$UPDATE %I SET body = 'alpha beta gamma', score = 12 WHERE id IN (13, 29, 41)$q$, docs);
		EXECUTE format('DELETE FROM %I WHERE id IN (31, 63, 93, 126)', docs);
	END LOOP;
END $$;
SELECT name, pg_temp.search_same(q, ordered) AS live_matching FROM search_cases ORDER BY name;

DROP TABLE docs_tbl, docs_col, docs_heap;
DROP EXTENSION pg_sift_helpers, pg_sift;
