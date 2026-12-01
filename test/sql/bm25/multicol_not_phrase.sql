-- Multi-column BM25 scope_to_field must scope SQ_PHRASE to the target column so NOT "phrase" does not drop rows matching in another column.
CREATE EXTENSION pg_sift;

CREATE TABLE docs (id int PRIMARY KEY, title text, body text) WITH (autovacuum_enabled = off);
INSERT INTO docs VALUES
	(1, 'hello world', 'foo bar'),
	(2, 'hello foo bar', 'world'),
	(3, 'hello there', 'alpha'),
	(4, 'foo bar', 'hello'),
	(5, 'hello world', 'foo baz');
INSERT INTO docs
SELECT i, 'hello filler ' || i, CASE WHEN i % 2 = 0 THEN 'foo bar' ELSE 'other' END
FROM generate_series(6, 200) i;

CREATE INDEX docs_idx ON docs USING sift (title, body);
VACUUM ANALYZE docs;

CREATE FUNCTION run_bm(pred text) RETURNS int[] LANGUAGE plpgsql
	SET enable_seqscan = off SET sift.enable_scan = off SET enable_bitmapscan = on AS $$
DECLARE r int[];
BEGIN
	EXECUTE 'SELECT array_agg(id ORDER BY id) FROM docs WHERE ' || pred INTO r;
	RETURN r;
END $$;

CREATE FUNCTION run_seq(pred text) RETURNS int[] LANGUAGE plpgsql
	SET enable_seqscan = on SET sift.enable_scan = off SET enable_bitmapscan = off AS $$
DECLARE r int[];
BEGIN
	EXECUTE 'SELECT array_agg(id ORDER BY id) FROM docs WHERE ' || pred INTO r;
	RETURN r;
END $$;

SET enable_seqscan = off;
SET sift.enable_scan = off;
SET enable_bitmapscan = on;
EXPLAIN (COSTS OFF) SELECT id FROM docs WHERE title @@> 'hello NOT "foo bar"';
RESET enable_seqscan;
RESET sift.enable_scan;
RESET enable_bitmapscan;

SELECT pred,
	run_bm(pred) IS NOT DISTINCT FROM run_seq(pred) AS same_bm_seq,
	cardinality(run_bm(pred)) AS n
FROM unnest(ARRAY[
	'title @@> ''hello NOT "foo bar"''',
	'title @@> ''"foo bar"''',
	'body @@> ''foo NOT "hello world"''',
	'title @@> ''hello NOT "' || repeat('x', 300) || ' bar"'''
]) pred
ORDER BY pred;

SELECT sift.promote('docs_idx') >= 0 AS promoted;
SELECT run_bm('title @@> ''hello NOT "foo bar"''') IS NOT DISTINCT FROM run_seq('title @@> ''hello NOT "foo bar"''') AS same_after_promote;

DROP INDEX docs_idx;
CREATE INDEX docs_idx ON docs USING sift (title, body) WITH (positions = off);
VACUUM ANALYZE docs;
SELECT run_bm('title @@> ''hello NOT "foo bar"''') IS NOT DISTINCT FROM run_seq('title @@> ''hello NOT "foo bar"''') AS same_nopos;

DROP FUNCTION run_bm(text), run_seq(text);
DROP TABLE docs;
DROP EXTENSION pg_sift;
