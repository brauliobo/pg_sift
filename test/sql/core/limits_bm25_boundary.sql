-- Boundary tests for core / BM25 limits lowered via sift.test_limits (at_limit vs over_limit)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE bm25_lim (id int PRIMARY KEY, body text);
INSERT INTO bm25_lim VALUES
	(1, 'alpha alpha beta'),
	(2, 'alpha alpha alpha alpha'),
	(3, 'gamma delta epsilon'),
	(4, 'alpha gamma delta'),
	(5, 'alpha beta gamma'),
	(6, 'alpha delta epsilon'),
	(7, 'omega sigma theta'),
	(8, 'alpha theta lambda');

-- prefix_index: at_limit passes, over_limit rejects option
SET sift.test_limits = 'prefix_index=3';
CREATE INDEX bm25_lim_ok ON bm25_lim USING sift (body) WITH (prefix_index = 3);
DROP INDEX bm25_lim_ok;
CREATE INDEX bm25_lim_bad ON bm25_lim USING sift (body) WITH (prefix_index = 4);
RESET sift.test_limits;

-- term_tf, doc_length, write_buffer_kb at index build; fold_bytes boundary
SET sift.test_limits = 'fold_bytes=12';
CREATE INDEX bm25_fold_idx ON bm25_lim USING sift (body);
INSERT INTO bm25_lim VALUES (9, 'abcdefghijkl');
INSERT INTO bm25_lim VALUES (10, 'abcdefghijklm');
DELETE FROM bm25_lim WHERE id IN (9, 10);
DROP INDEX bm25_fold_idx;
RESET sift.test_limits;

SET sift.test_limits = 'term_tf=2,doc_length=3,write_buffer_kb=64';
CREATE INDEX bm25_lim_idx ON bm25_lim USING sift (body);
RESET sift.test_limits;
VACUUM ANALYZE bm25_lim;

-- query_depth: at_limit passes, over_limit errors 54000
SET sift.test_limits = 'query_depth=2';
SELECT count(*) FROM bm25_lim WHERE body @@> '(alpha AND (beta OR gamma))';
SELECT count(*) FROM bm25_lim WHERE body @@> '(alpha AND (beta OR (gamma AND delta)))';
RESET sift.test_limits;

-- regex_bytes: at_limit passes, over_limit errors 54000
SET sift.test_limits = 'regex_bytes=4';
SELECT count(*) FROM bm25_lim WHERE body @@> '/alph/';
SELECT count(*) FROM bm25_lim WHERE body @@> '/alpha/';
RESET sift.test_limits;

-- boost: at_limit passes, over_limit errors 54000
SET sift.test_limits = 'boost=5';
SELECT count(*) FROM bm25_lim WHERE body @@> 'alpha^5';
SELECT count(*) FROM bm25_lim WHERE body @@> 'alpha^6';
RESET sift.test_limits;

-- query_leaves: at_limit passes, over_limit errors 54000
SET sift.test_limits = 'query_leaves=2';
SELECT count(*) FROM bm25_lim WHERE body @@> 'alpha OR beta';
SELECT count(*) FROM bm25_lim WHERE body @@> 'alpha OR beta OR gamma';
RESET sift.test_limits;

-- rank_batch_leaves, rank_batch_units, cscan_limit_hint, prefetch_blocks: exact parity at_limit vs over_limit
SET enable_seqscan = off;
SET sift.test_limits = 'rank_batch_leaves=2,rank_batch_units=2,cscan_limit_hint=3,prefetch_blocks=2';
SELECT id FROM bm25_lim WHERE body @@> 'alpha OR beta' ORDER BY sift.score(ctid) DESC, id LIMIT 3;
SELECT id FROM bm25_lim WHERE body @@> 'alpha OR beta OR gamma' ORDER BY sift.score(ctid) DESC, id LIMIT 4;
RESET sift.test_limits;

-- any_list_rows: at_limit uses CustomScan, over_limit degrades to native plan with identical rows
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT array_agg(id ORDER BY id) AS ref_ids FROM bm25_lim WHERE id = ANY(ARRAY[1,2,3,4,5,6]) AND body @@> 'alpha';
RESET enable_indexscan;
RESET enable_bitmapscan;
SET sift.test_limits = 'any_list_rows=4';
SELECT array_agg(id ORDER BY id) AS at_limit_ids FROM bm25_lim WHERE id = ANY(ARRAY[1,2,3,4]) AND body @@> 'alpha';
SELECT array_agg(id ORDER BY id) AS over_limit_ids FROM bm25_lim WHERE id = ANY(ARRAY[1,2,3,4,5,6]) AND body @@> 'alpha';
RESET sift.test_limits;

-- semi_set: INCLUDE column semi-join at_limit vs over_limit exact parity
CREATE TABLE bm25_dim (k int);
INSERT INTO bm25_dim VALUES (1), (2), (3), (4);
CREATE TABLE bm25_inc (id int, k int, body text);
INSERT INTO bm25_inc SELECT i, (i % 5) + 1, 'alpha ' || i FROM generate_series(1, 20) i;
CREATE INDEX bm25_inc_idx ON bm25_inc USING sift (body) INCLUDE (k);
VACUUM ANALYZE bm25_dim, bm25_inc;
SET sift.test_limits = 'semi_set=3';
SELECT count(*) FROM bm25_inc f JOIN bm25_dim d ON f.k = d.k WHERE f.body @@> 'alpha' AND d.k <= 3;
SELECT count(*) FROM bm25_inc f JOIN bm25_dim d ON f.k = d.k WHERE f.body @@> 'alpha' AND d.k <= 4;
RESET sift.test_limits;
RESET enable_seqscan;

-- term_bytes boundary check
SET sift.test_limits = 'term_bytes=6';
SELECT count(*) FROM bm25_lim WHERE body @@> 'omega';
RESET sift.test_limits;

DROP TABLE bm25_inc, bm25_dim, bm25_lim;
DROP EXTENSION pg_sift_test;
