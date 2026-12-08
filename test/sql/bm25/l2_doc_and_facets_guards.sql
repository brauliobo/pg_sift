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

-- 1b. Large doc analyze O(N log N) scaling: 4N / N <= 5.0
CREATE FUNCTION l2_analyze_ms(nterms int) RETURNS double precision LANGUAGE plpgsql AS $$
DECLARE
	doc text;
	t0 timestamptz;
	n int;
BEGIN
	SELECT string_agg('w' || (nterms - g), ' ') INTO doc FROM generate_series(1, nterms) g;
	t0 := clock_timestamp();
	SELECT count(*) INTO n FROM sift.tokenize(doc, 'l2_docs_body');
	PERFORM 1 WHERE n = nterms;
	DELETE FROM l2_docs WHERE id = 999999;
	INSERT INTO l2_docs VALUES (999999, doc, 'k');
	RETURN EXTRACT(EPOCH FROM (clock_timestamp() - t0)) * 1000.0;
END $$;

SELECT (t4 / GREATEST(t1, 1.0)) <= 5.0 AS bm25_large_doc_linear
FROM (SELECT l2_analyze_ms(1000) AS t1, l2_analyze_ms(4000) AS t4) s;
SELECT count(*) FROM l2_docs WHERE body @@> 'w100';
TRUNCATE l2_docs;

-- 2. sift.facets() O(chunks * |dict|) scaling & parity under tight work_mem = '64kB'
INSERT INTO l2_docs SELECT g, 'common', 'tag_' || g FROM generate_series(1, 1500) g;
SELECT sift.promote('l2_docs_body') >= 0 AS p1, sift.promote('l2_docs_tag') >= 0 AS p2;
VACUUM ANALYZE l2_docs;

CREATE FUNCTION l2_facets_ms(nlim int) RETURNS double precision LANGUAGE plpgsql AS $$
DECLARE
	t0 timestamptz;
	best double precision := 1e9;
	cur double precision;
	c bigint;
	k int;
	i int;
BEGIN
	SET LOCAL work_mem = '64kB';
	SELECT count(*) INTO c FROM sift.facets('l2_docs_body', 'l2_docs_tag', 'common', nlim);
	FOR k IN 1..3 LOOP
		t0 := clock_timestamp();
		FOR i IN 1..5 LOOP
			SELECT count(*) INTO c FROM sift.facets('l2_docs_body', 'l2_docs_tag', 'common', nlim);
		END LOOP;
		cur := EXTRACT(EPOCH FROM (clock_timestamp() - t0)) * 1000.0;
		IF cur < best THEN
			best := cur;
		END IF;
	END LOOP;
	RETURN best;
END $$;

CREATE TEMP TABLE f_n AS SELECT l2_facets_ms(NULL) AS t1;
INSERT INTO l2_docs SELECT 1500 + g, 'common', 'tag_' || (1500 + g) FROM generate_series(1, 4500) g;
SELECT sift.promote('l2_docs_body') >= 0 AS p3, sift.promote('l2_docs_tag') >= 0 AS p4;
VACUUM ANALYZE l2_docs;

SELECT (t4 / GREATEST(t1, 1.0)) <= 5.5 AS facets_chunk_dict_bounded
FROM f_n, (SELECT l2_facets_ms(NULL) AS t4) f4;

SET work_mem = '64kB';
SELECT count(*) = 6000 AS facets_exact_count,
	   sum(count) = 6000 AS facets_exact_sum
FROM sift.facets('l2_docs_body', 'l2_docs_tag', 'common', NULL);
RESET work_mem;

DROP TABLE f_n;
DROP FUNCTION l2_facets_ms(int), l2_analyze_ms(int);
DROP TABLE l2_docs;
DROP EXTENSION pg_sift_test, pg_sift;
