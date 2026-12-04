-- A test of the keys of a document (doc ? 'k') beside a qual of the table makes the aggregate scan of a sift_table an unnest of its rows (SiftAggExt.row_tests), whose batches hold the leaves of
-- the declared paths of the document and no datum of the whole document: a key PostgreSQL computes from the document (doc ->> 'v' of a map whose members are float8 leaves) keeps the normal plan
-- instead of reading the document from a leaf the store left empty (a segfault), on a sift_table and on a heap table with a sift_col index; EXPLAIN names no lateral relation for the tests of the rows.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

\ir test/common/sql/agg/base.sql

CREATE TABLE dx (g int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dx SELECT i % 7, jsonb_build_object('v', i % 13, 'k', i % 3) FROM generate_series(1, 3000) i;
INSERT INTO dx VALUES (1, NULL), (1, '{"v": 1}'), (1, '[1, "k"]'), (1, '"k"');
SELECT sift.table_set_paths('dx', 'doc', 'doc.* float8');
VACUUM FULL dx;
CREATE TABLE dh (LIKE dx) WITH (autovacuum_enabled = false);
INSERT INTO dh SELECT * FROM dx;
CREATE INDEX dh_col ON dh USING sift_col (g, doc) WITH (paths = 'doc.* float8');
VACUUM ANALYZE dx, dh;
SET seq_page_cost = 1000;

EXPLAIN (COSTS OFF) SELECT doc->>'v', count(*) FROM dx WHERE g = 1 AND doc ? 'k' GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT g, count(*) FROM dx WHERE g = 1 AND doc ? 'k' GROUP BY 1;

CREATE TABLE dq (n int, sql text);
INSERT INTO dq VALUES
	(1, $$SELECT doc->>'v', count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(2, $$SELECT doc->>'v', count(*) FROM %s WHERE doc ? 'k' GROUP BY 1$$),
	(3, $$SELECT g, count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(4, $$SELECT doc->>'v', g, count(*) FROM %s WHERE g IN (1, 2) AND NOT doc ? 'k' GROUP BY 1, 2$$),
	(5, $$SELECT md5(doc::text), count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(6, $$SELECT count(*), count(doc) FROM %s WHERE g = 1 AND doc ? 'k'$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('dx'), ('dh')) t(rel) ORDER BY 1, 2;

DROP TABLE dq, dx, dh;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
