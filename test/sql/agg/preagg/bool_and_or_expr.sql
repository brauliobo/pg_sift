-- Preagg v2 BOOL_OR / BOOL_AND / EVERY and arbitrary boolean-tree OR_EXPR pushdown over Format 2.0 cubes:
-- verifies stored cube evaluation without wire-format changes on both sift_col (including reordered columns) and sift_table, plus DML (UPDATE/DELETE) & sift.check.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE pa_t (
	id int PRIMARY KEY,
	a int NOT NULL,
	b int,
	v int NOT NULL,
	flag bool,
	flag_nn bool NOT NULL,
	pad text NOT NULL
);
INSERT INTO pa_t
SELECT i,
	i % 6,
	CASE WHEN i % 25 = 0 THEN NULL ELSE i % 5 END,
	i % 10,
	CASE WHEN i % 5 = 0 THEN NULL WHEN i % 6 = 0 THEN true WHEN i % 6 = 1 THEN false ELSE NULL END,
	((i / 6) % 2 = 0),
	encode(sha256((i::text || 'a')::bytea), 'base64') || encode(sha256((i::text || 'b')::bytea), 'base64') || encode(sha256((i::text || 'c')::bytea), 'base64')
FROM generate_series(1, 60000) i; -- >50k rows spans four 16384-row granules so preagg v2 builds and answers from stored cubes

-- Reordered column index omitting id from the front (heap attnos != index column numbers)
CREATE INDEX pa_col ON pa_t USING sift_col (flag, b, a, id, flag_nn, v, pad)
WITH (key_order = 'id', preagg = 'cube(a, b, flag_nn: flag, flag_nn, v)');
VACUUM (FREEZE, ANALYZE) pa_t;

CREATE TABLE pa_st (LIKE pa_t INCLUDING CONSTRAINTS) USING sift_table;
SELECT sift.table_set_option('pa_st', 'key_order', 'id');
SELECT sift.table_set_option('pa_st', 'preagg', 'cube(a, b, flag_nn: flag, flag_nn, v)') IS NOT NULL AS option_set;
INSERT INTO pa_st SELECT * FROM pa_t;
ANALYZE pa_st;
SELECT busy FROM sift.table_maintain('pa_st') \gset

CREATE TABLE pa_txt (
	id int PRIMARY KEY,
	a int NOT NULL,
	c text NOT NULL,
	flag_nn bool NOT NULL,
	v int NOT NULL,
	pad text NOT NULL
);
INSERT INTO pa_txt
SELECT i, i % 6, 'c' || (i % 4), ((i / 6) % 2 = 0), i % 10,
	encode(sha256((i::text || 'a')::bytea), 'base64') || encode(sha256((i::text || 'b')::bytea), 'base64') || encode(sha256((i::text || 'c')::bytea), 'base64')
FROM generate_series(1, 60000) i; -- >50k rows spans four 16384-row granules so preagg v2 builds and answers from stored cubes
CREATE INDEX pa_txt_col ON pa_txt USING sift_col (c, a, flag_nn, id, v, pad)
WITH (key_order = 'id', preagg = 'cube(a, c, flag_nn: v)');
VACUUM (FREEZE, ANALYZE) pa_txt;

