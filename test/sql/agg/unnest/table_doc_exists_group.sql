-- A test of the keys of a document (doc ? 'k') beside a qual of the table makes the aggregate scan of a sift_table an unnest of its rows (SiftAggExt.row_tests), whose batches hold the leaves of
-- the declared paths of the document and no datum of the whole document: a key PostgreSQL computes from the document (doc ->> 'v' of a map whose members are float8 leaves) keeps the normal plan
-- instead of reading the document from a leaf the store left empty (a segfault), on a sift_table and on a heap table with a sift_col index; EXPLAIN names no lateral relation for the tests of the rows.
-- So does every column no vector of the batches holds: a document read whole (doc2 ->> 'v' of no declared path), a uuid, a bytea, an interval, the uuid key of a star join to a dimension and
-- a numeric of a qual of the table, which the qual reads as datums (wide values and NaN).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

\ir test/common/sql/agg/base.sql

CREATE TABLE dx (g int, doc jsonb, doc2 jsonb, u uuid, b bytea, iv interval, nm numeric) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dx SELECT i % 7, jsonb_build_object('v', i % 13, 'k', i % 3), jsonb_build_object('v', i % 5), md5((i % 4)::text)::uuid, int4send(i % 6), (i % 3) * interval '1 day',
	CASE WHEN i % 11 = 0 THEN 'NaN' ELSE (i % 9) * 1e30 + 0.5 END
	FROM generate_series(1, 3000) i;
INSERT INTO dx (g, doc) VALUES (1, NULL), (1, '{"v": 1}'), (1, '[1, "k"]'), (1, '"k"');
SELECT sift.table_set_paths('dx', 'doc', 'doc.* float8');
VACUUM FULL dx;
CREATE TABLE dh (LIKE dx) WITH (autovacuum_enabled = false);
INSERT INTO dh SELECT * FROM dx;
CREATE INDEX dh_col ON dh USING sift_col (g, doc, doc2, u, b, iv, nm) WITH (paths = 'doc.* float8, doc2.w int4');
CREATE TABLE dxd (u uuid PRIMARY KEY, label text);
INSERT INTO dxd SELECT md5(i::text)::uuid, 'l' || i FROM generate_series(0, 3) i;
VACUUM ANALYZE dx, dh, dxd;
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
	(6, $$SELECT count(*), count(doc) FROM %s WHERE g = 1 AND doc ? 'k'$$),
	(7, $$SELECT doc2->>'v', count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(8, $$SELECT u::text, count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(9, $$SELECT u, count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(10, $$SELECT b, count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(11, $$SELECT iv, count(*) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(12, $$SELECT g, count(*), count(u), count(b) FROM %s WHERE doc ? 'k' GROUP BY 1$$),
	(13, $$SELECT d.label, count(*) FROM %s f JOIN dxd d ON f.u = d.u WHERE f.g = 1 AND f.doc ? 'k' GROUP BY 1$$),
	(14, $$SELECT g, count(*) FROM %s WHERE nm > 5e30 AND doc ? 'k' GROUP BY 1$$),
	(15, $$SELECT g, count(*) FROM %s WHERE nm = 'NaN' AND doc ? 'k' GROUP BY 1$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('dx'), ('dh')) t(rel) ORDER BY 1, 2;
DROP TABLE dq;


-- A numeric with a typmod is read as its scaled integer, and its NaN (a null cell the store tags) is the value PostgreSQL has: the unnest of the tests of the rows and of a lateral
-- jsonb_to_recordset keep it in a qual of the table, in count, sum and max, in count(DISTINCT) and as a key, on a sift_table and on a heap table with a sift_col index.
CREATE TABLE dn (g int, doc jsonb, nm numeric(10, 2), items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dn SELECT i % 7, jsonb_build_object('v', i % 13, 'k', i % 3), CASE WHEN i % 11 = 0 THEN 'NaN' ELSE (i % 9) + 0.5 END,
	jsonb_build_array(jsonb_build_object('c', 'c' || (i % 3), 'q', i % 4), jsonb_build_object('c', 'c' || (i % 5), 'q', 2))
	FROM generate_series(1, 3000) i;
INSERT INTO dn (g, doc, nm) VALUES (1, '{"k": 1}', 'NaN'), (1, '{"k": 1}', 10.00), (1, '{"k": 1}', 1.00);
SELECT sift.table_set_paths('dn', 'doc', 'doc.* float8');
VACUUM FULL dn;
CREATE TABLE dnh (LIKE dn) WITH (autovacuum_enabled = false);
INSERT INTO dnh SELECT * FROM dn;
CREATE INDEX dnh_col ON dnh USING sift_col (g, doc, nm, items) WITH (paths = 'doc.* float8, items[].c text, items[].q int4');
VACUUM ANALYZE dn, dnh;
CREATE TABLE dq (n int, sql text);
INSERT INTO dq VALUES
	(1, $$SELECT g, count(*) FROM %s WHERE nm > 5 AND doc ? 'k' GROUP BY 1$$),
	(2, $$SELECT count(*) FROM %s WHERE nm > 5 AND doc ? 'k'$$),
	(3, $$SELECT g, count(nm), sum(nm) FROM %s WHERE g = 1 AND doc ? 'k' GROUP BY 1$$),
	(4, $$SELECT i.c, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm * 2 >= 10.5 AND i.q > 1 GROUP BY 1$$),
	(5, $$SELECT i.c, count(*), count(o.nm), sum(i.q * o.nm) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 1 GROUP BY 1$$),
	(6, $$SELECT i.c, max(o.nm), count(DISTINCT o.nm) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 1 GROUP BY 1$$),
	(7, $$SELECT o.nm, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 2 GROUP BY 1$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('dn'), ('dnh')) t(rel) ORDER BY 1, 2;
SELECT q.n, t.rel, runs_in_scan(format(q.sql, t.rel)) FROM dq q, (VALUES ('dn'), ('dnh')) t(rel) WHERE (q.n, t.rel) IN ((1, 'dn'), (3, 'dn'), (5, 'dn'), (5, 'dnh'), (6, 'dn'), (6, 'dnh')) ORDER BY 1, 2;

DROP TABLE dq, dx, dh, dxd, dn, dnh;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
