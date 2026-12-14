SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
CREATE TABLE ranked AS SELECT i AS id, (i * 7) % 31 AS score FROM generate_series(1,4096) i;
ANALYZE ranked;
CREATE TEMP TABLE native AS SELECT ARRAY(SELECT id FROM ranked ORDER BY score DESC, id LIMIT 5) AS ids;
CREATE INDEX ranked_idx ON ranked USING sift_col(id, score) WITH (key_order = 'id');
SET sift.agg_force = on;
SET enable_sort = off;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
DO $$
DECLARE
	actual int[];
	report record;
BEGIN
	SELECT ARRAY(SELECT id FROM ranked ORDER BY score DESC, id LIMIT 5) INTO actual;
	IF actual IS DISTINCT FROM (SELECT ids FROM native) THEN
		RAISE EXCEPTION 'Top-N differs from the native sort';
	END IF;
	SELECT generation, status, current_value INTO STRICT report FROM sift.resource_usage()
	WHERE source = 'last' AND scope = 'aggregate' AND operation_id = 'agg.topn.f2' AND resource_id = 'winners.rows';
	IF (report.generation > 0 AND report.status = 'complete' AND report.current_value = cardinality(actual)) IS NOT TRUE THEN
		RAISE EXCEPTION 'the completed Top-N does not describe the returned rows';
	END IF;
END $$;
BEGIN;
SAVEPOINT reading;
DO $$
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) SELECT id FROM ranked ORDER BY score DESC, id LIMIT 5';
	PERFORM * FROM sift.progress;
	PERFORM * FROM sift.resource_bounds();
END $$;
ROLLBACK TO reading;
COMMIT;
DO $$
DECLARE
	missing text;
BEGIN
	WITH expected(phase_id, resource_id) AS (VALUES
		('agg.topn.execute', 'topn_run.visits'),
		('agg.topn.execute', 'tourn_push.visits'),
		('core.progress.publish', 'progress_build_unit.visits'),
		('core.progress.publish', 'transition.visits'),
		('core.progress.publish', 'publish.visits'),
		('core.progress.publish', 'claim.visits'),
		('core.progress.publish', 'progress_exit.visits'),
		('core.progress.publish', 'progress_subxact.visits'),
		('core.progress.publish', 'record_value.visits'),
		('core.progress.publish', 'progress_enter.visits'),
		('core.progress.publish', 'progress_finish.visits'),
		('core.progress.read', 'progress_sum.visits'),
		('core.progress.read', 'progress_rows.visits'),
		('core.progress.read', 'progress_visit.visits'),
		('core.progress.read', 'snapshot.visits'),
		('core.progress.read', 'limit_defaults.visits'),
		('core.progress.read', 'report_row.visits'),
		('core.progress.read', 'sample_rows.visits'),
		('core.progress.read', 'progress_explain.visits'),
		('core.progress.read', 'resource_bounds.visits'),
		('core.progress.read', 'resource_usage.visits')
	)
	SELECT string_agg(resource_id, ', ' ORDER BY resource_id) INTO missing
	FROM expected LEFT JOIN sift._test_phases() USING (phase_id, resource_id)
	WHERE (unit = 'count' AND kind = 'observed' AND backend_visits > 0) IS NOT TRUE;
	IF missing IS NOT NULL THEN
		RAISE EXCEPTION 'unvisited owners: %', missing;
	END IF;
END $$;
DROP TABLE native, ranked;
DROP EXTENSION pg_sift_test;
