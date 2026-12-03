-- Differential 3VL NULL safety test for IN mark-join unnesting (agg/plan/mark_join.c):
-- verifies 100% exact SQL 3VL parity between Sift Aggregate and PostgreSQL SeqScan across
-- LHS NULL, RHS containing NULL, empty RHS, NOT IN, IS NULL, IS FALSE, IS UNKNOWN,
-- IS NOT TRUE, COALESCE, CASE, IS DISTINCT FROM, targetlist projection, and safe OR unnesting.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL
) WITH (autovacuum_enabled = false);

-- Mix of matching entity_id (1..10), non-matching entity_id (11..20), and NULL entity_id
INSERT INTO facts
SELECT
	i,
	CASE WHEN i % 7 = 0 THEN NULL ELSE ((i - 1) % 20) + 1 END,
	(i % 5) + 1,
	(i * 13) % 100
FROM generate_series(1, 500) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_id, metric_a);
VACUUM (FREEZE, ANALYZE) facts;

CREATE TABLE dims_with_null (
	id int NOT NULL,
	entity_id int,
	label text
);
INSERT INTO dims_with_null
SELECT i, CASE WHEN i = 11 THEN NULL ELSE i END, 'd_' || i
FROM generate_series(1, 11) i;
VACUUM ANALYZE dims_with_null;

CREATE TABLE dims_no_null (
	id int NOT NULL,
	entity_id int NOT NULL,
	label text
);
INSERT INTO dims_no_null
SELECT i, i, 'n_' || i
FROM generate_series(1, 10) i;
VACUUM ANALYZE dims_no_null;

CREATE TABLE dims_empty (
	id int NOT NULL,
	entity_id int,
	label text
);
VACUUM ANALYZE dims_empty;

CREATE FUNCTION check_3vl(label text, q text)
RETURNS TABLE (case_name text, sift_rows bigint, heap_rows bigint, differ bigint)
LANGUAGE plpgsql AS $$
BEGIN
	case_name := label;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _sift_r AS ' || q;
	SELECT count(*) INTO sift_rows FROM _sift_r;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _heap_r AS ' || q;
	SELECT count(*) INTO heap_rows FROM _heap_r;
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _sift_r EXCEPT ALL SELECT * FROM _heap_r)
		UNION ALL
		(SELECT * FROM _heap_r EXCEPT ALL SELECT * FROM _sift_r)
	) d;
	DROP TABLE _sift_r, _heap_r;
	RETURN NEXT;
END $$;

-- 1. Safe positive boolean contexts (WHERE IN and WHERE IN OR ...) with RHS NULL, no NULL, empty
SELECT * FROM check_3vl('pos_in_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE entity_id IN (SELECT entity_id FROM dims_with_null) GROUP BY dim_id');
SELECT * FROM check_3vl('pos_or_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id');
SELECT * FROM check_3vl('pos_or_rhs_nonull',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_no_null)) OR dim_id = 1 GROUP BY dim_id');
SELECT * FROM check_3vl('pos_or_rhs_empty',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_empty)) OR dim_id = 1 GROUP BY dim_id');

-- Confirm mark-join unnesting still accelerates safe positive OR context with Sift Aggregate
CREATE FUNCTION has_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF position('Sift Aggregate' in line) > 0 THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

SELECT has_sift_agg(
	'SELECT dim_id, count(*) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id'
) AS safe_or_uses_sift;

-- 2. Negated contexts: NOT (x IN subq), x NOT IN subq, NOT (NOT (x IN subq))
SELECT * FROM check_3vl('not_in_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE NOT (entity_id IN (SELECT entity_id FROM dims_with_null)) GROUP BY dim_id');
SELECT * FROM check_3vl('not_in_rhs_nonull',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE NOT (entity_id IN (SELECT entity_id FROM dims_no_null)) GROUP BY dim_id');
SELECT * FROM check_3vl('not_in_rhs_empty',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE NOT (entity_id IN (SELECT entity_id FROM dims_empty)) GROUP BY dim_id');
SELECT * FROM check_3vl('not_in_or_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (NOT (entity_id IN (SELECT entity_id FROM dims_with_null))) OR dim_id = 2 GROUP BY dim_id');
SELECT * FROM check_3vl('double_not_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE NOT (NOT (entity_id IN (SELECT entity_id FROM dims_with_null))) GROUP BY dim_id');

-- 3. 3VL-observing predicates: IS NULL, IS NOT NULL, IS FALSE, IS TRUE, IS UNKNOWN, IS NOT TRUE
SELECT * FROM check_3vl('is_null_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS NULL GROUP BY dim_id');
SELECT * FROM check_3vl('is_null_rhs_nonull',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_no_null)) IS NULL GROUP BY dim_id');
SELECT * FROM check_3vl('is_null_rhs_empty',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_empty)) IS NULL GROUP BY dim_id');
SELECT * FROM check_3vl('is_not_null_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS NOT NULL GROUP BY dim_id');
SELECT * FROM check_3vl('is_false_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS FALSE GROUP BY dim_id');
SELECT * FROM check_3vl('is_false_rhs_nonull',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_no_null)) IS FALSE GROUP BY dim_id');
SELECT * FROM check_3vl('is_false_rhs_empty',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_empty)) IS FALSE GROUP BY dim_id');
SELECT * FROM check_3vl('is_unknown_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS UNKNOWN GROUP BY dim_id');
SELECT * FROM check_3vl('is_not_true_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS NOT TRUE GROUP BY dim_id');

