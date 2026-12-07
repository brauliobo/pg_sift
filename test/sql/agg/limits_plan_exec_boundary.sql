-- Boundary tests for SiftAgg planner, expression, window, join, parallel and scope limits (at_limit vs over_limit)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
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

CREATE FUNCTION pg_temp.topn_threaded(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'folded by threads' AND l !~ '0 folded by threads' THEN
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

-- agg_topk_items, agg_topk_k, agg_lock_k, agg_text_arms, stream_aggs, stream_filters, pivot_filters, first_cols
SET sift.test_limits = 'agg_topk_items=2,agg_topk_k=3,agg_lock_k=3,agg_text_arms=2,stream_aggs=2,stream_filters=1,pivot_filters=2,first_cols=2';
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
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*), sum(k3) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*), sum(k3), max(k3) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FILTER (WHERE k3 = 1) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, k2, count(*) FILTER (WHERE k3 = 1), count(*) FILTER (WHERE k3 = 2) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FILTER (WHERE k2 = 1), sum(k3) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;
EXPLAIN (COSTS OFF) SELECT k1, count(*) FILTER (WHERE k2 = 0), count(*) FILTER (WHERE k2 = 1), count(*) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;

CREATE TABLE agg_dim (k1 int, k2 int, k3 int, v int);
INSERT INTO agg_dim VALUES (0, 0, 0, 10), (1, 1, 1, 20), (2, 2, 2, 30);
VACUUM ANALYZE agg_dim;
EXPLAIN (COSTS OFF) SELECT DISTINCT ON (b.k1) b.k1, b.k2, d.v FROM agg_b b JOIN agg_dim d ON d.k1 = b.k1 ORDER BY b.k1, b.k2;
EXPLAIN (COSTS OFF) SELECT DISTINCT ON (b.k1) b.k1, b.k2, d.v FROM agg_b b JOIN agg_dim d ON d.k1 = b.k1 ORDER BY b.k1, b.k2, b.k3;
RESET sift.test_limits;

-- winx_keys, win_keys, winx_filters, winx_offset, win_offset
SET sift.test_limits = 'winx_keys=1,win_keys=1,winx_filters=1,winx_offset=2,win_offset=2';
EXPLAIN (COSTS OFF) SELECT id, count(*) OVER (PARTITION BY k1 ORDER BY k2) FROM agg_b ORDER BY id LIMIT 4;
EXPLAIN (COSTS OFF) SELECT id, count(*) OVER (PARTITION BY k1, k3 ORDER BY k2) FROM agg_b ORDER BY id LIMIT 4;
EXPLAIN (COSTS OFF) SELECT id, lag(k1, 2) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
EXPLAIN (COSTS OFF) SELECT id, lag(k1, 3) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
EXPLAIN (COSTS OFF) SELECT id, count(*) FILTER (WHERE k3 = 1) OVER (PARTITION BY k1 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
EXPLAIN (COSTS OFF) SELECT id, count(*) FILTER (WHERE k3 = 1) OVER (PARTITION BY k1 ORDER BY id), count(*) FILTER (WHERE k3 = 2) OVER (PARTITION BY k1 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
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

-- agg_join_keys, star_join_parts
SET sift.test_limits = 'agg_join_keys=2,star_join_parts=2';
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
SELECT pg_temp.topn_threaded('SELECT t, k2 FROM agg_pr ORDER BY t COLLATE "C", id LIMIT 3') AS at_limit_threaded;
SELECT pg_temp.topn_threaded('SELECT t, k2 FROM agg_pr ORDER BY t COLLATE "C", id LIMIT 4') AS over_limit_threaded;
RESET sift.test_limits;
RESET sift.agg_force;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;

-- scope_periods, scope_dim_filters, scope_dim_joins on a real scope-indexed table
SET sift.test_limits = 'f2_granule_rows=50';
CREATE TABLE sc_mem (entity_id int NOT NULL, set_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sc_mem_live ON sc_mem (set_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO sc_mem SELECT e, 1 + (e - 1) / 20, NULL FROM generate_series(1, 40) e;
CREATE TABLE sc_d1 (id int PRIMARY KEY, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sc_d1 SELECT d, (d % 2 = 1) FROM generate_series(1, 10) d;
CREATE TABLE sc_d2 (id int PRIMARY KEY, enabled bool NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sc_d2 SELECT d, (d % 2 = 0) FROM generate_series(1, 10) d;
CREATE TABLE sc_f (id int PRIMARY KEY, entity_id int NOT NULL, d1_id int NOT NULL, d2_id int NOT NULL, dt date NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sc_f SELECT i, 1 + (i % 40), 1 + (i % 10), 1 + (i % 10), DATE '2025-01-01' + (i % 120), i % 50 FROM generate_series(1, 400) i;
CREATE INDEX sc_f_idx ON sc_f USING sift_col (id, entity_id, d1_id, d2_id, dt, v)
	WITH (key_order = 'entity_id, dt', scope = 'set_id: entity_id -> sc_mem(entity_id, set_id)');
ANALYZE sc_mem, sc_d1, sc_d2, sc_f;
RESET sift.test_limits;

SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET sift.agg_force = on;
SET sift.test_limits = 'scope_periods=2,scope_dim_filters=1,scope_dim_joins=1';
EXPLAIN (COSTS OFF) SELECT p.n, count(*) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-01-01', DATE '2025-01-31'), (2, DATE '2025-02-01', DATE '2025-02-28')) p(n, s, e) ON f.dt BETWEEN p.s AND p.e
	WHERE g.set_id = 1 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n;
EXPLAIN (COSTS OFF) SELECT p.n, count(*) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-01-01', DATE '2025-01-31'), (2, DATE '2025-02-01', DATE '2025-02-28'), (3, DATE '2025-03-01', DATE '2025-03-31')) p(n, s, e) ON f.dt BETWEEN p.s AND p.e
	WHERE g.set_id = 1 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n;
EXPLAIN (COSTS OFF) SELECT count(*), sum(f.v) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id WHERE g.set_id = 1 AND g.deleted_at IS NULL AND f.d1_id = 1;
EXPLAIN (COSTS OFF) SELECT count(*), sum(f.v) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id WHERE g.set_id = 1 AND g.deleted_at IS NULL AND f.d1_id = 1 AND f.d2_id = 1;
RESET seq_page_cost;
RESET random_page_cost;
EXPLAIN (COSTS OFF) SELECT count(*), sum(f.v) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id JOIN sc_d1 d1 ON d1.id = f.d1_id WHERE g.set_id = 1 AND g.deleted_at IS NULL AND d1.enabled = true;
EXPLAIN (COSTS OFF) SELECT count(*), sum(f.v) FROM sc_f f JOIN sc_mem g ON g.entity_id = f.entity_id JOIN sc_d1 d1 ON d1.id = f.d1_id JOIN sc_d2 d2 ON d2.id = f.d2_id WHERE g.set_id = 1 AND g.deleted_at IS NULL AND d1.enabled = true AND d2.enabled = true;
RESET sift.test_limits;
RESET sift.agg_force;

RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
DROP TABLE sc_f, sc_d1, sc_d2, sc_mem, agg_pr, agg_dim, agg_b;
DROP EXTENSION pg_sift_test;
