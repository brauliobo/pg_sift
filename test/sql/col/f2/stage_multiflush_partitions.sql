-- Multi-flush transaction write stage: after flushing 128 partitions, empty st->parts buffers
-- are dropped so subsequent INSERT+SELECT flushes stay O(F) rather than O(F * P). Only the cycles are
-- counted: the first flush writes every partition once, O(P) by design.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (id bigint, k bigint, v int, payload text) WITH (autovacuum_enabled = false);
CREATE INDEX events_idx ON events USING sift_col (id, k, v) WITH (key_order = 'k');
SELECT sift._test_f2_split_many('events_idx', 1, NULL, 127, 100) = 127 AS partitions_created;

BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = off;
INSERT INTO events SELECT g, g * 100, g, 'p' FROM generate_series(0, 127) g;
SELECT count(*) = 0 AS initial_flush FROM events WHERE k = 50;
SELECT pg_stat_get_xact_blocks_fetched('events_idx'::regclass) AS fetched_before \gset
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
SELECT pg_stat_get_xact_blocks_fetched('events_idx'::regclass) - :fetched_before BETWEEN 1 AND 5000 AS linear_idx_blks_fetched;
COMMIT;

SELECT count(*) = 228 AS total_rows, sum(v) = 8128 + 5050 AS total_sum FROM events;

DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift;
