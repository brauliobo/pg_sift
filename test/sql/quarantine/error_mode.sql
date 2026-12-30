-- With sift.on_corruption = error a damaged index fails every query that reads it, with the SQLSTATE of the damage and no row, and nothing is quarantined; the heap still answers, an index
-- quarantined before stays out of service, and REINDEX brings the answers of the heap back. In both formats
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TABLE items (id int, k1 int, val int);
INSERT INTO items SELECT i, i % 7, i % 90 FROM generate_series(1, 6000) i;
SELECT twin_make('items', $$key_order = 'id'$$);
ANALYZE items;
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY['SELECT count(*), sum(val) FROM items@ WHERE k1 = 3', 'SELECT k1, sum(val) FROM items@ GROUP BY k1', 'SELECT id, val FROM items@ WHERE k1 = 3 ORDER BY id LIMIT 5']) q;
SELECT twin_changed();
CREATE FUNCTION damage(index regclass) RETURNS void LANGUAGE sql AS $$
	SELECT sift._test_poke(index, b, 8176, 9, 2) FROM (SELECT min(first_block) b FROM sift.col_extents(index) WHERE what IN ('segment extent', 'part')) x $$;
CREATE FUNCTION outcomes(sift_on bool) RETURNS TABLE (n int, f1 text, f2 text) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM twin_sift(sift_on);
	RETURN QUERY SELECT c.n, split_part(twin_answer(twin_name(c.q, '_f1'), true), ':', 1), split_part(twin_answer(twin_name(c.q, '_f2'), true), ':', 1) FROM cases c ORDER BY c.n;
END $$;
SELECT damage('items_f1_col'), damage('items_f2_col');
SET sift.on_corruption = error;
SELECT * FROM outcomes(true);
SELECT * FROM outcomes(true);
SELECT * FROM outcomes(false);
SELECT count(*) AS quarantined FROM sift.quarantine;
SET sift.on_corruption = quarantine;
SELECT * FROM outcomes(true);
SELECT index, error_code FROM sift.quarantine ORDER BY index;
SET sift.on_corruption = error;
SELECT twin_changed();
SELECT index, error_code FROM sift.quarantine ORDER BY index;
REINDEX TABLE items_f1;
REINDEX TABLE items_f2;
SELECT count(*) AS quarantined FROM sift.quarantine;
SELECT twin_changed();
DROP FUNCTION outcomes(bool), damage(regclass);
DROP TABLE items, items_f1, items_f2, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
