\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET statement_timeout = '2s';
CREATE EXTENSION pg_sift;
CREATE FUNCTION pg_temp.search_work(q text, name text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	RETURN (jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift BM25 Search")')->>name)::int;
END $$;
CREATE TABLE docs (id int, body text, title text);
INSERT INTO docs
SELECT i, CASE WHEN i % 41 = 0 THEN 'alpha beta' WHEN i % 2 = 0 THEN 'beta gamma' ELSE 'gamma' END,
	repeat('alpha ', 1 + i % 11) || repeat('delta ', i % 13)
FROM generate_series(1, 4000) i;
CREATE INDEX docs_search ON docs USING sift (body);
CREATE INDEX docs_fields ON docs USING sift ((title || chr(29) || body)) WITH (fields = 'title,body');
DELETE FROM docs WHERE id % 19 = 0;
VACUUM (ANALYZE) docs;
SET enable_seqscan = off;
SET enable_bitmapscan = off;

SELECT pg_temp.search_work($$SELECT id FROM docs WHERE body @@> 'alpha OR NOT beta'
	ORDER BY sift.score(ctid) DESC LIMIT 128$$, 'Candidate Rows') <= 200 AS bounded;
SELECT pg_temp.search_work($$SELECT id FROM docs WHERE body @@> 'alpha OR NOT "beta gamma"'
	ORDER BY sift.score(ctid) DESC LIMIT 128$$, 'Candidate Rows') <= 200 AS bounded;
SELECT pg_temp.search_work($$SELECT id FROM docs WHERE body @@> '"alpha beta" OR NOT beta'
	ORDER BY sift.score(ctid) DESC LIMIT 128$$, 'Candidate Rows') <= 200 AS bounded;
WITH ranked AS (
	SELECT array_agg(id ORDER BY s DESC, tid) AS ids, min(s) AS min_score FROM
	(SELECT id, ctid AS tid, sift.score(ctid) AS s FROM docs WHERE body @@> 'alpha OR NOT beta'
		ORDER BY s DESC, tid LIMIT 128) r
), reference AS (
	SELECT array_agg(id ORDER BY flag_a DESC, tid) AS ids FROM (
		SELECT id, ctid AS tid, id % 41 = 0 AS flag_a FROM docs
		WHERE to_tsvector('simple', body) @@ to_tsquery('simple', 'alpha | !beta')
		ORDER BY flag_a DESC, tid LIMIT 128
	) r
)
SELECT ranked.ids = reference.ids AND min_score = 0 AS matching FROM ranked, reference;

WITH ranked AS (
	SELECT array_agg(s) AS scores FROM (SELECT sift.score(ctid) AS s FROM docs
	WHERE (title || chr(29) || body) @@> 'title:alpha OR body:beta' ORDER BY s DESC LIMIT 10) r
), reference AS (
	SELECT array_agg(s) AS scores FROM (SELECT s FROM (SELECT sift.score(ctid) AS s FROM docs
	WHERE (title || chr(29) || body) @@> 'title:alpha OR body:beta' ORDER BY s DESC OFFSET 0) a LIMIT 10) r
)
SELECT ranked.scores = reference.scores AS matching FROM ranked, reference;
WITH stats AS (
	SELECT count(*) AS n, avg(1 + id % 11 + id % 13)::float8 AS avgdl FROM docs
), ranked AS (
	SELECT id, sift.score(ctid) AS score FROM docs
	WHERE (title || chr(29) || body) @@> 'title:alpha' ORDER BY score DESC LIMIT 10
)
SELECT bool_and(abs(score - ln(1 + 0.5 / (n + 0.5)) * 2.2 * (1 + id % 11) /
	(1 + id % 11 + 1.2 * (0.25 + 0.75 * (1 + id % 11 + id % 13) / avgdl))) < 1e-6) AS field_lengths
FROM ranked, stats;
SELECT sift.verify('docs_fields', true);
DROP TABLE docs;
DROP EXTENSION pg_sift;
