-- The set of keys a unit keeps for each shape of keys (a run, holes, a bitmap, a sparse list, one key, none): equality, IN and count(DISTINCT) of the heap after a build, deletes, VACUUM and REINDEX, and a clean verify
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE items (id int, dense int, holes int, sparse int8, few int, one int, none int, neg int, val int);
INSERT INTO items SELECT i, i, i * 2 + i / 100, ((i * 7919::int8) % 5003) * 1000003, i % 5 * 100, 42, NULL, -i * 3, i % 10 FROM generate_series(1, 3000) i;
CREATE FUNCTION key_columns() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM twin_make('items', $o$key_order = 'id'$o$);
	DROP INDEX items_f1_col;
	PERFORM set_config('sift.test_create_format1', 'on', true);
	CREATE INDEX items_f1_col ON items_f1 USING sift_col (id, dense, holes, sparse, few, one, none, neg, val) WITH (key_columns = 'dense, holes, sparse, few, one, neg', key_table = on);
END $$;
SELECT key_columns();
CREATE TABLE items_t (LIKE items) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items_t SELECT * FROM items;
ANALYZE items, items_t;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), format(f, c, v) FROM unnest(ARRAY['dense', 'holes', 'sparse', 'few', 'one', 'none', 'neg'], ARRAY[1500, 3015, 5000015, 200, 42, 1, -900], ARRAY[1, 2, 3, 4, 5, 6, 7]) AS k(c, v, o),
	unnest(ARRAY['SELECT count(*), sum(val), min(id) FROM items@ WHERE %1$s = %2$s', 'SELECT count(*), sum(val) FROM items@ WHERE %1$s IN (%2$s, %2$s + 1, -7)', 'SELECT count(DISTINCT %1$s), min(%1$s), max(%1$s) FROM items@']) f;
SELECT n, twin(q, true, '{f1,f2,t}') FROM cases ORDER BY n;
SELECT twin_run('DELETE FROM items@ WHERE id % 4 = 1 OR id BETWEEN 1400 AND 1600', '{f1,f2,t}');
SELECT twin_changed('{f1,f2,t}');
VACUUM items_f1, items_f2, items_t;
SELECT twin_changed('{f1,f2,t}');
REINDEX TABLE items_f1;
REINDEX TABLE items_f2;
SELECT twin_changed('{f1,f2,t}');
SELECT i, sift.col_verify(i, true) FROM unnest(ARRAY['items_f1_col', 'items_f2_col']::regclass[]) i;
DROP FUNCTION key_columns();
DROP TABLE items, items_f1, items_f2, items_t, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
