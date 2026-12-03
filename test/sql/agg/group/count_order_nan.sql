-- Grouped answers of Sift Aggregate that are PostgreSQL's: ORDER BY count(col) LIMIT keeps the groups whose column is mostly NULL (their row count is no bound of an ascending
-- count), a Sift Sort read again under a changed parameter sorts the new rows, UNION ALL arms of other jsonb key quals keep their own quals when they share a pass,
-- sift.arg_max and sift.arg_min of a numeric keep its scale and its NaN, and count(DISTINCT numeric) counts the NaN of a group once its set left work_mem.
-- Every same column prints t.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_helpers;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql

-- 5000 groups of 60 rows, six of them with a NULL column: ORDER BY count(col) reads past the groups whose row count beats the bar. The five groups of set_id % 1000 = 1 are all NaN,
-- which count(value_num) counts: with every other group halved they are the winners of a descending count
CREATE TABLE events (id int, set_id int, counter_a int, value_num numeric(12,2), counter_b int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i % 5000, CASE WHEN i % 5000 % 997 = 3 THEN NULL ELSE i END,
	CASE WHEN i % 1000 = 1 THEN 'NaN' ELSE (i % 20000) / 4.0 END, i
FROM generate_series(1, 300000) i;  -- 60 rows a group, and a distinct set of 500 values a group that leaves 64kB
CREATE INDEX events_col ON events USING sift_col (set_id, counter_a, value_num, counter_b);
VACUUM (FREEZE, ANALYZE) events;

SELECT label, pushed(q) AS scan, runq(q, true) = runq(q, false) AS same FROM (VALUES
	('count(col) ascending', 'SELECT set_id, count(counter_a) AS c FROM events GROUP BY set_id ORDER BY count(counter_a), set_id LIMIT 3'),
	('count(col) descending', 'SELECT set_id, count(counter_a) AS c FROM events GROUP BY set_id ORDER BY count(counter_a) DESC, set_id LIMIT 3'),
	('count(*) ascending', 'SELECT set_id, count(*) AS c FROM events WHERE counter_a IS NOT NULL OR set_id % 2 = 0 GROUP BY set_id ORDER BY count(*), set_id LIMIT 3'),
	('count(numeric) descending, NaN winners', 'SELECT set_id, count(value_num) AS c FROM events WHERE counter_b / 5000 % 2 = 0 OR set_id % 1000 = 1 GROUP BY set_id ORDER BY count(value_num) DESC, set_id LIMIT 3')
) v(label, q);

SET work_mem = '64kB';
SELECT runs_in_scan(q) AS scan, outcome(q, true) = outcome(q, false) AS distinct_nan_same
FROM (VALUES ('SELECT set_id % 40 AS k, count(DISTINCT value_num) AS d FROM events GROUP BY 1')) v(q);
RESET work_mem;

-- the val and the cmp of sift.arg_max and sift.arg_min as numeric, a NaN among them and as the winner
CREATE TABLE facts (id int, set_id int, value_num numeric(10,2), counter_a int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 5, CASE WHEN i % 50 = 7 OR i > 4990 THEN 'NaN' ELSE i / 4.0 END, i FROM generate_series(1, 5000) i;
CREATE INDEX facts_col ON facts USING sift_col (set_id, value_num, counter_a);
VACUUM (FREEZE, ANALYZE) facts;
SELECT label, outcome(q, true) = outcome(q, false) AS same FROM (VALUES
	('numeric val', 'SELECT set_id, sift.arg_max(value_num, counter_a) AS a, sift.arg_min(value_num, counter_a) AS b FROM facts GROUP BY set_id'),
	('numeric cmp', 'SELECT set_id, sift.arg_max(counter_a, value_num) AS a, sift.arg_min(counter_a, value_num) AS b FROM facts GROUP BY set_id')
) v(label, q);

-- arms of other jsonb key quals: each keeps its own
CREATE TABLE docs (id int PRIMARY KEY, set_id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO docs SELECT i, i % 7, CASE i % 3 WHEN 0 THEN jsonb_build_object('a', i) WHEN 1 THEN jsonb_build_object('b', i) ELSE jsonb_build_object('a', i, 'b', i) END
FROM generate_series(1, 6000) i;
CREATE INDEX docs_col ON docs USING sift_col (id, set_id, doc) WITH (paths = 'doc.a int4, doc.b int4');
VACUUM (FREEZE, ANALYZE) docs;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SELECT runs_in_scan(q) AS scan, outcome(q, true) = outcome(q, false) AS same, sift_helpers.agg_fuse_agrees(q) AS fused_same
FROM (VALUES ($q$SELECT 'a' AS arm, set_id, count(*) AS n FROM docs WHERE doc ? 'a' GROUP BY set_id UNION ALL SELECT 'b', set_id, count(*) FROM docs WHERE doc ? 'b' GROUP BY set_id$q$)) v(q);
RESET seq_page_cost;
RESET random_page_cost;

-- a Sift Sort under a merge join of a sub-plan, read again for each value of the parameter
CREATE TABLE orders (id int, dim_a_id int, label text) WITH (autovacuum_enabled = false);
INSERT INTO orders SELECT i, i % 97, 'k' || (i % 991) FROM generate_series(1, 50000) i;
CREATE INDEX orders_col ON orders USING sift_col (id, dim_a_id, label);
VACUUM ANALYZE orders;
SET work_mem = '256MB';
SET enable_material = off;
SET enable_memoize = off;
SET enable_hashjoin = off;
SET enable_nestloop = off;
\set q 'SELECT g, (SELECT count(*) || md5(string_agg(x.dim_a_id || x.label || y.n, '','')) FROM (SELECT dim_a_id, label, count(*) n FROM orders GROUP BY 1, 2 ORDER BY count(*) % 3, label, dim_a_id) x JOIN (SELECT dim_a_id, label, count(*) n FROM orders WHERE dim_a_id < g * 20 GROUP BY 1, 2 ORDER BY count(*) % 3, label, dim_a_id) y ON x.label = y.label AND x.dim_a_id = y.dim_a_id % 50) FROM generate_series(1, 3) g'
SELECT pushed(:'q') AS scan, runq(:'q', true) = runq(:'q', false) AS rescan_same;
RESET work_mem;
RESET enable_material;
RESET enable_memoize;
RESET enable_hashjoin;
RESET enable_nestloop;

DROP TABLE events, facts, docs, orders;
DROP FUNCTION outcome(text, boolean), runs_in_scan(text), runq(text, boolean), pushed(text);
DROP EXTENSION pg_sift_helpers;
