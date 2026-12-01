-- Format 2.0 sift_table column deltas of narrow tables: an UPDATE that changes no column of a B-tree index keeps the row's ctid whatever share of the columns it changes (up to 16).
-- BRIN indexes on sift_table are rejected. Every check raises on failure.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET check_function_bodies = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA f2cds;
SET search_path = f2cds, public;

-- 1. a narrow table: two of its three columns change, neither is indexed
CREATE TABLE n (id int PRIMARY KEY, a int, b int) USING sift_table;
INSERT INTO n SELECT i, i, i FROM generate_series(1, 5000) i;
SELECT ctid::text AS c1 FROM n WHERE id = 7 \gset
WITH u AS (UPDATE n SET a = -1, b = -2 WHERE id = 7 RETURNING ctid::text AS c) SELECT sift_helpers.assert_eq('two of three columns keep the row', c, :'c1') FROM u;
SELECT sift_helpers.assert_eq('and the values are the new ones', (a, b)::text, '(-1,-2)') FROM n WHERE id = 7;
SELECT sift_helpers.assert_eq('a bulk update of both keeps every row', (SELECT count(*)::int FROM n WHERE a = -3 OR b = -3), 0);
CREATE TABLE naddr AS SELECT id, ctid::text AS c FROM n;
UPDATE n SET a = -3, b = -3 WHERE id <= 3000;
SELECT sift_helpers.assert_eq('no row of the bulk update moved', (SELECT count(*)::int FROM n JOIN naddr USING (id) WHERE n.ctid::text <> naddr.c), 0);
SELECT sift_helpers.assert_eq('the bulk update is seen', (SELECT count(*)::int FROM n WHERE a = -3 AND b = -3), 3000);

-- 2. BRIN indexes are refused on sift_table
CREATE TABLE s (id int PRIMARY KEY, v int, other int, label text) USING sift_table;
INSERT INTO s SELECT i, i, i % 10, 'n' || i FROM generate_series(1, 200) i;
DO $$
BEGIN
	CREATE INDEX s_brin ON s USING brin (v) WITH (pages_per_range = 1);
	RAISE EXCEPTION 'expected FEATURE_NOT_SUPPORTED for BRIN index on sift_table';
EXCEPTION WHEN feature_not_supported THEN
	NULL;
END $$;

DROP SCHEMA f2cds CASCADE;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
