-- Rows deleted, updated and kept by a rolled back delete, in subtransactions and after a merge, a VACUUM and a rewrite, with values too long for a page: the heap's rows at every step, in both formats and in sift_table
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE items (id int, k1 int, val int, body text);
INSERT INTO items SELECT i, i % 9, i % 100, CASE WHEN i % 200 = 0 THEN (SELECT string_agg(md5(i::text || j), '') FROM generate_series(1, 400) j) ELSE 'b' || i END FROM generate_series(1, 2000) i;
SELECT twin_make('items', $$key_order = 'k1, id'$$, 'id, k1, val');
CREATE TABLE items_t (LIKE items) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items_t SELECT * FROM items;
ANALYZE items, items_t;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY['SELECT count(*), sum(id), sum(val) FROM items@', 'SELECT k1, count(*), sum(val), min(id), max(id) FROM items@ GROUP BY k1', 'SELECT id, val FROM items@ WHERE k1 = 4 ORDER BY id LIMIT 40', 'SELECT val, count(*) FROM items@ WHERE id BETWEEN 150 AND 420 GROUP BY val',
	'SELECT id, length(body), md5(body) FROM items@ WHERE id % 100 = 0', 'SELECT count(*) FROM items@ WHERE val = 7']) q;
CREATE FUNCTION step(label text, stmts text[]) RETURNS text LANGUAGE plpgsql AS $$
DECLARE s text;
BEGIN
	FOREACH s IN ARRAY stmts LOOP PERFORM twin_run(s, '{f1,f2,t}'); END LOOP;
	RETURN label || ': ' || twin_changed('{f1,f2,t}');
END $$;
BEGIN;
SELECT step('deleted, not committed', ARRAY['DELETE FROM items@ WHERE id % 10 = 3']);
ROLLBACK;
SELECT step('rolled back', '{}');
SELECT step('deleted again', ARRAY['DELETE FROM items@ WHERE id % 10 = 3']);
BEGIN;
SAVEPOINT a;
SELECT step('in a savepoint', ARRAY['DELETE FROM items@ WHERE id % 10 = 4', 'UPDATE items@ SET val = val + 1000 WHERE id % 10 = 5']);
ROLLBACK TO a;
SELECT step('savepoint rolled back, other rows', ARRAY['DELETE FROM items@ WHERE id % 10 = 6']);
COMMIT;
SELECT step('updated twice', ARRAY['UPDATE items@ SET val = val + 1 WHERE id % 10 = 4', 'UPDATE items@ SET k1 = 8 - k1 WHERE id % 20 = 4', 'UPDATE items@ SET body = body || ''x'' WHERE id % 200 = 0']);
BEGIN;
SELECT step('inserted and deleted in one transaction', ARRAY['INSERT INTO items@ SELECT id + 5000, k1, val, body FROM items@ WHERE id <= 300', 'DELETE FROM items@ WHERE id BETWEEN 5100 AND 5200']);
COMMIT;
SELECT sift.promote('items_f1_col') IS NOT NULL AS promoted_f1, sift.merge('items_f2_col') IS NOT NULL AS merged_f2;
SELECT step('merged', '{}');
VACUUM items_f1, items_f2, items_t;
SELECT step('vacuumed', '{}');
SELECT step('most rows deleted', ARRAY['DELETE FROM items@ WHERE id % 4 <> 1']);
VACUUM items_f1, items_f2, items_t;
SELECT step('rewritten', '{}');
VACUUM FULL items_f1, items_f2, items_t;
SELECT step('VACUUM FULL', ARRAY['INSERT INTO items@ VALUES (9000, 4, 7, ''new'')']);
SELECT i, sift.col_verify(i, true) FROM unnest(ARRAY['items_f1_col', 'items_f2_col']::regclass[]) i;
DROP FUNCTION step(text, text[]);
DROP TABLE items, items_f1, items_f2, items_t, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
