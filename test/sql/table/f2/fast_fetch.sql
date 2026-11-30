-- Rows of a key-ordered Format 2.0 sift_table read through a secondary index: the address of a row is found through the hash directory of its part (SEC_TID_HASH) and not by reading the granules whose
-- addresses cover it, every row is the one of the heap twin whether the plan is the index, the bitmap or the scan of the table, and the planner prices the fetch of a row of a granule: a lookup of one row
-- stays on the index, ranges of hundreds of rows and more go to the scan.
-- requires: build col
CREATE EXTENSION pg_sift_test CASCADE;
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
CREATE FUNCTION tid_hash_stats(bool) RETURNS text LANGUAGE C AS 'pg_sift', 'sift_test_f2_tid_hash_stats';

CREATE TABLE ff (id int PRIMARY KEY, k int, grp int, name text, amount float8) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('ff', 'key_order', 'k');
INSERT INTO ff SELECT g, (g * 7919) % 60013, g % 50, 'name-' || (g * 31 % 99991), sin(g) * 1000 FROM generate_series(1, 60000) g;
CREATE INDEX ff_k ON ff (k);
CREATE TABLE ff_h (LIKE ff);
INSERT INTO ff_h SELECT * FROM ff;
ALTER TABLE ff_h ADD PRIMARY KEY (id);
CREATE INDEX ff_h_k ON ff_h (k);
SELECT sift.table_maintain('ff') IS NOT NULL AS maintained;
ANALYZE ff;
ANALYZE ff_h;

CREATE FUNCTION plan_node(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP
		RETURN regexp_replace(line, '^\s+|\s+(using|on) .*$', '', 'g');
	END LOOP;
END $$;

-- the rows of the table and of its twin, by the columns of the key: the same text for any plan
CREATE FUNCTION rows_md5(tbl text, pred text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT md5(string_agg(t::text, ''|'' ORDER BY id)) FROM %I t WHERE %s', tbl, pred) INTO r;
	RETURN r;
END $$;

SELECT tid_hash_stats(true) AS reset;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS point_lookups,
	bool_and(rows_md5('ff', 'id = ' || g) = rows_md5('ff_h', 'id = ' || g)) AS same_rows_as_heap
FROM generate_series(1, 60000, 311) g;
SELECT split_part(s, ' ', 1)::int > 0 AS used_the_hash_directory, split_part(s, ' ', 2)::float8 / split_part(s, ' ', 1)::int <= 4 AS at_most_a_bucket_of_granules FROM tid_hash_stats(false) s;
RESET enable_seqscan;
RESET enable_bitmapscan;

SELECT n, rows_md5('ff', 'id BETWEEN 777 AND ' || (776 + n)) = rows_md5('ff_h', 'id BETWEEN 777 AND ' || (776 + n)) AS id_range_same,
	rows_md5('ff', 'k BETWEEN 1000 AND ' || (999 + n)) = rows_md5('ff_h', 'k BETWEEN 1000 AND ' || (999 + n)) AS k_range_same,
	plan_node('SELECT * FROM ff WHERE id BETWEEN 777 AND ' || (776 + n)) AS id_plan, plan_node('SELECT * FROM ff WHERE k BETWEEN 1000 AND ' || (999 + n)) AS k_plan
FROM unnest(ARRAY[1, 500, 2000, 5000, 10000]) n;

SET enable_seqscan = off;
SELECT n, rows_md5('ff', 'k BETWEEN 1000 AND ' || (999 + n)) = rows_md5('ff_h', 'k BETWEEN 1000 AND ' || (999 + n)) AS forced_index_same FROM unnest(ARRAY[10, 500, 5000]) n;
RESET enable_seqscan;

-- A single granule with no row pack must still use its TID hash for a point.
CREATE FUNCTION hash_only_pack_policy(int) RETURNS int LANGUAGE C AS 'pg_sift', 'sift_test_f2_row_pack_policy';
SELECT hash_only_pack_policy(0) > 0 AS packing_disabled;
CREATE TABLE ff_single (id int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('ff_single', 'key_order', 'v');
INSERT INTO ff_single SELECT g, 5001 - g FROM generate_series(1, 5000) g;
SELECT count(*) = 1 AND sum(granules) = 1 AS one_granule FROM sift.parts('ff_single') WHERE kind = 'immutable';
SELECT tid_hash_stats(true) IS NOT NULL AS reset;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT v FROM ff_single WHERE id = 10;
SELECT split_part(tid_hash_stats(false), ' ', 1)::int > 0 AS hash_used;
RESET enable_seqscan;
RESET enable_bitmapscan;
DROP TABLE ff_single;
SELECT hash_only_pack_policy(40) = 0 AS packing_restored;
DROP FUNCTION hash_only_pack_policy(int);

CREATE TABLE ff_narrow (id bigint PRIMARY KEY, grp int, v bigint, body text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ff_narrow SELECT g, g % 64, g % 1000, 'wire tail' || g % 97 FROM generate_series(1, 8192) g;
UPDATE ff_narrow SET v = 0;
SET random_page_cost = 1;
SELECT plan_node('SELECT v FROM ff_narrow WHERE id BETWEEN 1 AND 65') IN ('Index Scan', 'Bitmap Heap Scan') AS narrow_range_indexed
\gset
\echo :narrow_range_indexed
RESET random_page_cost;
DROP TABLE ff_narrow;
DROP FUNCTION rows_md5(text, text), plan_node(text), tid_hash_stats(bool);
DROP TABLE ff, ff_h;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
