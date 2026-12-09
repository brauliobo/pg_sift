# A REPEATABLE READ snapshot older than a delete keeps the deleted rows after an aggressive VACUUM folds the delete into the deletion vector and maintenance writes the projection parts
# again without them (src_ndead > 0): s1 reads the table through its sort projection and its pre-aggregate, and both answer as the plan without the pushdown does.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_rd (id int, k int, v int) USING sift_table WITH (autovacuum_enabled = off);
	SELECT sift.table_set_option('iso_rd', 'preagg', 'off');
	INSERT INTO iso_rd SELECT i, i % 4, i % 10 FROM generate_series(1, 6000) i;
}

setup
{
	VACUUM iso_rd;
}

setup
{
	CREATE INDEX rd_agg ON iso_rd USING sift_preagg (k) INCLUDE (v) WITH (measures = 'count(*), sum(v)', granularity = 'granule');
	CREATE INDEX rd_sort ON iso_rd USING sift_proj (v, id);
}

setup
{
	CREATE FUNCTION iso_rd_node(q text) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE l text; r text := 'table';
	BEGIN
		FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
			IF l ~ 'Custom Scan \(Sift' THEN r := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
			IF l ~ 'Projection: |Derived Index: ' THEN r := r || ', ' || trim(l); END IF;
		END LOOP;
		RETURN r;
	END $$;
}

teardown
{
	DROP TABLE iso_rd;
	DROP FUNCTION iso_rd_node(text);
}

session s1
setup		{ SET max_parallel_workers_per_gather = 0; }
step s1b	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_rd; }
step s1sort	{ SELECT iso_rd_node($$SELECT id FROM iso_rd WHERE v = 3 ORDER BY v, id LIMIT 3$$) AS node; SELECT id FROM iso_rd WHERE v = 3 ORDER BY v, id LIMIT 3; }
step s1agg	{ SET LOCAL sift.agg_force = on; SELECT iso_rd_node($$SELECT k, count(*), sum(v) FROM iso_rd GROUP BY k$$) AS node; SELECT k, count(*), sum(v) FROM iso_rd GROUP BY k ORDER BY k; }
step s1ref	{ SET LOCAL sift.enable_agg = off; SELECT k, count(*), sum(v) FROM iso_rd GROUP BY k ORDER BY k; SELECT id FROM iso_rd WHERE v = 3 ORDER BY v + 0, id LIMIT 3; }
step s1c	{ COMMIT; }

session s2
step s2d	{ DELETE FROM iso_rd WHERE id % 10 = 3; }

session s3
step s3v	{ VACUUM (FREEZE) iso_rd; }
step s3m	{ SELECT count(*) >= 0 FROM sift.maintain('rd_agg'); SELECT count(*) >= 0 FROM sift.maintain('rd_sort'); }

permutation s1b s2d s3v s3v s3m s1sort s1agg s1ref s1c
