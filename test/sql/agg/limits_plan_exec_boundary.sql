-- Boundary tests for SiftAgg planner, expression, window, join, parallel and scope limits (at_limit vs over_limit)
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
\set VERBOSITY terse
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

CREATE TABLE agg_b (id int PRIMARY KEY, k1 int, k2 int, k3 int, f float8, n1 numeric(6,2), n2 numeric(6,2), n3 numeric(6,2), txt text, arr jsonb);
INSERT INTO agg_b
SELECT i, i % 3, i % 4, i % 5, (i % 7)::float8,
	(i % 10)::numeric(6,2), ((i + 1) % 10)::numeric(6,2), ((i + 2) % 10)::numeric(6,2),
	CASE WHEN i % 2 = 0 THEN 'alpha' ELSE 'beta' END,
	jsonb_build_array(jsonb_build_object('x', (i % 3)::float8, 'y', (i % 4)::float8, 'z', (i % 5)::float8))
FROM generate_series(1, 40) i;
CREATE INDEX agg_b_col ON agg_b USING sift_col (id, k1, k2, k3, f, n1, n2, n3, txt, arr)
	WITH (paths = 'arr[].x float8, arr[].y float8, arr[].z float8');
CREATE INDEX agg_b_bm25 ON agg_b USING sift (txt);
VACUUM (FREEZE, ANALYZE) agg_b;

-- num_factors, vexpr_regs, vexpr_masks, vexpr_ops, vexpr_args, agg_pattern_bytes
SET sift.test_limits = 'num_factors=2,vexpr_regs=3,vexpr_masks=2,vexpr_ops=4,vexpr_args=2,agg_pattern_bytes=5';
SELECT k1, sum(n1 * n2) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT k1, sum(n1 * n2 * n3) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT count(*) FROM agg_b WHERE txt ~ 'alpha';
SELECT count(*) FROM agg_b WHERE txt ~ 'alphabeta';
SELECT k1, count(*) FILTER (WHERE coalesce(k2, k3) = 1) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT k1, count(*) FILTER (WHERE coalesce(k2, k3, id) = 1) FROM agg_b GROUP BY k1 ORDER BY k1;
RESET sift.test_limits;

-- arith_tokens, arith_stack on unnest
SET sift.test_limits = 'arith_tokens=3,arith_stack=2';
SELECT k1, sum((e->>'x')::float8 + (e->>'y')::float8) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
SELECT k1, sum(((e->>'x')::float8 + (e->>'y')::float8) * ((e->>'z')::float8 + 1.0)) FROM agg_b, jsonb_array_elements(arr) e GROUP BY k1 ORDER BY k1;
RESET sift.test_limits;

-- agg_topk_items, agg_topk_k, agg_lock_k, agg_text_arms, stream_aggs, stream_filters, pivot_filters, first_cols
SET sift.test_limits = 'agg_topk_items=2,agg_topk_k=3,agg_lock_k=3,agg_text_arms=2,stream_aggs=2,stream_filters=1,pivot_filters=2,first_cols=2';
SELECT k1, k2, count(*) FROM agg_b GROUP BY k1, k2 ORDER BY k1, k2 LIMIT 3;
SELECT k1, k2, k3, count(*) FROM agg_b GROUP BY k1, k2, k3 ORDER BY k1, k2, k3 LIMIT 4;
SELECT k1, count(*) FROM agg_b GROUP BY k1 LIMIT 3;
SELECT k1, count(*) FROM agg_b WHERE txt @@> 'alpha OR beta' GROUP BY k1 ORDER BY k1;
SELECT k1, count(*) FROM agg_b WHERE txt @@> '(alpha OR beta) AND (alpha OR gamma OR delta)' GROUP BY k1 ORDER BY k1;
SELECT k1, count(*) FILTER (WHERE k2 = 1), sum(k3) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT k1, count(*) FILTER (WHERE k2 = 0), count(*) FILTER (WHERE k2 = 1), count(*) FILTER (WHERE k2 = 2) FROM agg_b GROUP BY k1 ORDER BY k1;
SELECT DISTINCT ON (k1) k1, k2 FROM agg_b ORDER BY k1, k2;
SELECT DISTINCT ON (k1) k1, k2, k3 FROM agg_b ORDER BY k1, k2, k3;
RESET sift.test_limits;

-- winx_keys, winx_filters, winx_offset, win_offset, win_regroup_rows, win_regroup_groups
SET sift.test_limits = 'winx_keys=1,winx_filters=1,winx_offset=2,win_offset=2';
SELECT id, lag(k1, 2) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
SELECT id, lag(k1, 3) OVER (PARTITION BY k2 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
SELECT id, count(*) FILTER (WHERE k3 = 1) OVER (PARTITION BY k1 ORDER BY id) FROM agg_b ORDER BY id LIMIT 6;
RESET sift.test_limits;

-- float_sum_rows: at_limit succeeds, over_limit raises 22003
SET sift.test_limits = 'float_sum_rows=10';
SELECT sum(f) FROM agg_b WHERE id <= 9;
SELECT sum(f) FROM agg_b WHERE id <= 12;
RESET sift.test_limits;

-- agg_join_keys, star_join_parts
CREATE TABLE agg_dim (k1 int, k2 int, k3 int, v int);
INSERT INTO agg_dim VALUES (0, 0, 0, 10), (1, 1, 1, 20), (2, 2, 2, 30);
VACUUM ANALYZE agg_dim;
SET sift.test_limits = 'agg_join_keys=2,star_join_parts=2';
SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 GROUP BY d.v ORDER BY d.v;
SELECT d.v, count(*) FROM agg_b b JOIN agg_dim d ON b.k1 = d.k1 AND b.k2 = d.k2 AND b.k3 = d.k3 GROUP BY d.v ORDER BY d.v;
RESET sift.test_limits;

-- par_dist, par_rows_k
SET sift.test_limits = 'par_dist=1,par_rows_k=3';
SELECT count(DISTINCT k1) FROM agg_b;
SELECT count(DISTINCT k1), count(DISTINCT k2) FROM agg_b;
SELECT id, k1 FROM agg_b ORDER BY id LIMIT 3;
SELECT id, k1 FROM agg_b ORDER BY id LIMIT 4;
RESET sift.test_limits;

-- scope_periods, scope_dim_filters, scope_dim_joins
SET sift.test_limits = 'scope_periods=2,scope_dim_filters=1,scope_dim_joins=1';
SELECT count(*) FROM agg_b WHERE id IN (1, 2);
SELECT count(*) FROM agg_b WHERE id IN (1, 2, 3);
RESET sift.test_limits;

RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;
RESET max_parallel_workers_per_gather;
DROP TABLE agg_dim, agg_b;
DROP EXTENSION pg_sift_test;
