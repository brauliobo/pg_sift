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

DROP TABLE dq;

-- A NaN of a key of a star join is matched as PostgreSQL matches it (NaN = NaN): the unnest leaves such a key to the normal plan.
CREATE TABLE dnd (k numeric(10, 2) PRIMARY KEY, label text);
INSERT INTO dnd VALUES ('NaN', 'nan'), (0.5, 'half'), (1.5, 'one'), (2.5, 'two');
ANALYZE dnd;
CREATE TABLE dq (n int, sql text);
INSERT INTO dq VALUES
	(1, $$SELECT d.label, i.c, count(*) FROM %s o JOIN dnd d ON o.nm = d.k CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 1 GROUP BY 1, 2$$),
	(2, $$SELECT d.label, i.c, count(*) FROM %s o JOIN dnd d ON o.nm = d.k CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm * 2 < 20 AND i.q > 1 GROUP BY 1, 2$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('dn'), ('dnh')) t(rel) ORDER BY 1, 2;
DROP TABLE dq;

-- count(DISTINCT k) of a numeric(10, 2) key counts its distinct values, not the rows of the key: a NaN of a pair the statement keeps is one value, as PostgreSQL counts it (dka, n = 2),
-- and a NaN of a row that gives no pair is no value of the statement: one a qual of the table leaves out, compacted (dka) or in the rows the store has not compacted (dkb), and one
-- whose elements are none (dkc) or fail the qual of the elements (dkd).
CREATE TABLE dka (k numeric(10, 2) PRIMARY KEY, items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dka SELECT i + 0.5, jsonb_build_array(jsonb_build_object('c', 'c' || (i % 3), 'q', i % 4)) FROM generate_series(1, 2000) i;
CREATE TABLE dkb (LIKE dka INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE dkc (LIKE dka INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE dkd (LIKE dka INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dka VALUES ('NaN', '[{"c": "c0", "q": 3}]');
INSERT INTO dkb SELECT * FROM dka WHERE k <> 'NaN';
INSERT INTO dkc SELECT * FROM dkb;
INSERT INTO dkc VALUES ('NaN', '[]');
INSERT INTO dkd SELECT * FROM dkb;
INSERT INTO dkd VALUES ('NaN', '[{"c": "c0", "q": 0}]');
VACUUM FULL dka;
VACUUM FULL dkb;
VACUUM FULL dkc;
VACUUM FULL dkd;
CREATE TABLE dkah (LIKE dka INCLUDING ALL) WITH (autovacuum_enabled = false);
CREATE TABLE dkbh (LIKE dka INCLUDING ALL) WITH (autovacuum_enabled = false);
CREATE TABLE dkch (LIKE dka INCLUDING ALL) WITH (autovacuum_enabled = false);
CREATE TABLE dkdh (LIKE dka INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO dkah SELECT * FROM dka;
INSERT INTO dkbh SELECT * FROM dkb;
INSERT INTO dkch SELECT * FROM dkc;
INSERT INTO dkdh SELECT * FROM dkd;
CREATE INDEX dkah_col ON dkah USING sift_col (k, items) WITH (paths = 'items[].c text, items[].q int4');
CREATE INDEX dkbh_col ON dkbh USING sift_col (k, items) WITH (paths = 'items[].c text, items[].q int4');
CREATE INDEX dkch_col ON dkch USING sift_col (k, items) WITH (paths = 'items[].c text, items[].q int4');
CREATE INDEX dkdh_col ON dkdh USING sift_col (k, items) WITH (paths = 'items[].c text, items[].q int4');
VACUUM ANALYZE dka, dkb, dkc, dkd, dkah, dkbh, dkch, dkdh;
INSERT INTO dkb VALUES ('NaN', '[{"c": "c0", "q": 3}]');
INSERT INTO dkbh VALUES ('NaN', '[{"c": "c0", "q": 3}]');
CREATE TABLE dq (n int, sql text, rels text[]);
INSERT INTO dq VALUES
	(1, $$SELECT i.c, count(DISTINCT o.k) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.k * 2 < 20 AND i.q > 1 GROUP BY 1$$,
		'{dka, dkah, dkb, dkbh}'),
	(2, $$SELECT i.c, count(DISTINCT o.k) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 1 GROUP BY 1$$, '{dka, dkah, dkc, dkch, dkd, dkdh}');
SELECT q.n, t.rel, runs_in_scan(format(q.sql, t.rel)), runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, unnest(q.rels) t(rel) ORDER BY 1, 2;
DROP TABLE dq, dka, dkb, dkc, dkd, dkah, dkbh, dkch, dkdh;

-- A numeric the batches hold as no 64-bit scaled integer (no typmod, a precision over 18 digits, a negative scale) is no column of the batch quals of an unnest: the statement keeps the
-- normal plan, which compares 1e20 as it is.
CREATE TABLE du (g int, nm numeric, items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO du VALUES (1, 1e20, '[{"c": "a", "q": 2}]'), (1, 3, '[{"c": "a", "q": 2}]');
INSERT INTO du SELECT i % 5, i, jsonb_build_array(jsonb_build_object('c', 'c' || (i % 3), 'q', i % 4)) FROM generate_series(1, 2000) i;
CREATE TABLE du25 (g int, nm numeric(25, 2), items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO du25 SELECT * FROM du;
CREATE TABLE duneg (g int, nm numeric(10, -2), items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO duneg SELECT g, CASE WHEN nm > 1e9 THEN 9e11 ELSE nm * 100 END, items FROM du;
VACUUM FULL du;
VACUUM FULL du25;
VACUUM FULL duneg;
CREATE TABLE duh (LIKE du) WITH (autovacuum_enabled = false);
INSERT INTO duh SELECT * FROM du;
CREATE INDEX duh_col ON duh USING sift_col (g, nm, items) WITH (paths = 'items[].c text, items[].q int4');
CREATE TABLE du25h (LIKE du25) WITH (autovacuum_enabled = false);
INSERT INTO du25h SELECT * FROM du25;
CREATE INDEX du25h_col ON du25h USING sift_col (g, nm, items) WITH (paths = 'items[].c text, items[].q int4');
CREATE TABLE dunegh (LIKE duneg) WITH (autovacuum_enabled = false);
INSERT INTO dunegh SELECT * FROM duneg;
CREATE INDEX dunegh_col ON dunegh USING sift_col (g, nm, items) WITH (paths = 'items[].c text, items[].q int4');
VACUUM ANALYZE du, du25, duneg, duh, du25h, dunegh;
CREATE TABLE dq (n int, sql text);
INSERT INTO dq VALUES
	(1, $$SELECT i.c, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm > 5e11 AND i.q > 1 GROUP BY 1$$),
	(2, $$SELECT i.c, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm * 2 > 3000 AND i.q > 1 GROUP BY 1$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('du'), ('du25'), ('duneg'), ('duh'), ('du25h'), ('dunegh')) t(rel) ORDER BY 1, 2;
DROP TABLE dq, du, du25, duneg, duh, du25h, dunegh;

-- PostgreSQL keeps +-Infinity in a numeric(10, 2) only through a domain (a function whose result is of the domain returns it unchecked): such a column is read as datums, never as a scaled
-- integer whose null cell is a NaN, and every statement answers as the heap does, the infinities neither a NaN nor a NULL. The tables are of Format 2, whose reads of such a column
-- col/f2/numeric_narrow_infinite checks.
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
CREATE DOMAIN dn_amount AS numeric(10, 2);
CREATE FUNCTION dn_amount_of(numeric) RETURNS dn_amount IMMUTABLE STRICT LANGUAGE internal AS 'numeric_uplus';
CREATE TABLE di (g int, doc jsonb, nm dn_amount, items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO di SELECT i % 7, jsonb_build_object('v', i % 13, 'k', i % 3),
	dn_amount_of(CASE WHEN i % 11 = 0 THEN 'NaN' WHEN i % 13 = 0 THEN '-Infinity' WHEN i % 17 = 0 THEN 'Infinity' ELSE (i % 9) + 0.5 END),
	jsonb_build_array(jsonb_build_object('c', 'c' || (i % 3), 'q', i % 4), jsonb_build_object('c', 'c' || (i % 5), 'q', 2))
	FROM generate_series(1, 3000) i;
SELECT sift.table_set_paths('di', 'doc', 'doc.* float8');
VACUUM FULL di;
CREATE TABLE dih (LIKE di) WITH (autovacuum_enabled = false);
INSERT INTO dih SELECT * FROM di;
CREATE INDEX dih_col ON dih USING sift_col (g, doc, nm, items) WITH (paths = 'doc.* float8, items[].c text, items[].q int4');
VACUUM ANALYZE di, dih;
\if :testing
RESET sift.test_create_format1;
\endif
CREATE TABLE dq (n int, sql text);
INSERT INTO dq VALUES
	(1, $$SELECT g, count(*) FROM %s WHERE nm > 5 AND doc ? 'k' GROUP BY 1$$),
	(2, $$SELECT g, count(*) FROM %s WHERE nm < 5 AND doc ? 'k' GROUP BY 1$$),
	(3, $$SELECT g, count(nm), sum(nm), min(nm), max(nm) FROM %s WHERE doc ? 'k' GROUP BY 1$$),
	(4, $$SELECT i.c, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm < 5 AND i.q > 1 GROUP BY 1$$),
	(5, $$SELECT i.c, count(*), count(o.nm), sum(o.nm), min(o.nm), max(o.nm) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 1 GROUP BY 1$$),
	(6, $$SELECT o.nm, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE i.q > 2 GROUP BY 1$$),
	(7, $$SELECT i.c, count(*) FROM %s o CROSS JOIN LATERAL jsonb_to_recordset(o.items) AS i(c text, q int) WHERE o.nm IS NULL AND i.q > 1 GROUP BY 1$$),
	(8, $$SELECT nm, count(*) FROM %s GROUP BY 1$$);
SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 50) AS rows
FROM dq q, (VALUES ('di'), ('dih')) t(rel) ORDER BY 1, 2;

DROP TABLE dq, dx, dh, dxd, dn, dnh, dnd, di, dih;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text), dn_amount_of(numeric);
DROP DOMAIN dn_amount;