-- 4. COALESCE, CASE, IS DISTINCT FROM, targetlist projection, and mixed positive + 3VL duplicate IN
SELECT * FROM check_3vl('coalesce_false_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE COALESCE(entity_id IN (SELECT entity_id FROM dims_with_null), false) GROUP BY dim_id');
SELECT * FROM check_3vl('coalesce_true_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE COALESCE(entity_id IN (SELECT entity_id FROM dims_with_null), true) GROUP BY dim_id');
SELECT * FROM check_3vl('coalesce_true_rhs_nonull',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE COALESCE(entity_id IN (SELECT entity_id FROM dims_no_null), true) GROUP BY dim_id');
SELECT * FROM check_3vl('coalesce_true_rhs_empty',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE COALESCE(entity_id IN (SELECT entity_id FROM dims_empty), true) GROUP BY dim_id');
SELECT * FROM check_3vl('case_3vl_rhs_null',
	'SELECT CASE WHEN entity_id IN (SELECT entity_id FROM dims_with_null) THEN 1 WHEN (entity_id IN (SELECT entity_id FROM dims_with_null)) IS NULL THEN 2 ELSE 3 END AS bucket, count(*), sum(metric_a) FROM facts GROUP BY 1');
SELECT * FROM check_3vl('case_3vl_rhs_nonull',
	'SELECT CASE WHEN entity_id IN (SELECT entity_id FROM dims_no_null) THEN 1 WHEN (entity_id IN (SELECT entity_id FROM dims_no_null)) IS NULL THEN 2 ELSE 3 END AS bucket, count(*), sum(metric_a) FROM facts GROUP BY 1');
SELECT * FROM check_3vl('distinct_from_false_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS DISTINCT FROM false GROUP BY dim_id');
SELECT * FROM check_3vl('tlist_proj_rhs_null',
	'SELECT (entity_id IN (SELECT entity_id FROM dims_with_null)) AS flag, count(*), sum(metric_a) FROM facts GROUP BY 1');
SELECT * FROM check_3vl('tlist_proj_rhs_empty',
	'SELECT (entity_id IN (SELECT entity_id FROM dims_empty)) AS flag, count(*), sum(metric_a) FROM facts GROUP BY 1');
SELECT * FROM check_3vl('mixed_pos_and_3vl_same_in',
	'SELECT (entity_id IN (SELECT entity_id FROM dims_with_null)) AS flag, count(*) FROM facts WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY 1');

-- 5. Correlated COUNT(*) / COUNT(col) unnesting (agg/plan/mark_join.c unnest_count) on sift_col
--    including 0-match outer rows (COALESCE = 0), NULL correlation keys, WHERE vs targetlist placement
CREATE TABLE events_detail (
	id int NOT NULL,
	entity_id int,
	metric_val int
);
INSERT INTO events_detail
SELECT i,
       CASE WHEN i % 13 = 0 THEN NULL ELSE ((i - 1) % 10) + 1 END,
       CASE WHEN i % 4 = 0 THEN NULL ELSE i % 50 END
FROM generate_series(1, 120) i;
VACUUM ANALYZE events_detail;

CREATE FUNCTION check_unnest_json(label text, q_sift text, q_heap text, expect_no_subplan bool, expect_par bool)
RETURNS TABLE (case_name text, uses_sift bool, no_subplan bool, workers_ok bool, diff_rows bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	n_sub int;
	w_launched int;
BEGIN
	case_name := label;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q_sift INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(COALESCE(n->>'Custom Plan Provider', '') IN ('Sift Aggregate', 'Sift Hash Join', 'Sift Batch Aggregate')),
		count(*) FILTER (WHERE n->>'Parent Relationship' = 'SubPlan'),
		COALESCE(max((n->>'Workers Launched')::int), 0)
	INTO uses_sift, n_sub, w_launched
	FROM nodes;

	no_subplan := (NOT expect_no_subplan) OR (n_sub = 0);
	workers_ok := (NOT expect_par) OR (w_launched >= 1);

	EXECUTE 'CREATE TEMP TABLE _u_on AS ' || q_sift;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _u_off AS ' || q_heap;
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_indexonlyscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);

	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _u_on EXCEPT ALL SELECT * FROM _u_off)
		UNION ALL
		(SELECT * FROM _u_off EXCEPT ALL SELECT * FROM _u_on)
	) d;
	DROP TABLE _u_on, _u_off;
	RETURN NEXT;
