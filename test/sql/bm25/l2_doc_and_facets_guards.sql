-- Wave L-2 BM25 guards:
--   1. analyze_doc() doc_terms cap (at_limit vs over_limit) and O(N log N) sorting scaling
--   2. sift.facets() O(chunks * |dict|) avoidance under tight work_mem (scaling + exact parity)
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;

CREATE TABLE l2_docs (
	id int PRIMARY KEY,
	body text NOT NULL,
	tag text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX l2_docs_body ON l2_docs USING sift (body);
CREATE INDEX l2_docs_tag ON l2_docs USING sift (tag) WITH (analyzer = keyword);

-- 1a. doc_terms boundary (at_limit = 8 vs over_limit = 9)
SET sift.test_limits = 'doc_terms=8';
INSERT INTO l2_docs VALUES (1, 't1 t2 t3 t4 t5 t6 t7 t8', 'k1');
\set VERBOSITY sqlstate
INSERT INTO l2_docs VALUES (2, 't1 t2 t3 t4 t5 t6 t7 t8 t9', 'k2');
\set VERBOSITY default
RESET sift.test_limits;
TRUNCATE l2_docs;

-- 1b. Large doc analyze O(N log N) scaling: 4N / N <= 5x counted buffers, no temp spill
CREATE FUNCTION l2_analyze_work(nterms int, OUT tok_n bigint, OUT blks bigint, OUT temp_blks bigint)
RETURNS record LANGUAGE plpgsql AS $$
DECLARE
	doc text;
	j jsonb;
BEGIN
	SELECT string_agg('w' || (nterms - g), ' ') INTO doc FROM generate_series(1, nterms) g;
	SELECT count(*) INTO tok_n FROM sift.tokenize(doc, 'l2_docs_body');
	DELETE FROM l2_docs WHERE id = 999999;
	EXECUTE format(
		'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) '
		'INSERT INTO l2_docs VALUES (999999, %L, ''k'')',
		doc) INTO j;
	blks := coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
		  + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	temp_blks := coalesce((j->0->'Plan'->>'Temp Read Blocks')::bigint, 0)
			   + coalesce((j->0->'Plan'->>'Temp Written Blocks')::bigint, 0);
END $$;

SELECT a1.tok_n = 1000
	AND a4.tok_n = 4000
	AND a1.temp_blks = 0
	AND a4.temp_blks = 0
	AND a4.blks <= GREATEST(a1.blks, 1) * 5 AS bm25_large_doc_linear
FROM l2_analyze_work(1000) a1, l2_analyze_work(4000) a4;
SELECT count(*) FROM l2_docs WHERE body @@> 'w100';
TRUNCATE l2_docs;

-- 2. sift.facets() O(chunks * |dict|) scaling & parity under tight work_mem = '64kB'
INSERT INTO l2_docs SELECT g, 'common', 'tag_' || g FROM generate_series(1, 1500) g;
SELECT sift.promote('l2_docs_body') >= 0 AS p1, sift.promote('l2_docs_tag') >= 0 AS p2;
VACUUM ANALYZE l2_docs;

CREATE FUNCTION l2_facets_work(nlim int, OUT blks bigint, OUT terms bigint, OUT dict_blocks bigint, OUT dict_chunks bigint, OUT emitted bigint)
RETURNS record LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	SET LOCAL work_mem = '64kB';
	PERFORM sift._test_read_stats(true);
	EXECUTE format(
		'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) '
		'SELECT count(*) FROM sift.facets(''l2_docs_body'', ''l2_docs_tag'', ''common'', %s)',
		coalesce(nlim::text, 'NULL')) INTO j;
	blks := coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
		  + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	SELECT coalesce(max(value) FILTER (WHERE key = 'facet_terms'), 0),
		   coalesce(max(value) FILTER (WHERE key = 'dict_scan_blocks'), 0),
		   coalesce(max(value) FILTER (WHERE key = 'facet_dict_chunks'), 0),
		   coalesce(max(value) FILTER (WHERE key = 'facet_emitted'), 0)
	INTO terms, dict_blocks, dict_chunks, emitted
	FROM sift._test_read_stats();
END $$;

CREATE TEMP TABLE f_n AS SELECT * FROM l2_facets_work(NULL);
INSERT INTO l2_docs SELECT 1500 + g, 'common', 'tag_' || (1500 + g) FROM generate_series(1, 4500) g;
SELECT sift.promote('l2_docs_body') >= 0 AS p3, sift.promote('l2_docs_tag') >= 0 AS p4;
VACUUM ANALYZE l2_docs;

SELECT f1.emitted = 1500
	AND f4.emitted = 6000
	AND f4.blks <= GREATEST(f1.blks, 1) * 5
	AND f4.terms <= GREATEST(f1.terms, 1) * 5
	AND f4.dict_blocks <= GREATEST(f1.dict_blocks, 1) * 5
	AND f4.dict_chunks <= 1 AS facets_chunk_dict_bounded
FROM f_n f1, l2_facets_work(NULL) f4;

SET work_mem = '64kB';
SELECT count(*) = 6000 AS facets_exact_count,
	   sum(count) = 6000 AS facets_exact_sum
FROM sift.facets('l2_docs_body', 'l2_docs_tag', 'common', NULL);
RESET work_mem;

DROP TABLE f_n;
DROP FUNCTION l2_facets_work(int), l2_analyze_work(int);
DROP TABLE l2_docs;
DROP EXTENSION pg_sift_test, pg_sift;
