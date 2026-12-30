-- A build, an INSERT and a merge that cut rows into granules, partitions and batches: tables of no row, one row, one full batch and one row beside it, keys that tie across a cut, and thousands of distinct members, keep every row once and in its place
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_col_partition_kb = 8;
SET sift.test_create_format1 = off;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY['SELECT count(*), count(DISTINCT id), sum(val), min(k1), max(k1), count(DISTINCT member) FROM items@', 'SELECT k1, count(*), sum(val) FROM items@ GROUP BY k1',
	'SELECT id, k1, val FROM items@ ORDER BY k1, id LIMIT 70', 'SELECT id, k1 FROM items@ ORDER BY k1 DESC, id DESC LIMIT 65', 'SELECT count(*), sum(val) FROM items@ WHERE k1 = 3', 'SELECT count(*), sum(id) FROM items@ WHERE k1 BETWEEN 7 AND 9 AND tag = ''t1''',
	'SELECT md5(string_agg(t::text, '','' ORDER BY id)) FROM items@ t']) q;
CREATE FUNCTION sizes(rows int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	DROP TABLE IF EXISTS items, items_f1, items_f2;
	CREATE TABLE items (id int, k1 int, member int, val int, tag text, flag bool, small int2, name text);
	INSERT INTO items SELECT i, CASE WHEN i % 3 = 0 THEN 3 ELSE i % 13 END, i % 5003, i % 97, 't' || i % 5, CASE WHEN i % 7 = 0 THEN NULL ELSE i % 2 = 0 END, i % 300, CASE WHEN i % 4 = 0 THEN NULL ELSE 'n' || i END FROM generate_series(1, rows) i;
	PERFORM twin_make('items', $o$key_order = 'k1, id'$o$);
	r := twin_changed();
	INSERT INTO items_f1 SELECT id + rows, k1, member, val, tag, flag, small, name FROM items;
	INSERT INTO items_f2 SELECT id + rows, k1, member, val, tag, flag, small, name FROM items;
	INSERT INTO items SELECT id + rows, k1, member, val, tag, flag, small, name FROM items;
	RETURN r || '; doubled: ' || twin_changed();
END $$;
SELECT rows, sizes(rows) FROM unnest(ARRAY[0, 1, 64, 65, 1024]) rows;
SELECT sizes(5200);
SELECT count(*) > 1 AS several_partitions FROM sift._test_f2_partitions('items_f2_col');
SELECT sift.merge('items_f2_col') IS NOT NULL AS merged;
SELECT twin_changed();
SELECT twin_run('UPDATE items@ SET k1 = 12 - k1 WHERE id % 5 = 0');
SELECT twin_changed();
VACUUM items_f1, items_f2;
SELECT twin_changed();
SELECT i, sift.col_verify(i, true) FROM unnest(ARRAY['items_f1_col', 'items_f2_col']::regclass[]) i;
DROP FUNCTION sizes(int);
DROP TABLE items, items_f1, items_f2, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
