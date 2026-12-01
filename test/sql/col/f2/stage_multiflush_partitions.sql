-- Multi-flush transaction write stage: after flushing 128 partitions, empty st->parts buffers
-- are dropped so subsequent INSERT+SELECT flushes stay O(F) rather than O(F * P).
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (id bigint, k bigint, v int, payload text) WITH (autovacuum_enabled = false);
CREATE INDEX events_idx ON events USING sift_col (id, k, v) WITH (key_order = 'k');
SELECT sift._test_f2_split_many('events_idx', 1, NULL, 127, 100) = 127 AS partitions_created;

SELECT pg_stat_force_next_flush();
SELECT coalesce(idx_blks_hit, 0) AS hits_before
FROM pg_statio_user_indexes
WHERE indexrelname = 'events_idx' \gset

BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = off;
INSERT INTO events SELECT g, g * 100, g, 'p' FROM generate_series(0, 127) g;
SELECT count(*) = 0 AS initial_flush FROM events WHERE k = 50;
DO $$
DECLARE
	c bigint;
BEGIN
	FOR i IN 1..100 LOOP
		INSERT INTO events VALUES (1000 + i, 50, i, 'p');
		EXECUTE 'SELECT count(*) FROM events WHERE k = 50' INTO c;
		IF c <> i THEN
			RAISE EXCEPTION 'unexpected row count % at cycle %', c, i;
		END IF;
	END LOOP;
END $$;
COMMIT;

SELECT pg_stat_force_next_flush();
SELECT (idx_blks_hit - :hits_before) < 5000 AS linear_idx_blks_hit
FROM pg_statio_user_indexes
WHERE indexrelname = 'events_idx';

SELECT count(*) = 228 AS total_rows, sum(v) = 8128 + 5050 AS total_sum FROM events;

DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift;
