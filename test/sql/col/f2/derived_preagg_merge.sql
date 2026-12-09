\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE telemetry (id bigint, sensor int, label text COLLATE "C", reading int);
CREATE INDEX telemetry_base ON telemetry USING sift_col (id, sensor, label, reading) WITH (key_order = 'id', preagg = 'off');
DO $$ BEGIN
	FOR b IN 0 .. 3 LOOP
		INSERT INTO telemetry SELECT b * 16000 + i, i % 5, (ARRAY['amber', 'citrus', 'elm', 'marble', 'river'])[1 + i % 5] || chr(97 + b), i % 13 FROM generate_series(1, 16000) i;
		COMMIT;
	END LOOP;
END $$;
CREATE INDEX telemetry_summary ON telemetry USING sift_preagg (sensor) INCLUDE (reading) WITH (granularity = 'global');
CREATE INDEX telemetry_text_summary ON telemetry USING sift_preagg (label) INCLUDE (reading) WITH (granularity = 'global');
SELECT count(*) AS source_parts FROM sift._test_f2_parts('telemetry_base', 1, NULL) WHERE level = 1;
SELECT done, rows_in, rows_out
FROM sift._test_f2_compact('telemetry_base', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('telemetry_base', 1, NULL) WHERE level = 1));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('telemetry_summary');
SELECT busy FROM sift.maintain('telemetry_text_summary');
SELECT value AS base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SET sift.enable_agg = off;
CREATE TEMP TABLE expected AS SELECT sensor, sum(reading), count(*) FROM telemetry GROUP BY sensor;
SET sift.enable_agg = on;
SELECT count(*) AS differences FROM ((SELECT sensor, sum(reading), count(*) FROM telemetry GROUP BY sensor) EXCEPT ALL TABLE expected) d;
SELECT count(*) AS problems FROM sift.check('telemetry_summary');
VACUUM (FREEZE, ANALYZE) telemetry;
CREATE FUNCTION pg_temp.text_rollup(OUT global_rollups int, OUT parity bool) LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT label, sum(reading), count(*) FROM telemetry GROUP BY label';
	plan jsonb;
	accel jsonb;
	native jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	global_rollups := coalesce((jsonb_path_query_first(plan, '$.**."Global Rollups Used"') #>> '{}')::int, 0);
	EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY t.label) FROM (' || q || ') t' INTO accel;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(to_jsonb(t) ORDER BY t.label) FROM (' || q || ') t' INTO native;
	parity := accel IS NOT DISTINCT FROM native;
END $$;
SELECT * FROM pg_temp.text_rollup();
SELECT count(*) AS problems FROM sift.check('telemetry_text_summary');
DROP TABLE telemetry, expected;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
