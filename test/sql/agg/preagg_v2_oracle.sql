-- SEC_PREAGG version 2 against the values it was written from: every cell of every cube of every granule of every part of an index is recomputed from the granule (sift._test_preagg_v2_check)
-- and compared, after the write, a later insert, a compaction that joins the cubes of parts, and the subtraction of dead rows. mismatched must be 0 everywhere.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;

CREATE FUNCTION oracle(idx regclass) RETURNS TABLE (every_part_has_cubes bool, has_cells bool, mismatched int) LANGUAGE sql AS $$
	SELECT parts = with_preagg AND parts > 0, cells > 0, mismatched FROM sift._test_preagg_v2_check(idx) $$;

-- Zero to four keys with NULLs, integers of every width, a numeric, floats, a text and sets of distinct values
CREATE TABLE ty (id int PRIMARY KEY, a int2, b text, c int, d text, v8 int8, n numeric(12,2), f4 float4, f8 float8, code int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO ty
SELECT i, CASE WHEN i % 29 = 0 THEN NULL ELSE i % 4 END, 'b' || ((i / 4) % 3), CASE WHEN i % 31 = 0 THEN NULL ELSE (i / 12) % 3 END, 'd' || ((i / 36) % 2),
	CASE WHEN i % 7 = 0 THEN NULL ELSE (i * 37) % 10007 - 5000 END, ((i * 31) % 100000) / 100.0, ((i % 1000) * 0.25)::float4,
	CASE WHEN i % 997 = 1 THEN 'NaN' WHEN i % 991 = 2 THEN 'Infinity' WHEN i % 983 = 3 THEN '-Infinity' WHEN i % 977 = 4 THEN '-0' ELSE (i % 800) * 0.5 END::float8, i % 30,
	encode(sha256((i::text || 'a')::bytea), 'base64') || encode(sha256((i::text || 'b')::bytea), 'base64') || encode(sha256((i::text || 'c')::bytea), 'base64') ||
	encode(sha256((i::text || 'd')::bytea), 'base64') || encode(sha256((i::text || 'e')::bytea), 'base64')
FROM generate_series(1, 40000) i;
CREATE INDEX ty_col ON ty USING sift_col (id, a, b, c, d, v8, n, f4, f8, code, pad) WITH (key_order = 'id', preagg = 'cube(a; b; c; d)');
SELECT * FROM oracle('ty_col');

-- Rows that arrive later are parts of their own; compaction joins the cubes of the parts it merges
INSERT INTO ty SELECT i, i % 4, 'b' || (i % 3), i % 3, 'd' || (i % 2), i, i / 100.0, i % 50, i % 90, 40 + i % 30, md5(i::text) FROM generate_series(40001, 60000) i;
SELECT * FROM oracle('ty_col');
VACUUM ty;
SELECT * FROM oracle('ty_col');

-- Dead rows and a compaction that rewrites the part
DELETE FROM ty WHERE id % 40 = 3;
VACUUM ty;
SELECT * FROM oracle('ty_col');

-- The joint cube fits in the first granule only; later granules rule it out.
CREATE TABLE wide (id int PRIMARY KEY, a int, b int, v int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO wide SELECT i, i % 100, CASE WHEN i <= 8192 THEN i % 100 ELSE (i / 100) % 100 END, i, md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text) FROM generate_series(1, 40000) i;
CREATE INDEX wide_col ON wide USING sift_col (id, a, b, v, pad) WITH (key_order = 'id', preagg = 'cube(a; b)');
SELECT * FROM oracle('wide_col');
SELECT with_preagg > 0 AND cubes = 3 * with_preagg AS only_single_keys FROM sift._test_preagg_v2_check('wide_col') \gset
\echo :only_single_keys

-- The joint cube has 150 groups and no distinct sets. Its own cell budget admits it.
CREATE TABLE measures AS SELECT i AS id, i % 10 AS a, i / 10 % 15 AS b,
	i % 991 AS m1, i % 997 AS m2, i % 1009 AS m3, i % 1013 AS m4,
	i % 1019 AS m5, i % 1021 AS m6, i % 1031 AS m7, i % 1033 AS m8, md5(i::text) AS pad
FROM generate_series(1, 40000) i;
CREATE INDEX measures_col ON measures USING sift_col (id, a, b, m1, m2, m3, m4, m5, m6, m7, m8, pad) WITH (key_order = 'id', preagg = 'cube(a: m1, m2, m3, m4, m5, m6, m7, m8; b)');
SELECT with_preagg > 0 AND cubes = 4 * with_preagg AS joint_cube FROM sift._test_preagg_v2_check('measures_col') \gset
\echo :joint_cube
CREATE TABLE tiny (id int PRIMARY KEY, g int, v int) WITH (autovacuum_enabled = false);
INSERT INTO tiny SELECT i, i % 7, i FROM generate_series(1, 30000) i;
CREATE INDEX tiny_col ON tiny USING sift_col (id, g, v) WITH (key_order = 'id', preagg = 'cube(g: v)');
SELECT * FROM oracle('tiny_col');

-- High-cardinality text leaves only the ungrouped cube.
CREATE TABLE words (id int PRIMARY KEY, w text) WITH (autovacuum_enabled = false);
INSERT INTO words SELECT i, md5(i::text) FROM generate_series(1, 20000) i;
CREATE INDEX words_col ON words USING sift_col (id, w) WITH (key_order = 'id', preagg = 'cube(w)');
SELECT * FROM oracle('words_col');

-- The declared stamp dimension keeps its sparse values and its NULL group.
CREATE TABLE stamps (id int PRIMARY KEY, kind int, v8 int8, stamp timestamptz, pad text) WITH (autovacuum_enabled = false);
INSERT INTO stamps SELECT i, i % 6, (i * 37) % 10007, CASE WHEN i % 100 = 0 THEN timestamptz '2025-06-01 00:00:00+00' + i * interval '1 second' END, md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text)
FROM generate_series(1, 40000) i;
CREATE INDEX stamps_col ON stamps USING sift_col (id, kind, v8, stamp) WITH (key_order = 'id', preagg = 'cube(kind; stamp)');
SELECT * FROM oracle('stamps_col');
DELETE FROM stamps WHERE id % 40 = 3;
UPDATE stamps SET stamp = timestamptz '2026-01-01 00:00:00+00' + id * interval '1 second' WHERE id % 1000 = 7;
VACUUM stamps;
SELECT * FROM oracle('stamps_col');

DROP TABLE ty, wide, measures, tiny, words, stamps;
DROP FUNCTION oracle(regclass);
DROP EXTENSION pg_sift_test;