END $$;

SELECT * FROM check_unnest_json('col_corr_count_star_where_zero',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('col_corr_count_star_where_gt',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('col_corr_count_col_where_zero',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('col_corr_count_star_tlist',
	'SELECT f.id, (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts f WHERE f.id <= 100',
	'SELECT f.id, (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts f WHERE f.id <= 100',
	true, false);
SELECT * FROM check_unnest_json('col_corr_count_col_tlist',
	'SELECT f.id, (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts f WHERE f.id <= 100',
	'SELECT f.id, (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts f WHERE f.id <= 100',
	true, false);

-- 6. Format 2.1 sift_table mirror (serial + parallel with Workers Launched >= 1):
--    3VL IN matrix + correlated COUNT(*)/COUNT(col) unnesting verified against PG SeqScan on heap facts_big.
CREATE TABLE facts_big (
	id int NOT NULL,
	entity_id int,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_big
SELECT i,
       CASE WHEN i % 7 = 0 THEN NULL ELSE ((i - 1) % 20) + 1 END,
       (i % 5) + 1,
       (i * 13) % 100
FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) facts_big;

CREATE TABLE facts_tbl (
	id int NOT NULL,
	entity_id int,
	dim_id int NOT NULL,
	metric_a bigint NOT NULL
) USING sift_table;
INSERT INTO facts_tbl SELECT id, entity_id, dim_id, metric_a FROM facts_big;
VACUUM ANALYZE facts_tbl;

-- Serial Format 2.1 sift_table: safe positive OR IN, correlated COUNT, and 3VL-sensitive forms
SELECT * FROM check_unnest_json('tbl_serial_pos_or_in',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('tbl_serial_corr_count_zero',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('tbl_serial_corr_count_col_gt',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	true, false);
SELECT * FROM check_unnest_json('tbl_serial_corr_count_tlist',
	'SELECT f.id, (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts_tbl f WHERE f.id <= 100',
	'SELECT f.id, (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) AS cnt FROM facts_big f WHERE f.id <= 100',
	true, false);
SELECT * FROM check_unnest_json('tbl_serial_not_in_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl WHERE NOT (entity_id IN (SELECT entity_id FROM dims_with_null)) GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big WHERE NOT (entity_id IN (SELECT entity_id FROM dims_with_null)) GROUP BY dim_id',
	false, false);
SELECT * FROM check_unnest_json('tbl_serial_is_unknown_rhs_null',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS UNKNOWN GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) IS UNKNOWN GROUP BY dim_id',
	false, false);

-- Parallel Format 2.1 sift_table (Workers Launched >= 1, 0 SubPlan nodes, 0 diff vs PG SeqScan)
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT * FROM check_unnest_json('tbl_par_pos_or_in',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big WHERE (entity_id IN (SELECT entity_id FROM dims_with_null)) OR dim_id = 1 GROUP BY dim_id',
	true, true);
SELECT * FROM check_unnest_json('tbl_par_corr_count_zero',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big f WHERE (SELECT count(*) FROM events_detail e WHERE e.entity_id = f.entity_id) = 0 GROUP BY dim_id',
	true, true);
SELECT * FROM check_unnest_json('tbl_par_corr_count_col_gt',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_tbl f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	'SELECT dim_id, count(*), sum(metric_a) FROM facts_big f WHERE (SELECT count(e.metric_val) FROM events_detail e WHERE e.entity_id = f.entity_id) >= 5 GROUP BY dim_id',
	true, true);

RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;

DROP FUNCTION check_unnest_json(text, text, text, bool, bool), check_3vl(text, text), has_sift_agg(text);
DROP TABLE facts_tbl, facts_big, events_detail, facts, dims_with_null, dims_no_null, dims_empty;
