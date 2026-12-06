-- Self-test of the 4-flavor parity harness in pg_sift_helpers (set_format, make_twins, assert_parity).
-- Runs identically regardless of whether the cluster booted with SIFT_FORMAT=2 or SIFT_FORMAT=1.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

-- 1. set_format: switch cleanly between Format 1 and Format 2 without RESET traps
SELECT sift_helpers.set_format(1);
SELECT current_setting('sift.test_create_format1') AS fmt1_guc;
SELECT sift_helpers.set_format(2);
SELECT current_setting('sift.test_create_format1') AS fmt2_guc;
SELECT left(sift_helpers.statement_outcome('SELECT sift_helpers.set_format(3)'), 5) AS bad_fmt_state;

-- 2. make_twins: build all 4 flavors (F2/F1 x sift_col/sift_table) in one call while preserving the caller's GUC
SELECT sift_helpers.set_format(1);
CREATE TABLE ph_src (id int PRIMARY KEY, g int, v int, doc jsonb) USING heap;
INSERT INTO ph_src
SELECT i, i % 5, CASE WHEN i % 11 = 0 THEN NULL ELSE i * 2 END,
       jsonb_build_object('a', i % 7, 'b', 'k' || (i % 3))
FROM generate_series(1, 250) i;
INSERT INTO ph_src VALUES (251, 1, 5, '{"a": "bad", "b": "k1"}'), (252, 2, 6, '{"a": 3000000000, "b": "k2"}');

SELECT flavor, rel, (SELECT major FROM sift.index_format(CASE WHEN flavor LIKE '%_col' THEN (rel::text || '_idx')::regclass ELSE rel END)) AS major
FROM sift_helpers.make_twins('ph_src', 'id, g, v, doc', '{"paths": "doc.a float8, doc.b astext", "key_order": "g, id"}')
ORDER BY flavor;
SELECT current_setting('sift.test_create_format1') AS caller_fmt_preserved;

-- 3. assert_parity: set-equal rows, ordered rows, LIKE/modulo safety, plan assertions, and SQLSTATE error parity across all 4 flavors
SELECT sift_helpers.assert_parity(
	'grouped agg',
	'SELECT g, count(*), sum(v), min(v) FROM @T WHERE id <= 250 GROUP BY g',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'Sift (Aggregate|Streaming Aggregate|Two-Level Aggregate)'
);
SELECT sift_helpers.assert_parity(
	'jsonb path and modulo',
	'SELECT g, count(*), sum((doc->>''a'')::float8) FROM @T WHERE id <= 250 AND id % 2 = 0 AND doc->>''b'' LIKE ''k%'' GROUP BY g',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'pushed'
);
SELECT sift_helpers.assert_parity(
	'empty group',
	'SELECT g, count(*) FROM @T WHERE id < 0 GROUP BY g',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']
);
SELECT sift_helpers.assert_parity(
	'topn ordered',
	'SELECT id, g, v FROM @T WHERE g = 1 AND id <= 250 ORDER BY id DESC LIMIT 5',
	ARRAY['ph_src_f2_col', 'ph_src_f1_col', 'ph_src_f2_tbl', 'ph_src_f1_tbl'],
	'Sift (Top-N|Ordered Scan)',
	true
);
SELECT sift_helpers.assert_parity(
	'sqlstate 22P02',
	'SELECT sum((doc->>''a'')::float8) FROM @T WHERE id = 251',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']
);
SELECT sift_helpers.assert_parity(
	'sqlstate 22003',
	'SELECT sum((doc->>''a'')::int4) FROM @T WHERE id = 252',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']
);
SELECT sift_helpers.assert_parity(
	'dirty excluded',
	'SELECT count(*), sum((doc->>''a'')::float8) FROM @T WHERE id <= 250',
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'Sift Aggregate'
);

-- 4. Negative checks: assert_parity detects row mismatch, order mismatch, and unexpected plan
CREATE TABLE ph_neg_a (id int, v int);
CREATE TABLE ph_neg_b (id int, v int);
INSERT INTO ph_neg_a VALUES (1, 10), (2, 20);
INSERT INTO ph_neg_b VALUES (2, 20), (1, 10);
SELECT sift_helpers.assert_parity('set-equal passes', 'SELECT id, v FROM @T', ARRAY['ph_neg_a', 'ph_neg_b'], NULL, false);
SELECT sift_helpers.statement_outcome($$SELECT sift_helpers.assert_parity('order mismatch', 'SELECT id, v FROM @T', ARRAY['ph_neg_a', 'ph_neg_b'], NULL, true)$$) LIKE 'P0001 %row mismatch%' AS catches_order_diff;
INSERT INTO ph_neg_b VALUES (3, 30);
SELECT sift_helpers.statement_outcome($$SELECT sift_helpers.assert_parity('row mismatch', 'SELECT id, v FROM @T', ARRAY['ph_neg_a', 'ph_neg_b'])$$) LIKE 'P0001 %row mismatch%' AS catches_row_diff;
SELECT sift_helpers.statement_outcome($$SELECT sift_helpers.assert_parity('wrong plan', 'SELECT g, count(*) FROM @T WHERE id <= 250 GROUP BY g', ARRAY['f2_col'], 'normal')$$) LIKE 'P0001 %expected normal plan%' AS catches_plan_diff;

DROP TABLE ph_neg_a, ph_neg_b, ph_src_f2_col, ph_src_f1_col, ph_src_f2_tbl, ph_src_f1_tbl, ph_src;
DROP EXTENSION pg_sift_helpers;