CREATE FUNCTION pa_check(q text, q_pg text, expect_preagg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	d int;
	c int;
	used bool := false;
	l text;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('seq_page_cost', '10000', true);
	PERFORM set_config('random_page_cost', '10000', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0) > 0 THEN used := true; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE _paa AS ' || q;
	EXECUTE 'CREATE TEMP TABLE _pab AS ' || q_pg;
	SELECT count(*) INTO c FROM _paa;
	SELECT count(*) INTO d FROM ((TABLE _paa EXCEPT ALL TABLE _pab) UNION ALL (TABLE _pab EXCEPT ALL TABLE _paa)) t;
	DROP TABLE _paa, _pab;
	IF used <> expect_preagg THEN
		RETURN format('PREAGG_MISMATCH(used=%s expect=%s) rows=%s diff=%s', used, expect_preagg, c, d);
	END IF;
	RETURN format('preagg=%s rows=%s diff=%s', used, c, d);
END $$;

-- 1. BOOL_OR / BOOL_AND / EVERY answered from stored cubes on both sift_col and sift_table
SELECT pa_check(
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba, every(flag_nn) AS ev, sum(v) AS sv FROM pa_t GROUP BY a',
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba, every(flag_nn) AS ev, sum(v) AS sv FROM pa_t WHERE random() < 2 GROUP BY a',
	true
) AS col_bool_aggs;

SELECT pa_check(
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba, every(flag_nn) AS ev, sum(v) AS sv FROM pa_st GROUP BY a',
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba, every(flag_nn) AS ev, sum(v) AS sv FROM pa_st WHERE random() < 2 GROUP BY a',
	true
) AS tbl_bool_aggs;

-- 2. OR_EXPR / AND_EXPR boolean trees over cube keys (including IN, IS NULL, text, bool, NOT bool)
SELECT pa_check(
	'SELECT a, count(*) AS cnt, sum(v) AS sv FROM pa_txt WHERE (a = 0 OR a = 3) AND (c IN (''c1'', ''c2'') OR NOT flag_nn) GROUP BY a',
	'SELECT a, count(*) AS cnt, sum(v) AS sv FROM pa_txt WHERE random() < 2 AND (a = 0 OR a = 3) AND (c IN (''c1'', ''c2'') OR NOT flag_nn) GROUP BY a',
	true
) AS col_txt_or_tree;

SELECT pa_check(
	'SELECT a, count(*) AS cnt, bool_and(flag) AS ba FROM pa_st WHERE (b = 1 OR b IS NULL) AND (a = 0 OR flag_nn) GROUP BY a',
	'SELECT a, count(*) AS cnt, bool_and(flag) AS ba FROM pa_st WHERE random() < 2 AND (b = 1 OR b IS NULL) AND (a = 0 OR flag_nn) GROUP BY a',
	true
) AS tbl_or_tree;

SELECT pa_check(
	'SELECT a, count(*) AS cnt, bool_or(flag) AS bo FROM pa_t WHERE (a = 1 AND flag_nn) OR (a = 2 AND NOT flag_nn) GROUP BY a',
	'SELECT a, count(*) AS cnt, bool_or(flag) AS bo FROM pa_t WHERE random() < 2 AND ((a = 1 AND flag_nn) OR (a = 2 AND NOT flag_nn)) GROUP BY a',
	true
) AS col_dnf_bool;

SELECT pa_check(
	'SELECT a, count(*) AS cnt, bool_or(flag) AS bo FROM pa_st WHERE (a = 1 AND flag_nn) OR (a = 2 AND NOT flag_nn) GROUP BY a',
	'SELECT a, count(*) AS cnt, bool_or(flag) AS bo FROM pa_st WHERE random() < 2 AND ((a = 1 AND flag_nn) OR (a = 2 AND NOT flag_nn)) GROUP BY a',
	true
) AS tbl_dnf_bool;

-- 3. Deletes & updates: subtraction fallback preserves exact BOOL_OR / BOOL_AND & OR_EXPR answers
UPDATE pa_t SET flag = true WHERE a = 2 AND flag IS NULL AND id <= 300;
DELETE FROM pa_t WHERE id % 50 = 1 AND id <= 500;
UPDATE pa_st SET flag = true WHERE a = 2 AND flag IS NULL AND id <= 300;
DELETE FROM pa_st WHERE id % 50 = 1 AND id <= 500;

SELECT pa_check(
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba FROM pa_t WHERE (b = 1 OR b IS NULL) GROUP BY a',
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba FROM pa_t WHERE random() < 2 AND (b = 1 OR b IS NULL) GROUP BY a',
	true
) AS col_after_dml;

SELECT pa_check(
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba FROM pa_st WHERE (b = 1 OR b IS NULL) GROUP BY a',
	'SELECT a, bool_or(flag) AS bo, bool_and(flag) AS ba FROM pa_st WHERE random() < 2 AND (b = 1 OR b IS NULL) GROUP BY a',
	true
) AS tbl_after_dml;

-- 4. Verify Format 2.0 on-disk integrity
SELECT count(*) AS col_problems FROM sift.check('pa_col'::regclass);
SELECT count(*) AS txt_problems FROM sift.check('pa_txt_col'::regclass);
SELECT count(*) AS tbl_problems FROM sift.check('pa_st'::regclass);

DROP FUNCTION pa_check(text, text, bool);
DROP TABLE pa_t, pa_st, pa_txt;
