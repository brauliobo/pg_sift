-- Wave H1: sift_agg_dim_leaves() accepts IndexScan, BitmapHeapScan and IndexOnlyScan, pushes compiled quals and scoped parent_id[] keys into parents_col / sift_table,
-- and keeps exact parity across NULLs, empty sets, duplicates, prepared generic plans, rescans, raising predicates, MVCC writes, and both Format 2 and Format 1.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;
SET sift.async_maintenance = off;
SET sift.backend_cache_kb = 0;
SET sift.enable_shared_cache = off;

CREATE FUNCTION dlp_check(q text, dim_rel text,
	OUT same bool, OUT star bool, OUT leaf_reads int, OUT child_loops int, OUT node_kind text)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT coalesce(json_agg(t ORDER BY t::text)::text, '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(json_agg(t ORDER BY t::text)::text, '''') FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	star := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	leaf_reads := coalesce(jsonb_path_query_first(p, '$.**."Parent Index Leaf Reads"')::text::int, 0);
	child_loops := coalesce((SELECT max((n->>'Actual Loops')::int)
		FROM jsonb_path_query(p, '$.** ? (@."Relation Name" == $r && @."Node Type" != "Custom Scan")', jsonb_build_object('r', dim_rel)) n), -1);
	node_kind := coalesce((SELECT string_agg(DISTINCT n->>'Node Type', ',' ORDER BY n->>'Node Type')
		FROM jsonb_path_query(p, '$.** ? (@."Relation Name" == $r && @."Node Type" != "Custom Scan")', jsonb_build_object('r', dim_rel)) n), 'none');
END $$;

CREATE FUNCTION dlp_prep_check(exec_sql text, dim_rel text,
	OUT same bool, OUT star bool, OUT leaf_reads int, OUT child_loops int)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || exec_sql INTO p;
	EXECUTE 'CREATE TEMP TABLE dlp_r_on ON COMMIT DROP AS ' || exec_sql;
	SELECT coalesce(json_agg(t ORDER BY t::text)::text, '') INTO a FROM dlp_r_on t;
	DROP TABLE dlp_r_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE dlp_r_off ON COMMIT DROP AS ' || exec_sql;
	SELECT coalesce(json_agg(t ORDER BY t::text)::text, '') INTO b FROM dlp_r_off t;
	DROP TABLE dlp_r_off;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	star := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	leaf_reads := coalesce(jsonb_path_query_first(p, '$.**."Parent Index Leaf Reads"')::text::int, 0);
	child_loops := coalesce((SELECT max((n->>'Actual Loops')::int)
		FROM jsonb_path_query(p, '$.** ? (@."Relation Name" == $r && @."Node Type" != "Custom Scan")', jsonb_build_object('r', dim_rel)) n), -1);
END $$;

CREATE FUNCTION dlp_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;

-- 1. Format 2: parents with parents_col (key_order = id), B-tree indexes, scope_members, and facts
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS has_f1 \gset
\if :has_f1
SET sift.test_create_format1 = off;
\endif

CREATE TABLE parents (
	id int PRIMARY KEY,
	region int,
	denom int NOT NULL,
	active bool NOT NULL,
	name text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO parents
SELECT i,
       CASE WHEN i % 19 = 0 THEN NULL ELSE i % 10 END,
       CASE WHEN i <= 10 THEN 10 ELSE 0 END,
       i % 3 <> 0,
       'parent_' || i
FROM generate_series(1, 2000) i;
CREATE INDEX parents_region_idx ON parents (region, id);
CREATE INDEX parents_active_part ON parents (id) WHERE active;
CREATE INDEX parents_col ON parents USING sift_col (id, region, denom, active, name)
	WITH (key_order = 'id');

CREATE TABLE scope_members (
	scope_id int NOT NULL,
	parent_id int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO scope_members SELECT 1, i, NULL FROM generate_series(1, 8) i;
INSERT INTO scope_members SELECT 2, i, CASE WHEN i > 5 THEN now() ELSE NULL END FROM generate_series(1, 10) i;
CREATE INDEX scope_members_idx ON scope_members (scope_id, parent_id) WHERE deleted_at IS NULL;

CREATE TABLE events (
	id int PRIMARY KEY,
	parent_id int,
	v int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, CASE WHEN i % 53 = 0 THEN NULL ELSE 1 + (i * 17) % 2000 END, i % 11 FROM generate_series(1, 4000) i;
CREATE INDEX events_col ON events USING sift_col (id, parent_id, v);
VACUUM (FREEZE, ANALYZE) parents, scope_members, events;

-- 1a. IndexScan on parents_region_idx pushed into parents_col leaves
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;
\set q_idx 'SELECT p.name, count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region = 3 GROUP BY 1 ORDER BY 1'
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed, node_kind
FROM dlp_check(:'q_idx', 'parents');
SELECT regexp_replace(dlp_plan, '(InitPlan|SubPlan) ([a-z]+_)?\d+', '\1', 'g') AS plan_line
FROM dlp_plan(:'q_idx');

-- 1b. BitmapHeapScan on parents pushed into parents_col leaves
SET enable_indexscan = off;
\set q_bm 'SELECT p.region, count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region IN (2, 4) GROUP BY 1 ORDER BY 1'
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed, node_kind
FROM dlp_check(:'q_bm', 'parents');
SELECT regexp_replace(dlp_plan, '(InitPlan|SubPlan) ([a-z]+_)?\d+', '\1', 'g') AS plan_line
FROM dlp_plan(:'q_bm');

-- 1c. IndexOnlyScan on parents_region_idx (with indexqual) pushed into parents_col leaves
SET enable_bitmapscan = off;
SET enable_indexonlyscan = on;
\set q_ios 'SELECT count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region = 3'
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed, node_kind
FROM dlp_check(:'q_ios', 'parents');

-- 1d. Partial index scan (parents_active_part) keeps partial predicate
SET enable_indexscan = on;
SET enable_indexonlyscan = off;
SELECT label, same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM (VALUES
	('partial_idx', 'SELECT p.region, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.active AND p.id <= 40 GROUP BY 1 ORDER BY 1'),
	('residual_pushed', 'SELECT p.name, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 2, 3]) AND substr(p.name, 1, 7) = ''parent_'' GROUP BY 1 ORDER BY 1'),
	('null_is_filter', 'SELECT count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region IS NULL'),
	('empty_filter', 'SELECT count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region = 999')
) t(label, q), LATERAL dlp_check(q, 'parents');

-- 1e. Scoped parent_id[] pushdown via InitPlan ARRAY(SELECT ...) and direct parent_id = ANY(...)
SELECT label, same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM (VALUES
	('scoped_array', 'SELECT p.name, count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE e.parent_id = ANY(ARRAY(SELECT s.parent_id FROM scope_members s WHERE s.scope_id = 1 AND s.deleted_at IS NULL)) GROUP BY 1 ORDER BY 1'),
	('p_scoped_array', 'SELECT p.name, count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY(SELECT s.parent_id FROM scope_members s WHERE s.scope_id = 2 AND s.deleted_at IS NULL)) GROUP BY 1 ORDER BY 1'),
	('scoped_empty', 'SELECT p.name, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE e.parent_id = ANY(ARRAY(SELECT s.parent_id FROM scope_members s WHERE s.scope_id = 999 AND s.deleted_at IS NULL)) GROUP BY 1 ORDER BY 1'),
	('dup_null_array', 'SELECT p.name, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, NULL, 3, 3, 1]) GROUP BY 1 ORDER BY 1'),
	('empty_array', 'SELECT count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[]::int[])'),
	('null_array', 'SELECT count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(NULL::int[])'),
	('left_join_nulls', 'SELECT p.region, count(e.id) FROM events e LEFT JOIN parents p ON p.id = e.parent_id AND p.id = ANY(ARRAY[1, NULL, 5]) GROUP BY 1 ORDER BY 1')
) t(label, q), LATERAL dlp_check(q, 'parents');

-- 1f. Prepared generic plan across populated, empty, NULL, and duplicate arrays
SET plan_cache_mode = force_generic_plan;
PREPARE dlp_prep(int[]) AS
	SELECT p.name, count(*), sum(e.v)
	FROM events e JOIN parents p ON p.id = e.parent_id
	WHERE e.parent_id = ANY($1)
	GROUP BY 1 ORDER BY 1;
SELECT label, same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM (VALUES
	('prep_vals', 'EXECUTE dlp_prep(ARRAY[1, 2, 3])'),
	('prep_empty', 'EXECUTE dlp_prep(ARRAY[]::int[])'),
	('prep_null', 'EXECUTE dlp_prep(NULL::int[])'),
	('prep_dup_null', 'EXECUTE dlp_prep(ARRAY[4, NULL, 4, 2])')
) t(label, q), LATERAL dlp_prep_check(q, 'parents');
DEALLOCATE dlp_prep;
RESET plan_cache_mode;

-- 1g. Multi-pass rescan (tight work_mem) & correlated rescan
SET work_mem = '64kB';
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM dlp_check('SELECT p.region, count(*), sum(e.v) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id <= 1500 GROUP BY 1 ORDER BY 1', 'parents');
RESET work_mem;
SELECT g, (SELECT count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region = g) AS n
FROM generate_series(1, 3) g ORDER BY g;

-- 1h. Raising expressions in projection and WHERE quals: safe pushed prefix avoids error; matching raising row still raises
SELECT label, same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM (VALUES
	('proj_safe', 'SELECT p.name, count(*), sum(100 / p.denom) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 2, 3]) GROUP BY 1 ORDER BY 1'),
	('where_safe', 'SELECT p.name, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id <= 5 AND 100 / p.denom > 1 GROUP BY 1 ORDER BY 1')
) t(label, q), LATERAL dlp_check(q, 'parents');
DO $$
BEGIN
	PERFORM count(*), sum(100 / p.denom) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 15]);
	RAISE EXCEPTION 'expected division_by_zero';
EXCEPTION WHEN division_by_zero THEN
	RAISE NOTICE 'caught division_by_zero as expected';
END $$;
DO $$
BEGIN
	PERFORM count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE p.region = 3 AND 100 / p.denom > 1;
	RAISE EXCEPTION 'expected where division_by_zero';
EXCEPTION WHEN division_by_zero THEN
	RAISE NOTICE 'caught where division_by_zero as expected';
END $$;

-- 1i. MVCC visibility: uncommitted INSERT/UPDATE/DELETE in transaction
BEGIN;
INSERT INTO parents VALUES (2001, 3, 10, true, 'uncommitted_new');
UPDATE parents SET name = 'updated_1' WHERE id = 1;
DELETE FROM parents WHERE id = 2;
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM dlp_check('SELECT p.name, count(*) FROM events e JOIN parents p ON p.id = e.parent_id WHERE e.parent_id = ANY(ARRAY[1, 2, 3, 2001]) GROUP BY 1 ORDER BY 1', 'parents');
ROLLBACK;

RESET enable_seqscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;

-- 2. Format 2 sift_table dimension (SeqScan) and fact table
CREATE TABLE tbl_parents (
	id int PRIMARY KEY,
	region int,
	name text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tbl_parents SELECT i, i % 10, 'tp_' || i FROM generate_series(1, 500) i;
CREATE TABLE tbl_events (
	id int PRIMARY KEY,
	parent_id int NOT NULL,
	v int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tbl_events SELECT i, 1 + i % 500, i % 7 FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) tbl_parents, tbl_events;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM dlp_check('SELECT p.name, count(*), sum(e.v) FROM tbl_events e JOIN tbl_parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 2, NULL, 2, 5]) GROUP BY 1 ORDER BY 1', 'tbl_parents');
RESET enable_indexscan;
RESET enable_bitmapscan;
DROP TABLE tbl_parents, tbl_events;

-- 3. Format 1 sift_col + sift_table
\if :has_f1
SET sift.test_create_format1 = on;
CREATE TABLE f1_parents (
	id int PRIMARY KEY,
	region int,
	denom int NOT NULL,
	name text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO f1_parents SELECT i, CASE WHEN i % 17 = 0 THEN NULL ELSE i % 10 END, CASE WHEN i <= 10 THEN 10 ELSE 0 END, 'f1p_' || i FROM generate_series(1, 1000) i;
CREATE INDEX f1_parents_reg ON f1_parents (region, id);
CREATE INDEX f1_parents_col ON f1_parents USING sift_col (id, region, denom, name) WITH (key_columns = 'auto: id');
CREATE TABLE f1_events (id int PRIMARY KEY, parent_id int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO f1_events SELECT i, 1 + i % 1000, i % 9 FROM generate_series(1, 5000) i;
CREATE INDEX f1_events_col ON f1_events USING sift_col (id, parent_id, v);
CREATE TABLE f1_tbl_parents (id int PRIMARY KEY, region int, name text NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO f1_tbl_parents SELECT i, i % 10, 'f1t_' || i FROM generate_series(1, 400) i;
VACUUM (FREEZE, ANALYZE) f1_parents, f1_events, f1_tbl_parents;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT label, same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM (VALUES
	('f1_idx_region', 'SELECT p.name, count(*) FROM f1_events e JOIN f1_parents p ON p.id = e.parent_id WHERE p.region = 3 GROUP BY 1 ORDER BY 1'),
	('f1_idx_any', 'SELECT p.name, count(*) FROM f1_events e JOIN f1_parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, NULL, 2, 2, 5]) GROUP BY 1 ORDER BY 1'),
	('f1_idx_empty', 'SELECT count(*) FROM f1_events e JOIN f1_parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[]::int[])'),
	('f1_raising', 'SELECT p.name, count(*), sum(100 / p.denom) FROM f1_events e JOIN f1_parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 2]) GROUP BY 1 ORDER BY 1')
) t(label, q), LATERAL dlp_check(q, 'f1_parents');

SET enable_indexscan = off;
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM dlp_check('SELECT p.name, count(*) FROM f1_events e JOIN f1_parents p ON p.id = e.parent_id WHERE p.region IN (1, 2) GROUP BY 1 ORDER BY 1', 'f1_parents');

RESET enable_seqscan;
SET enable_bitmapscan = off;
SELECT same, star, leaf_reads > 0 AS leaves_used, child_loops = 0 AS bypassed
FROM dlp_check('SELECT p.name, count(*) FROM f1_events e JOIN f1_tbl_parents p ON p.id = e.parent_id WHERE p.id = ANY(ARRAY[1, 2, 3]) GROUP BY 1 ORDER BY 1', 'f1_tbl_parents');

RESET enable_indexscan;
RESET enable_bitmapscan;
DROP TABLE f1_events, f1_parents, f1_tbl_parents;
SET sift.test_create_format1 = off;
\endif

DROP FUNCTION dlp_check(text, text), dlp_prep_check(text, text), dlp_plan(text);
DROP TABLE events, scope_members, parents;
