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

DROP FUNCTION check_3vl(text, text), has_sift_agg(text);
DROP TABLE facts, dims_with_null, dims_no_null, dims_empty;
