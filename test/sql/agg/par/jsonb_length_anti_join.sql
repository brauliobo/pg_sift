-- jsonb_array_length of a declared list compared with a constant is a qual of the keys of the documents (SiftAggSpec.jsonqual, value nodes and no expression) beside a NOT EXISTS the scan
-- joins: under free parallel costs the planner asks whether the conditions of the scan are parallel safe, which reads only its expressions (no "unrecognized node type" of the jsonb
-- qual), and the rows are those of the normal plan with workers and without.
SET client_min_messages = warning;
-- Format 2: the scan of a Format 1 index cannot test jsonb_array_length
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET jit = off;

\ir test/common/sql/agg/base.sql

CREATE TABLE lx (id int PRIMARY KEY, parent_id int, grp int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO lx SELECT i, CASE WHEN i % 31 = 0 THEN NULL ELSE i % 600 END, i % 12,
	CASE WHEN i % 23 = 0 THEN NULL ELSE jsonb_build_object('parts', (SELECT coalesce(jsonb_agg(jsonb_build_object('cat', 'c' || k, 'score', k)), '[]') FROM generate_series(1, i % 4) k)) END
FROM generate_series(1, 6000) i;
CREATE INDEX lx_col ON lx USING sift_col (id, parent_id, grp, doc) WITH (paths = 'doc.parts[]{cat text, score float8}');
CREATE TABLE lp (id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO lp SELECT i FROM generate_series(1, 600, 3) i;
VACUUM ANALYZE lx, lp;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

CREATE TABLE lq (n int, sql text);
INSERT INTO lq VALUES
	(1, $$SELECT e.grp, count(*) FROM lx e WHERE jsonb_array_length(e.doc -> 'parts') = 2 AND NOT EXISTS (SELECT 1 FROM lp s WHERE s.id = e.parent_id) GROUP BY 1$$),
	(2, $$SELECT e.grp, count(*), sum(e.id) FROM lx e WHERE jsonb_array_length(e.doc -> 'parts') > 1 AND NOT EXISTS (SELECT 1 FROM lp s WHERE s.id = e.parent_id) GROUP BY 1$$),
	(3, $$SELECT count(*) FROM lx e WHERE jsonb_array_length(e.doc -> 'parts') <= 1 AND EXISTS (SELECT 1 FROM lp s WHERE s.id = e.parent_id)$$);

SET max_parallel_workers_per_gather = 2;
EXPLAIN (COSTS OFF) SELECT e.grp, count(*) FROM lx e WHERE jsonb_array_length(e.doc -> 'parts') = 2 AND NOT EXISTS (SELECT 1 FROM lp s WHERE s.id = e.parent_id) GROUP BY 1;
SELECT w, q.n, pushed(q.sql) AS pushed, runq(q.sql, true) = runq(q.sql, false) AS same
FROM lq q, (VALUES (0), (2), (4)) v(w), LATERAL (SELECT set_config('max_parallel_workers_per_gather', w::text, false)) s ORDER BY 1, 2;

RESET max_parallel_workers_per_gather;
DROP TABLE lq, lx, lp;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
