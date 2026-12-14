-- The bounds of the projections, the quantile sketches and the unnest of a sift_table: what a spec or an option names past what a part can hold is refused, a predicate is never stored as
-- its opposite, the rows of a sort projection the heap no longer sees never count toward a LIMIT, and every statement gives the rows of the heap.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

CREATE FUNCTION p_plan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; seen bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP seen := seen OR l ~ 'Sift Projection Scan|Derived Index: '; END LOOP;
	RETURN seen;
END $$;
-- q against ref, the same statement in a form no projection serves (no Sift aggregate, an order by an expression)
CREATE FUNCTION p_same(q text, ref text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO a;
	SET LOCAL sift.enable_agg = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_seqscan = on;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', ref) INTO b;
	RETURN CASE WHEN a = b THEN 'same' ELSE 'DIFFERENT: ' || a || ' / ' || b END;
END $$;

-- a spec: at most 8 sort columns, at most 16 group columns, a SORT part of at most 130 columns
CREATE TABLE w (id int, a int, b int, c int, d int, e int, f int, g int, h int, flag bool, n numeric(10, 2), label char(4));
CREATE INDEX w_col ON w USING sift_col (id, a, b, c, d, e, f, g, h, flag, n, label) WITH (key_order = 'id');
CREATE INDEX nine ON w USING sift_proj (id, a, b, c, d, e, f, g, h);
CREATE INDEX eight ON w USING sift_proj (id, a, b, c, d, e, f, g);
SELECT format('CREATE TABLE wide (%s) USING sift_table', string_agg(format('c%s int', i), ', ')) FROM generate_series(1, 140) i \gexec
CREATE INDEX wide_all ON wide USING sift_proj (c1);
CREATE INDEX wide_some ON wide USING sift_proj (c1) INCLUDE (c2, c140);
CREATE INDEX seventeen_g ON wide USING sift_preagg (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12, c13, c14, c15, c16, c17) WITH (measures = 'count(*)');
CREATE INDEX sixteen_g ON wide USING sift_preagg (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12, c13, c14, c15, c16) WITH (measures = 'count(*)');
DROP TABLE wide;

-- a sort projection on a sift_col index: the rows the heap deleted or moved since it was written are not among the rows a LIMIT counts
CREATE TABLE s (id int, k int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX s_col ON s USING sift_col (id, k, v) WITH (key_order = 'id');
INSERT INTO s SELECT i, i % 1000, i % 7 FROM generate_series(1, 6000) i;
VACUUM (ANALYZE) s;
CREATE INDEX by_k ON s USING sift_proj (k, id) INCLUDE (v) WITH (base = 's_col');
SET enable_seqscan = off;
SET enable_bitmapscan = off;
DELETE FROM s WHERE k < 3;
UPDATE s SET k = k + 2000 WHERE k BETWEEN 3 AND 4;
SELECT p_plan('SELECT id, k FROM s ORDER BY k, id LIMIT 5') AS served;
SELECT string_agg(id || ':' || k, ' ') FROM (SELECT id, k FROM s ORDER BY k, id LIMIT 5) r;
SELECT p_same('SELECT id, k FROM s ORDER BY k, id LIMIT 5', 'SELECT id, k FROM s ORDER BY k + 0, id LIMIT 5');
SELECT p_same('SELECT id, k FROM s WHERE k >= 0 ORDER BY k, id LIMIT 12 OFFSET 3', 'SELECT id, k FROM s WHERE k >= 0 ORDER BY k + 0, id LIMIT 12 OFFSET 3');
-- an index with no tombstone log (track_changes off) names no deleted or moved row: only the heap keeps them out of the LIMIT
CREATE TABLE so (id int, k int, v int) WITH (autovacuum_enabled = false);
CREATE INDEX so_col ON so USING sift_col (id, k, v) WITH (key_order = 'id', track_changes = 'off');
INSERT INTO so SELECT i, i % 1000, i % 7 FROM generate_series(1, 6000) i;
VACUUM (ANALYZE) so;
CREATE INDEX by_k_untracked ON so USING sift_proj (k, id) WITH (base = 'so_col');
DELETE FROM so WHERE k < 3;
UPDATE so SET k = k + 2000 WHERE k BETWEEN 3 AND 4;
SELECT p_plan('SELECT id, k FROM so ORDER BY k, id LIMIT 5') AS served;
SELECT string_agg(id || ':' || k, ' ') FROM (SELECT id, k FROM so ORDER BY k, id LIMIT 5) r;
SELECT p_same('SELECT id, k FROM so ORDER BY k, id LIMIT 5', 'SELECT id, k FROM so ORDER BY k + 0, id LIMIT 5');

-- every qual of the statement holds on the rows given, however many there are; LIMIT 0 of a parameter gives none, a LIMIT and OFFSET past the integers give the rows of the heap
SELECT format('SELECT id, k FROM s WHERE %s AND v = 3 ORDER BY k, id LIMIT 4', string_agg(format('k > %s', i - 40), ' AND ')) AS q FROM generate_series(1, 33) i \gset
SELECT p_plan(:'q') AS many_keys_served, p_same(:'q', replace(:'q', 'ORDER BY k,', 'ORDER BY k + 0,'));
PREPARE s_page(bigint, bigint) AS SELECT id FROM s ORDER BY k, id LIMIT $1 OFFSET $2;
SET plan_cache_mode = force_generic_plan;
EXECUTE s_page(0, 0);
SELECT count(*) FROM (SELECT id FROM s ORDER BY k, id LIMIT 9223372036854775807 OFFSET 9223372036854775806) r;
EXECUTE s_page(9223372036854775807, 5978);
RESET plan_cache_mode;
DEALLOCATE s_page;
-- an order by an operator family the projection does not keep its bytes in is not served from it
CREATE TABLE st (id int, t text COLLATE "C") WITH (autovacuum_enabled = false);
CREATE INDEX st_col ON st USING sift_col (id, t) WITH (key_order = 'id');
INSERT INTO st SELECT i, md5(i::text) FROM generate_series(1, 2000) i;
VACUUM (ANALYZE) st;
CREATE INDEX by_t ON st USING sift_proj (t, id) WITH (base = 'st_col');
SELECT p_plan('SELECT t FROM st ORDER BY t, id LIMIT 3') AS default_order, p_plan('SELECT t FROM st ORDER BY t USING ~<~, id LIMIT 3') AS pattern_order;
RESET enable_seqscan;
RESET enable_bitmapscan;

-- a preaggregate index: a char(n) group key (blank padded equality) is refused; a FILTER on a numeric column is refused, and NaN in rows matches the heap
INSERT INTO w SELECT i, i % 4, 0, 0, 0, 0, 0, 0, 0, i % 2 = 0, i % 13, CASE WHEN i % 2 = 0 THEN 'ab' ELSE 'ab  ' END FROM generate_series(1, 4000) i;
VACUUM (ANALYZE) w;
CREATE INDEX by_label ON w USING sift_preagg (label) WITH (measures = 'count(*)', base = 'w_col');
CREATE INDEX bad_filter ON w USING sift_preagg (a) WITH (measures = 'count(*) FILTER (WHERE n > 5)', granularity = 'granule', base = 'w_col');
CREATE INDEX by_a ON w USING sift_preagg (a) WITH (measures = 'count(*), count(*) FILTER (WHERE flag)', granularity = 'granule', base = 'w_col');
SELECT p_plan('SELECT a, count(*), count(*) FILTER (WHERE flag) FROM w GROUP BY a') AS filter_served,
	p_same('SELECT a, count(*), count(*) FILTER (WHERE flag) FROM w GROUP BY a', 'SELECT a, count(*), count(*) FILTER (WHERE flag) FROM w GROUP BY a');
CREATE INDEX labels_by_a ON w USING sift_preagg (a) WITH (measures = 'count(DISTINCT label)', base = 'w_col');
SELECT p_plan('SELECT label, count(*) FROM w GROUP BY label') AS label_served, p_same('SELECT label, count(*) FROM w GROUP BY label', 'SELECT label, count(*) FROM w GROUP BY label');
SELECT p_plan('SELECT a, count(DISTINCT label) FROM w GROUP BY a') AS distinct_label_served,
	p_same('SELECT a, count(DISTINCT label) FROM w GROUP BY a', 'SELECT a, count(DISTINCT label) FROM w GROUP BY a');
-- nor is a measure of a column whose equality is not its bytes (a nondeterministic collation, a bpchar of no length that keeps its trailing blanks)
CREATE COLLATION pb_nd (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE nd (id int, g int, t text COLLATE pb_nd, c char(4) COLLATE pb_nd, u bpchar) WITH (autovacuum_enabled = false);
CREATE INDEX nd_col ON nd USING sift_col (id, g, t, c, u) WITH (key_order = 'id');
INSERT INTO nd SELECT i, i % 3, CASE WHEN i % 2 = 0 THEN 'Ab' ELSE 'aB' END, CASE WHEN i % 2 = 0 THEN 'Ab' ELSE 'aB  ' END, CASE WHEN i % 2 = 0 THEN 'ab' ELSE 'ab  ' END
	FROM generate_series(1, 3000) i;
VACUUM (ANALYZE) nd;
CREATE INDEX nd_t ON nd USING sift_preagg (g) WITH (measures = 'count(DISTINCT t)', base = 'nd_col');
CREATE INDEX nd_c ON nd USING sift_preagg (g) WITH (measures = 'count(DISTINCT c)', base = 'nd_col');
CREATE INDEX nd_u ON nd USING sift_preagg (g) WITH (measures = 'count(DISTINCT u)', base = 'nd_col');
SELECT p_plan('SELECT g, count(DISTINCT t) FROM nd GROUP BY g') AS nd_text_served, p_plan('SELECT g, count(DISTINCT c) FROM nd GROUP BY g') AS nd_char_served,
	p_plan('SELECT g, count(DISTINCT u) FROM nd GROUP BY g') AS bpchar_served,
	p_same('SELECT g, count(DISTINCT t), count(DISTINCT c), count(DISTINCT u) FROM nd GROUP BY g', 'SELECT g, count(DISTINCT t), count(DISTINCT c), count(DISTINCT u) FROM nd GROUP BY g');
INSERT INTO w SELECT 4000 + i, i % 4, 0, 0, 0, 0, 0, 0, 0, true, CASE WHEN i % 3 = 0 THEN 'NaN'::numeric ELSE i END, 'cd' FROM generate_series(1, 60) i;
SELECT p_plan('SELECT a, count(*), count(*) FILTER (WHERE n > 5) FROM w GROUP BY a') AS numeric_filter_served;
SELECT p_same('SELECT a, count(*), count(*) FILTER (WHERE n > 5) FROM w GROUP BY a', 'SELECT a, count(*), count(*) FILTER (WHERE n > 5) FROM w GROUP BY a');

-- quantile sketches: at most 256 kll columns; a column of the table is never answered by the sketch of an index expression of the same name
SELECT format('CREATE INDEX kq ON w USING sift_col (id) WITH (sketches = ''kll(%s)'')', string_agg(format('c%s', i), ', ')) FROM generate_series(1, 257) i \gexec
CREATE TABLE ke (id int, expr int, v int) WITH (autovacuum_enabled = false);
INSERT INTO ke SELECT i, i, i * 1000 FROM generate_series(1, 2000) i;
CREATE INDEX ke_col ON ke USING sift_col (id, (v + 0)) WITH (sketches = 'kll(expr)');
VACUUM (ANALYZE) ke;
SELECT pg_get_indexdef('ke_col'::regclass, 2, false) AS expression_column;
SELECT sift.approx_percentile('ke', 'expr', 0.5) BETWEEN 900 AND 1100 AS table_column_median;

-- the unnest of a sift_table reads a float leaf as the integers of the cast of the jsonb, as the index does: a number past the integer raises, a NULL is no value; an int[] is read from its
-- image, a NULL element no value
CREATE TABLE tu (id int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('tu', 'doc', 'doc.items[]{qty float8}');
INSERT INTO tu SELECT i, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('qty', i % 9), jsonb_build_object('qty', i % 5))) FROM generate_series(1, 3000) i;
CREATE TABLE ta (id int, arr int4[]) USING sift_table;
INSERT INTO ta SELECT i, ARRAY[i % 9, i % 5] FROM generate_series(1, 3000) i;
VACUUM tu;
VACUUM ta;
\ir test/common/sql/agg/base.sql
CREATE TEMP TABLE uq (n int, q text);
INSERT INTO uq VALUES (1, $$SELECT sum(o.qty), count(o.qty) FROM tu t CROSS JOIN LATERAL jsonb_to_recordset(t.doc -> 'items') o(qty int4)$$),
	(2, $$SELECT sum(o.qty), count(*) FROM tu t CROSS JOIN LATERAL jsonb_to_recordset(t.doc -> 'items') o(qty int8)$$),
	(3, $$SELECT sum(x) AS total, count(x) AS elems, count(*) AS cells FROM ta t CROSS JOIN LATERAL unnest(t.arr) x$$);
SELECT n, runs_in_scan(q) AS pushed, outcome(q, false) = outcome(q, true) AS same, left(outcome(q, true), 60) AS scan FROM uq ORDER BY n;
INSERT INTO tu VALUES (9001, '{"items": [{"qty": 1e12}]}'), (9002, '{"items": [{"qty": null}]}');
INSERT INTO ta VALUES (9001, ARRAY[NULL, 3]::int4[]);
SELECT n, runs_in_scan(q) AS pushed, outcome(q, false) = outcome(q, true) AS same, left(outcome(q, true), 60) AS scan FROM uq ORDER BY n;

DROP TABLE w, s, so, st, nd, ke, tu, ta, uq;
DROP COLLATION pb_nd;
DROP FUNCTION p_plan(text), p_same(text, text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
