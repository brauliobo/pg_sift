-- Boundary tests for SiftAgg planner, expression, window, join, parallel and scope limits (at_limit vs over_limit)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SELECT current_setting('sift.test_create_format1') AS fmt1 \gset
SET sift.test_create_format1 = off;
\set VERBOSITY terse
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE TABLE agg_b (
	id int PRIMARY KEY,
	k1 int,
	k2 int,
	k3 int,
	f float8,
	n1 numeric(6,2),
	n2 numeric(6,2),
	n3 numeric(6,2),
	txt text,
	doc jsonb,
	arr jsonb
) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO agg_b
SELECT i, i % 3, i % 4, i % 10, (i % 7)::float8,
	(i % 10)::numeric(6,2), ((i + 1) % 10)::numeric(6,2), ((i + 2) % 10)::numeric(6,2),
	CASE WHEN i % 2 = 0 THEN 'alpha' ELSE 'beta' END,
	jsonb_build_object('x', (i * 7) % 13, 'y', i % 2),
	jsonb_build_array(jsonb_build_object('x', (i % 3)::float8, 'y', (i % 4)::float8, 'z', (i % 5)::float8))
FROM generate_series(1, 40) i;
CREATE INDEX agg_b_col ON agg_b USING sift_col (id, k1, k2, k3, f, n1, n2, n3, txt, doc, arr)
	WITH (key_order = 'k1, k2', paths = 'doc.y int, arr[].x float8, arr[].y float8, arr[].z float8');
CREATE INDEX agg_b_bm25 ON agg_b USING sift (txt);
VACUUM (FREEZE, ANALYZE) agg_b;

