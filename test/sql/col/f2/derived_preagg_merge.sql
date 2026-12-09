\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE telemetry (id bigint, sensor int, reading int);
CREATE INDEX telemetry_base ON telemetry USING sift_col (id, sensor, reading) WITH (key_order = 'id', preagg = 'off');
DO $$ BEGIN
	FOR b IN 0 .. 3 LOOP
		INSERT INTO telemetry SELECT b * 16000 + i, i % 5, i % 13 FROM generate_series(1, 16000) i;
		COMMIT;
	END LOOP;
END $$;
CREATE INDEX telemetry_summary ON telemetry USING sift_preagg (sensor) INCLUDE (reading) WITH (granularity = 'global');
SELECT count(*) AS source_parts FROM sift._test_f2_parts('telemetry_base', 1, NULL) WHERE level = 1;
SELECT done, rows_in, rows_out
FROM sift._test_f2_compact('telemetry_base', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts('telemetry_base', 1, NULL) WHERE level = 1));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('telemetry_summary');
SELECT value AS base_rows_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SET sift.enable_agg = off;
CREATE TEMP TABLE expected AS SELECT sensor, sum(reading), count(*) FROM telemetry GROUP BY sensor;
SET sift.enable_agg = on;
SELECT count(*) AS differences FROM ((SELECT sensor, sum(reading), count(*) FROM telemetry GROUP BY sensor) EXCEPT ALL TABLE expected) d;
SELECT count(*) AS problems FROM sift.check('telemetry_summary');
DROP TABLE telemetry, expected;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
