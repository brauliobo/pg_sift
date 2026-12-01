\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET statement_timeout = '2s';
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
CREATE TABLE docs (id int, foreign_id int, body text);
INSERT INTO docs SELECT i, i % 4, 'alpha beta' FROM generate_series(1, 2000) i;
CREATE INDEX docs_search ON docs USING sift (body) INCLUDE (foreign_id);
CREATE TABLE dim_a (id int PRIMARY KEY, label text);
ALTER TABLE dim_a ALTER COLUMN label SET STORAGE PLAIN;
INSERT INTO dim_a SELECT i, repeat('a', 4000) FROM generate_series(0, 1023) i;
ANALYZE docs;
ANALYZE dim_a;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT sift_helpers.plan_text($$SELECT docs.id FROM docs JOIN dim_a ON foreign_id = dim_a.id
	WHERE body @@> 'alpha' AND dim_a.id BETWEEN 1 AND 2 ORDER BY sift.score(docs.ctid) DESC LIMIT 10$$)
	NOT LIKE '%Included-Column and Join Tests%' AS no_dim_scan;
SELECT count(*) = (SELECT count(*) FROM docs JOIN dim_a ON foreign_id = dim_a.id
	WHERE to_tsvector('simple', body) @@ 'alpha'::tsquery AND dim_a.id BETWEEN 1 AND 2) AS matching
FROM docs JOIN dim_a ON foreign_id = dim_a.id WHERE body @@> 'alpha' AND dim_a.id BETWEEN 1 AND 2;
DROP TABLE docs, dim_a;
DROP EXTENSION pg_sift_helpers, pg_sift;