CREATE FUNCTION pg_temp.regroup_check(q text) RETURNS TABLE (spilled bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE l text; a jsonb; b jsonb;
BEGIN
	spilled := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l LIKE '%Window Regroup Spilled: true%' THEN spilled := true; END IF;
	END LOOP;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

CREATE FUNCTION pg_temp.scan_threaded(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ '[1-9][0-9]* folded by threads' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

-- num_factors: exact numeric product at_limit (2) vs fallback (3), both exact parity
SET sift.test_limits = 'num_factors=2';
EXPLAIN (COSTS OFF) SELECT k1, sum(n1 * n2) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT k1, sum(n1 * n2) FROM agg_b GROUP BY k1 ORDER BY k1;
EXPLAIN (COSTS OFF) SELECT k1, sum(n1 * n2 * n3) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT k1, sum(n1 * n2 * n3) FROM agg_b GROUP BY k1 ORDER BY k1;
RESET sift.test_limits;

-- agg_pattern_bytes: safe constant regex stays on Sift Ordered Scan, over_limit falls back to Sort
SET sift.test_limits = 'agg_pattern_bytes=5';
EXPLAIN (COSTS OFF) SELECT id, k1 FROM agg_b WHERE txt ~ 'alpha' ORDER BY (doc->>'x')::int, id LIMIT 5;
EXPLAIN (COSTS OFF) SELECT id, k1 FROM agg_b WHERE txt ~ 'alphabeta' ORDER BY (doc->>'x')::int, id LIMIT 5;
RESET sift.test_limits;

-- vexpr_regs, vexpr_masks, vexpr_ops, vexpr_args: Sift Streaming Aggregate transitions to Hashed when vexpr refuses
SET sift.test_limits = 'vexpr_regs=2';
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE k1 + k2 > 1 GROUP BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE (k1 + k2) + (k3 + id) > 1 GROUP BY k1, k2;
RESET sift.test_limits;

SET sift.test_limits = 'vexpr_masks=2';
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE k3 = 1 GROUP BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE (k3 = 1 OR id = 2) GROUP BY k1, k2;
RESET sift.test_limits;

SET sift.test_limits = 'vexpr_ops=2';
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE k3 = 1 GROUP BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE k3 = 1 AND id > 0 GROUP BY k1, k2;
RESET sift.test_limits;

SET sift.test_limits = 'vexpr_args=2';
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE coalesce(k1, k2) = 1 GROUP BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b WHERE coalesce(k1, k2, k3) = 1 GROUP BY k1, k2;
RESET sift.test_limits;

-- agg_derived: computed group keys fit at 2 and refuse at 3 (group_key)
SET sift.test_limits = 'agg_derived=2';
EXPLAIN (COSTS OFF) SELECT k1 + 1, k2 + 1, count(*) FROM agg_b GROUP BY k1 + 1, k2 + 1 ORDER BY 1, 2;
SELECT arm, used, slug FROM sift.explain_why('SELECT k1 + 1, k2 + 1, count(*) FROM agg_b GROUP BY k1 + 1, k2 + 1 ORDER BY 1, 2');
EXPLAIN (COSTS OFF) SELECT k1 + 1, k2 + 1, k3 + 1, count(*) FROM agg_b GROUP BY k1 + 1, k2 + 1, k3 + 1 ORDER BY 1, 2, 3;
SELECT arm, used, slug FROM sift.explain_why('SELECT k1 + 1, k2 + 1, k3 + 1, count(*) FROM agg_b GROUP BY k1 + 1, k2 + 1, k3 + 1 ORDER BY 1, 2, 3');
RESET sift.test_limits;

-- arith_tokens, arith_stack on unnest
SET sift.test_limits = 'arith_tokens=3,arith_stack=2';
EXPLAIN (COSTS OFF) SELECT k1, sum((e->>'x')::float8 + (e->>'y')::float8) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
SELECT k1, sum((e->>'x')::float8 + (e->>'y')::float8) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
EXPLAIN (COSTS OFF) SELECT k1, sum(((e->>'x')::float8 + (e->>'y')::float8) * ((e->>'z')::float8 + 1.0)) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
SELECT k1, sum(((e->>'x')::float8 + (e->>'y')::float8) * ((e->>'z')::float8 + 1.0)) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
RESET sift.test_limits;

-- agg_topk_items, agg_topk_k, agg_lock_k, agg_text_arms, pivot_filters, first_cols
SET sift.test_limits = 'agg_topk_items=2,agg_topk_k=3,agg_lock_k=3,agg_text_arms=2,pivot_filters=2,first_cols=2';
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2 LIMIT 3;
EXPLAIN (COSTS OFF) SELECT k1, k2, k3, count(*) FROM agg_b GROUP BY k1, k2, k3 ORDER BY k1, k2, k3 LIMIT 4;
EXPLAIN (COSTS OFF) SELECT k3, count(*) FROM agg_b GROUP BY k3 ORDER BY k3 LIMIT 3;
EXPLAIN (COSTS OFF) SELECT k3, count(*) FROM agg_b GROUP BY k3 ORDER BY k3 LIMIT 4;
EXPLAIN (COSTS OFF) SELECT k3, count(*) FROM agg_b GROUP BY k3 LIMIT 3;
SELECT count(*) FROM (SELECT k3, count(*) FROM agg_b GROUP BY k3 LIMIT 3) q;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FROM agg_b WHERE (txt @@> 'alpha' OR txt @@> 'beta') GROUP BY k1 ORDER BY k1;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FROM agg_b WHERE (txt @@> 'alpha' OR txt @@> 'beta') AND (txt @@> 'alpha' OR txt @@> 'gamma') GROUP BY k1 ORDER BY k1;
RESET seq_page_cost;
RESET random_page_cost;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FILTER (WHERE k2 = 1), sum(k3) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FILTER (WHERE k2 = 0), count(*) FILTER (WHERE k2 = 1), count(*) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;

CREATE TABLE agg_dim (k1 int, k2 int, k3 int, v int);
INSERT INTO agg_dim VALUES (0, 0, 0, 10), (1, 1, 1, 20), (2, 2, 2, 30);
VACUUM ANALYZE agg_dim;
EXPLAIN (COSTS OFF) SELECT DISTINCT ON (b.k1) b.k1, b.k2, d.v FROM agg_b b JOIN agg_dim d ON d.k1 = b.k1 ORDER BY b.k1, b.k2;
EXPLAIN (COSTS OFF) SELECT DISTINCT ON (b.k1) b.k1, b.k2, d.v FROM agg_b b JOIN agg_dim d ON d.k1 = b.k1 ORDER BY b.k1, b.k2, b.k3;
RESET sift.test_limits;

-- winx_offset, win_offset
SET sift.test_limits = 'winx_offset=2,win_offset=2';
EXPLAIN (COSTS OFF) SELECT id, lag(k1, 2) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
EXPLAIN (COSTS OFF) SELECT id, lag(k1, 3) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
RESET sift.test_limits;

-- win_regroup_rows, win_regroup_groups: genuine live spill boundary (at_limit stays in memory, over_limit spills with parity)
SET sift.test_limits = 'win_regroup_rows=10,win_regroup_groups=4';
SELECT * FROM pg_temp.regroup_check('SELECT id, k2, sum(k1) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b WHERE id <= 10 ORDER BY id');
SELECT * FROM pg_temp.regroup_check('SELECT id, k2, sum(k1) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6');
RESET sift.test_limits;

SET sift.test_limits = 'win_regroup_rows=40,win_regroup_groups=2';
SELECT * FROM pg_temp.regroup_check('SELECT id, k2, sum(k1) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b WHERE k2 < 2 ORDER BY id LIMIT 6');
SELECT * FROM pg_temp.regroup_check('SELECT id, k2, sum(k1) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6');
RESET sift.test_limits;

-- float_sum_rows: at_limit succeeds, over_limit raises 22003
SET sift.test_limits = 'float_sum_rows=10';
SELECT sum(f) FROM agg_b WHERE id <= 9;
SELECT sum(f) FROM agg_b WHERE id <= 12;
RESET sift.test_limits;

-- star_join_parts
SET sift.test_limits = 'star_join_parts=2';
EXPLAIN (COSTS OFF) SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 GROUP BY d.v ORDER BY d.v;
EXPLAIN (COSTS OFF) SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 AND b.k3 = d.k3 GROUP BY d.v ORDER BY d.v;
SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 GROUP BY d.v ORDER BY d.v;
SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 AND b.k3 = d.k3 GROUP BY d.v ORDER BY d.v;
RESET sift.test_limits;

-- par_dist: Gather + Parallel Custom Scan at 1 distinct vs serial at 2 distincts
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SET sift.test_limits = 'par_dist=1';
EXPLAIN (COSTS OFF) SELECT count(DISTINCT k1) FROM agg_b;
EXPLAIN (COSTS OFF) SELECT count(DISTINCT k1), count(DISTINCT k2) FROM agg_b;
RESET sift.test_limits;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET sift.test_agg_par_min_rows;

-- par_rows_k: 25 granules with compute threads enabled at LIMIT 3, disabled at LIMIT 4
SET sift.test_limits = 'f2_granule_rows=4';
CREATE TABLE agg_pr (id int PRIMARY KEY, k1 int, k2 int, t text) WITH (autovacuum_enabled = false);
INSERT INTO agg_pr SELECT i, i % 3, i % 4, 'k' || lpad(((i * 7) % 100)::text, 3, '0') FROM generate_series(1, 100) i;
VACUUM (FREEZE, ANALYZE) agg_pr;
CREATE INDEX agg_pr_col ON agg_pr USING sift_col (id, k1, k2, t);
RESET sift.test_limits;

SET parallel_setup_cost = 100000;
SET sift.agg_force = on;
SET sift.test_limits = 'par_rows_k=3';
SELECT pg_temp.scan_threaded('SELECT t, k2 FROM agg_pr ORDER BY t COLLATE "C", id LIMIT 3') AS at_limit_threaded;
SELECT pg_temp.scan_threaded('SELECT t, k2 FROM agg_pr ORDER BY t COLLATE "C", id LIMIT 4') AS over_limit_threaded;
RESET sift.test_limits;
RESET sift.agg_force;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;

-- The compute-thread scan reads Format 2 morsels.
\pset format unaligned
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 100000;
SET work_mem = '64MB';

CREATE TABLE t (
	id int, a int, b int, c int, d int, e int, f int, g int, h int, i int, j int,
	k bigint, l float8, m text COLLATE "C"
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('t'::regclass, 'preagg', 'off');
INSERT INTO t
SELECT x, x % 3, x % 5, x % 7, x % 11, x % 13, x % 17, x % 19,
	nullif(x % 23, 0), x % 29, x % 31, x::bigint - 3000, (x % 101) / 4.0,
	CASE WHEN x % 19 <> 0 THEN (x % 17)::text END
FROM generate_series(1, 6144) x;
VACUUM (FREEZE, ANALYZE) t;
RESET sift.test_limits;

CREATE FUNCTION pg_temp.par_scan_check(q text, ordered boolean DEFAULT false)
RETURNS TABLE (threaded boolean, serial boolean, parity boolean) LANGUAGE plpgsql AS $$
DECLARE a text; b text; rows_sql text;
BEGIN
	rows_sql := 'SELECT string_agg(r::text, E''\n''' ||
		CASE WHEN ordered THEN '' ELSE ' ORDER BY r::text COLLATE "C"' END || ') FROM (' || q || ') r';
	SET LOCAL sift.parallel_scan = on;
	threaded := pg_temp.scan_threaded(q);
	EXECUTE rows_sql INTO a;
	SET LOCAL sift.parallel_scan = off;
	serial := NOT pg_temp.scan_threaded(q);
	EXECUTE rows_sql INTO b;
	SET LOCAL sift.parallel_scan = on;
	parity := a IS NOT NULL AND a = b;
	RETURN NEXT;
END $$;

SELECT n, p.* FROM (VALUES
	(6, 'SELECT a, b, c, d, h, m, count(*) FROM t GROUP BY a, b, c, d, h, m'),
	(8, 'SELECT a, b, c, d, e, f, h, m, count(*) FROM t GROUP BY a, b, c, d, e, f, h, m'),
	(20, 'SELECT a, sum(b), avg(b), min(b), max(b), sum(c), avg(c), min(c), max(c),
		sum(d), avg(d), min(d), max(d), sum(e), avg(e), min(e), max(e), sum(k), avg(k), sum(l), max(l) FROM t GROUP BY a'),
	(10, 'SELECT a, count(*) FROM t WHERE m NOT LIKE ''%0%'' AND m NOT LIKE ''%10%'' AND m NOT LIKE ''%11%''
		AND m NOT LIKE ''%12%'' AND m NOT LIKE ''%13%'' AND m NOT LIKE ''%14%'' AND m NOT LIKE ''%15%''
		AND m NOT LIKE ''%16%'' AND m NOT LIKE ''%17%'' AND m NOT LIKE ''%18%'' GROUP BY a'),
	(19, 'SELECT a, count(DISTINCT b), sum(b), avg(b), sum(c), avg(c), sum(d), avg(d), sum(e), avg(e), sum(f), avg(f),
		sum(g), avg(g), sum(h), avg(h), sum(i), avg(i), sum(j), avg(j) FROM t GROUP BY a')
) v(n, q) CROSS JOIN LATERAL pg_temp.par_scan_check(q) p ORDER BY n;

SELECT n, p.* FROM (VALUES
	(5, 'SELECT id, a, b, h, m FROM t ORDER BY a, m DESC NULLS FIRST, h NULLS LAST, b DESC, id LIMIT 9'),
	(12, 'SELECT id, a, b, h, m FROM t ORDER BY a, m, h, b, c, d, e, f, g, i, j, id LIMIT 9')
) v(n, q) CROSS JOIN LATERAL pg_temp.par_scan_check(q, true) p ORDER BY n;

SET sift.test_limits = 'par_group_keys=6,par_group_sums=4,par_rows_keys=5';
SELECT pg_temp.scan_threaded('SELECT a, b, c, d, h, m, count(*) FROM t GROUP BY a, b, c, d, h, m') AS keys_at_limit,
	pg_temp.scan_threaded('SELECT a, b, c, d, e, h, m, count(*) FROM t GROUP BY a, b, c, d, e, h, m') AS keys_over_limit,
	pg_temp.scan_threaded('SELECT a, sum(b), avg(c) FROM t GROUP BY a') AS sums_at_limit,
	pg_temp.scan_threaded('SELECT a, sum(b), avg(c), min(d) FROM t GROUP BY a') AS sums_over_limit,
	pg_temp.scan_threaded('SELECT id FROM t ORDER BY a, m, h, b, id LIMIT 9') AS rows_at_limit,
	pg_temp.scan_threaded('SELECT id FROM t ORDER BY a, m, h, b, c, id LIMIT 9') AS rows_over_limit;
RESET sift.test_limits;

DROP TABLE t;
RESET sift.test_create_format1;
RESET sift.agg_force;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET work_mem;
\pset format aligned
RESET sift.test_create_format1;
RESET sift.agg_force;
-- Scope summaries size their query state from the filters, joins, groups and periods.
SET sift.test_create_format1 = off;

SET sift.agg_force = on;
SET jit = off;
CREATE TABLE sc_p (k int NOT NULL, m int NOT NULL, PRIMARY KEY (k, m));
INSERT INTO sc_p SELECT 1, i FROM generate_series(1, 20) i;
CREATE TABLE sc_d (id int PRIMARY KEY, a int, b int, c int, d int, e int, f int, g int);
INSERT INTO sc_d SELECT i, i % 2, i % 3, i % 4, i % 5, i % 6, i % 7, i % 8
FROM generate_series(1, 4) i;
CREATE TABLE sc_f (id int PRIMARY KEY, m int NOT NULL, d1 int, dt date NOT NULL, v int);
INSERT INTO sc_f
SELECT i, 1 + i % 20, 1 + i % 5, DATE '2025-01-01' + i % 120, i % 50
FROM generate_series(1, 1200) i;
CREATE INDEX sc_f_idx ON sc_f USING sift_col (id, m, d1, dt, v)
	WITH (key_order = 'm, dt', scope = 'k: m -> sc_p(m, k)');
VACUUM (FREEZE, ANALYZE) sc_p, sc_d, sc_f;

CREATE FUNCTION pg_temp.scope_check(q text) RETURNS TABLE (summary bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE plan jsonb; a jsonb; b jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	summary := jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Stored summary")');
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	parity := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

\pset format unaligned
SELECT * FROM pg_temp.scope_check($q$
	SELECT count(*), sum(f.v) FROM sc_f f JOIN sc_p p USING (m)
	WHERE p.k = 1 AND f.d1 <> 0 AND f.d1 <> 4 AND f.d1 <> 5 AND f.d1 <> 6 AND f.d1 <> 7
$q$);

SELECT * FROM pg_temp.scope_check($q$
	SELECT a.a, a.b, a.c, a.d, a.e, a.f, a.g, count(*) AS n, count(*) FILTER (WHERE b.a = 1) AS n1, count(*) FILTER (WHERE coalesce(c.b, 1) = 1) AS n2, sum(f.v)
	FROM sc_f f JOIN sc_p p USING (m)
	LEFT JOIN sc_d a ON a.id = f.d1 LEFT JOIN sc_d b ON b.id = f.d1 LEFT JOIN sc_d c ON c.id = f.d1
	WHERE p.k = 1 GROUP BY 1, 2, 3, 4, 5, 6, 7
$q$);

SET join_collapse_limit = 16;
SELECT * FROM pg_temp.scope_check($q$
	SELECT d9.a, d9.b, d9.c, d9.d, d9.e, d9.f, d9.g, count(*), sum(f.v)
	FROM sc_f f JOIN sc_p p USING (m)
	JOIN sc_d d1 ON d1.id = p.k JOIN sc_d d2 ON d2.id = d1.a JOIN sc_d d3 ON d3.id = d2.a
	JOIN sc_d d4 ON d4.id = d3.a JOIN sc_d d5 ON d5.id = d4.a JOIN sc_d d6 ON d6.id = d5.a
	JOIN sc_d d7 ON d7.id = d6.a JOIN sc_d d8 ON d8.id = d7.a JOIN sc_d d9 ON d9.id = d8.a
	GROUP BY 1, 2, 3, 4, 5, 6, 7
$q$);
RESET join_collapse_limit;

WITH labels AS (
	SELECT string_agg('c' || i, ', ' ORDER BY i) AS cols FROM generate_series(1, 18) i
), periods AS (
	SELECT string_agg(format('(%s, %L::date, %L::date, %L::interval)',
		(SELECT string_agg((i * j)::text, ', ' ORDER BY j) FROM generate_series(1, 18) j),
		DATE '2025-01-01' + 3 * i, DATE '2025-01-04' + 3 * i, i || ' days'), ', ' ORDER BY i) AS rows
	FROM generate_series(1, 21) i
)
SELECT r.* FROM labels l, periods p, LATERAL pg_temp.scope_check(format($q$
	SELECT %1$s, date_trunc('month', f.dt::timestamp) + w.iv AS t, count(*), sum(f.v)
	FROM sc_f f JOIN sc_p p USING (m)
	JOIN (VALUES %2$s) w(%1$s, lo, hi, iv) ON f.dt >= w.lo AND f.dt < w.hi
	WHERE p.k = 1 GROUP BY %1$s, t
$q$, l.cols, p.rows)) r;
\pset format aligned
RESET sift.test_create_format1;
RESET sift.agg_force;
RESET jit;

CREATE FUNCTION pg_temp.check_rows(q text, node text, want bool DEFAULT true)
RETURNS TABLE (plan_ok bool, same_rows bool) LANGUAGE plpgsql AS $$
DECLARE plan json; a jsonb; b jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
	plan_ok := (strpos(plan::text, node) > 0) = want;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	same_rows := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;

SET sift.test_create_format1 = :'fmt1';
\pset format unaligned
SET sift.agg_force = on;
SET jit = off;
CREATE TABLE t1 (id int PRIMARY KEY, k1 int, k2 int, k3 int, k4 int, k5 int, k6 int, k7 int, k8 int, k9 int, k10 int, v int) USING sift_table;
SELECT sift.table_set_option('t1', 'key_order', 'k1, k2, k3, k4, k5, k6') IS NOT NULL;
INSERT INTO t1
SELECT i, i / 24 % 2, i / 12 % 2, i / 6 % 2, i / 3 % 2, i % 2, NULLIF(i / 2 % 2, 1),
       i % 5, i % 7, i % 11, i % 13, i % 6
FROM generate_series(0, 1535) i;
CREATE TABLE t2 AS SELECT * FROM t1 WHERE id % 2 = 0;
CREATE TABLE t3 AS SELECT DISTINCT k1, k2, k3, k4, k5, k6, (k1 + k2) AS v FROM t1;
SELECT sift.table_maintain('t1') IS NOT NULL;
CREATE INDEX t2_idx ON t2 USING sift_col (id, k1, k2, k3, k4, k5, k6, k7, k8, k9, k10, v);
VACUUM (FREEZE, ANALYZE) t1, t2, t3;

-- Six grouping keys, twenty value slots, and six filters. Format 1 provides unsorted batches.
SELECT r.* FROM pg_temp.check_rows(
	'SELECT k1,k2,k3,k4,k5,k6,' ||
	(SELECT string_agg(format('sum(k%s) FILTER (WHERE v = %s) AS c%s', 7 + (i - 1) / 6, (i - 1) % 6, i), ',')
	 FROM generate_series(1, 20) i) ||
	' FROM t1 GROUP BY k1,k2,k3,k4,k5,k6', 'Sift Streaming Aggregate', NOT :'fmt1'::bool) r;

-- Wide partitions, ordering, output tuples, and window functions, including framed and filtered functions.
WITH q AS (
	SELECT 'SELECT t1.*,' || string_agg(format('lag(v,%s) OVER w AS c%s', i, i), ',') AS a,
	       'SELECT t1.*,' || string_agg(format('nth_value(v,%s) OVER w AS c%s', i, i), ',') AS b,
	       'SELECT t1.*,' || string_agg(format('count(*) FILTER (WHERE v <= %s) OVER w AS c%s', i % 7, i), ',') AS c
	FROM generate_series(1, 20) i
), w AS (
	SELECT ' FROM t1 WINDOW w AS (PARTITION BY k1,k2,k3,k4,k5,k6 ORDER BY k7,k8,k9,k10,v,id' AS s
)
SELECT v.n, r.* FROM q, w, LATERAL (VALUES (1, a || s || ')'),
	(2, b || s || ' ROWS BETWEEN 2 PRECEDING AND 1 FOLLOWING)'),
	(3, c || s || ')'), (4, replace(c || s || ')', 't1', 't2'))) v(n, query), pg_temp.check_rows(v.query, 'Sift Window') r ORDER BY v.n;

SELECT r.* FROM pg_temp.check_rows(
	'SELECT id,' || (SELECT string_agg(format('count(*) FILTER (WHERE id <= %s) OVER w AS c%s', i, i), ',')
	 FROM generate_series(1, 65) i) ||
	' FROM t1 WINDOW w AS (PARTITION BY k1 ORDER BY id)', 'Sift Window') r;

SET work_mem = '64kB';
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SELECT r.* FROM pg_temp.check_rows(
	'SELECT a.id, b.id AS id2 FROM t1 a JOIN t2 b USING (k1,k2,k3,k4,k5,k6,k7,k8,k9,k10)', 'Sift Hash Join') r;
RESET work_mem;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_nestloop;

SELECT r.* FROM pg_temp.check_rows(
	'SELECT b.v, count(*), sum(a.id) FROM t1 a JOIN t3 b USING (k1,k2,k3,k4,k5,k6) GROUP BY b.v', 'Lookup Joins') r;

CREATE TABLE t4 (id int PRIMARY KEY, k1 int NOT NULL, j jsonb NOT NULL) USING sift_table;
INSERT INTO t4 SELECT id, k1, jsonb_build_array(jsonb_build_object('k', k2::text, 'v', id)) FROM agg_b;
VACUUM (FREEZE, ANALYZE) t4;

-- Eleven subquery wrappers before a window, with a predicate on a non-partition column.
SELECT r.* FROM pg_temp.check_rows(
	'WITH c AS MATERIALIZED (SELECT k1, x.k, x.v FROM t4 CROSS JOIN LATERAL jsonb_to_recordset(j) AS x(k text, v int)), ' ||
	'g AS (SELECT k1,k,sum(v) AS v FROM c GROUP BY k1,k UNION ALL SELECT k1,NULL,sum(v) FROM c GROUP BY k1) ' ||
	'SELECT * FROM (' || repeat('SELECT * FROM (', 11) ||
	'SELECT k1,k,v,jsonb_agg(v) OVER (PARTITION BY k1 ORDER BY k NULLS FIRST ' ||
	'ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS s FROM g' ||
	repeat(') q', 12) || ' WHERE k IS NULL', '"CTE Name": "c"', false) r;

-- Four lateral subquery wrappers around a correlated set returning function.
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
WITH q AS (
	SELECT ' FROM c INNER JOIN LATERAL (' || repeat('SELECT * FROM LATERAL (', 3) ||
	       'SELECT k, v FROM jsonb_to_recordset(c.j) AS x(k text, v int) WHERE v IS NOT NULL' ||
	       repeat(') q', 4) || ' ON true' AS s
)
SELECT r.* FROM q, pg_temp.check_rows(
	'WITH c AS MATERIALIZED (SELECT id, k1, j FROM t4 WHERE (j -> 0 ->> ''v'')::int > 0) ' ||
	'SELECT q.k, count(c.k1)' || s || ' GROUP BY q.k UNION ALL SELECT NULL::text, count(c.k1)' || s, '"CTE Name": "c"', false) r;
RESET seq_page_cost;
RESET random_page_cost;

\pset format aligned
RESET jit;
RESET sift.agg_force;
DROP TABLE t1, t2, t3, t4;

RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
DROP TABLE sc_f, sc_d, sc_p, agg_pr, agg_dim, agg_b;
DROP EXTENSION pg_sift_test;
