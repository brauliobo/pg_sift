-- Pruning at plan time and at run time that keeps no partition, one or all: the heap's rows, and EXPLAIN ANALYZE says that a partition nothing keeps is not read
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TABLE items (id int, k1 int, val int, tag text);
INSERT INTO items SELECT i, i % 40, i % 9, 't' || i % 4 FROM generate_series(1, 1200) i;
CREATE FUNCTION partitioned(fmt int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.test_create_format1', (fmt = 1)::text, true);
	EXECUTE format('CREATE TABLE items_f%s (LIKE items) PARTITION BY RANGE (k1)', fmt);
	FOR p IN 0..3 LOOP
		EXECUTE format('CREATE TABLE items_f%1$s_p%2$s PARTITION OF items_f%1$s FOR VALUES FROM (%3$s) TO (%4$s)', fmt, p, p * 10, p * 10 + 10);
	END LOOP;
	EXECUTE format('INSERT INTO items_f%s SELECT * FROM items', fmt);
	EXECUTE format('CREATE INDEX ON items_f%1$s USING sift_col (id, k1, val, tag)', fmt);
	EXECUTE format('ANALYZE items_f%s', fmt);
END $$;
SELECT partitioned(1), partitioned(2);
CREATE TABLE bounds (n int, lo int, hi int);
INSERT INTO bounds VALUES (1, 10, 19), (2, 0, 39), (3, 50, 60), (4, 30, 5);
ANALYZE items, bounds;
SELECT w, twin(format('SELECT count(*), sum(val), min(tag) FROM items@ WHERE %s', w)), twin(format('SELECT tag, count(*), max(id) FROM items@ WHERE %s GROUP BY tag', w), true),
	twin(format('SELECT id, val FROM items@ WHERE %s ORDER BY val DESC, id LIMIT 5', w))
FROM unnest(ARRAY['k1 BETWEEN 10 AND 19', 'k1 = 50', 'k1 = 5 AND k1 = 15', 'k1 IS NULL', 'k1 < 0', 'k1 = (SELECT 5)', 'k1 = (SELECT 50)', 'k1 = (SELECT NULL::int)', 'k1 = ANY (ARRAY(SELECT 50 + n FROM bounds))',
	'k1 BETWEEN (SELECT lo FROM bounds WHERE n = 3) AND (SELECT hi FROM bounds WHERE n = 3)', 'k1 BETWEEN (SELECT lo FROM bounds WHERE n = 1) AND (SELECT hi FROM bounds WHERE n = 1)',
	'k1 = (SELECT n FROM bounds WHERE n = 9)', 'k1 = (SELECT 50) OR k1 = (SELECT 60)']) w;
SET plan_cache_mode = force_generic_plan;
SET sift.agg_force = on;
SET enable_seqscan = off;
PREPARE by_range_f1 (int, int) AS SELECT count(*), sum(val) FROM items_f1 WHERE k1 BETWEEN $1 AND $2;
PREPARE by_range_f2 (int, int) AS SELECT count(*), sum(val) FROM items_f2 WHERE k1 BETWEEN $1 AND $2;
CREATE FUNCTION partitions_read(q text) RETURNS text LANGUAGE sql AS $$
	SELECT string_agg(DISTINCT btrim(l), '; ') FROM regexp_split_to_table(sift_helpers.plan_text(q, true), E'\n') l WHERE l ~* 'partitions|subplans removed|Granules|Units' $$;
SELECT fmt, lo, hi, partitions_read(format('EXECUTE by_range_f%s(%s, %s)', fmt, lo, hi)) FROM bounds, generate_series(1, 2) fmt ORDER BY fmt, n;
EXECUTE by_range_f1(50, 60);
EXECUTE by_range_f2(50, 60);
EXECUTE by_range_f2(30, 5);
DEALLOCATE ALL;
DROP FUNCTION partitions_read(text), partitioned(int);
DROP TABLE items, items_f1, items_f2, bounds;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
