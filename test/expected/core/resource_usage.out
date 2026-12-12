SET client_min_messages = warning;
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
DROP TABLE native, ranked;
