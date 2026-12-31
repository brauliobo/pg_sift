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

SET work_mem = '4MB';
SET maintenance_work_mem = '8MB';
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.enable_agg = off;
CREATE FUNCTION pg_temp.routes(OUT entries bigint, OUT descents bigint, OUT pages bigint, OUT misses bigint,
	OUT checks bigint, OUT moved bigint, OUT stages bigint, OUT deletes bigint,
	OUT temp_read bigint, OUT temp_written bigint, OUT hits bigint, OUT reads bigint,
	OUT dirtied bigint, OUT written bigint, OUT wal_bytes bigint)
RETURNS record LANGUAGE C AS 'pg_sift', 'sift_test_f2_stage_routes';

CREATE PROCEDURE pg_temp.route_writes(p int, fmt text) LANGUAGE plpgsql AS $$
DECLARE
	h int;
	s record;
BEGIN
	PERFORM set_config('sift.format_version', fmt, false);
	CREATE TABLE routed (id bigint, k bigint, v int) WITH (autovacuum_enabled = false);
	CREATE TABLE twin (LIKE routed) WITH (autovacuum_enabled = false);
	CREATE INDEX routed_idx ON routed USING sift_col (id, k, v) WITH (key_order = 'k', track_changes = 'ctid');
	PERFORM sift._test_f2_split_many('routed_idx', 1, NULL, p - 1, 100);
	COMMIT;
	SELECT partdir_level INTO STRICT h FROM sift._test_f2_meta('routed_idx')
	WHERE npartitions = p AND major || '.' || minor = fmt;
	FOR pass IN 1..2 LOOP
		FOR op IN 1..3 LOOP
			PERFORM pg_temp.routes();
			FOR i IN 1..16 LOOP
				CASE op
					WHEN 1 THEN INSERT INTO routed VALUES (i, 60000 + i, 1);
					WHEN 2 THEN UPDATE routed SET k = k + 100 WHERE id = i;
					WHEN 3 THEN DELETE FROM routed WHERE id = i;
				END CASE;
				IF NOT FOUND THEN RAISE EXCEPTION 'missing row %', i; END IF;
				COMMIT;
			END LOOP;
			SELECT * INTO STRICT s FROM pg_temp.routes();
			IF s.stages <> 16 OR s.checks <> 16 OR s.entries <> 32 OR s.descents <> 32
				OR s.temp_read <> 0 OR s.temp_written <> 0
				OR s.pages <> 32 * (h + 1) OR s.misses <> 0 OR s.moved <> 0
				OR s.deletes <> (CASE WHEN op = 1 THEN 0 ELSE 16 END) THEN
				RAISE EXCEPTION 'unexpected routing for % partitions, operation %: %', p, op, s;
			END IF;
			CASE op
				WHEN 1 THEN INSERT INTO twin SELECT i, 60000 + i, 1 FROM generate_series(1, 16) i;
				WHEN 2 THEN UPDATE twin SET k = k + 100;
				WHEN 3 THEN DELETE FROM twin;
			END CASE;
			SET LOCAL enable_seqscan = off;
			IF EXISTS ((TABLE routed EXCEPT ALL TABLE twin) UNION ALL (TABLE twin EXCEPT ALL TABLE routed)) THEN
				RAISE EXCEPTION 'wrong rows after operation %', op;
			END IF;
			COMMIT;
		END LOOP;
	END LOOP;
	IF EXISTS (SELECT FROM sift.check('routed_idx', false, 100)) THEN
		RAISE EXCEPTION 'invalid index with % partitions', p;
	END IF;
	DROP TABLE routed, twin;
END $$;
CALL pg_temp.route_writes(32, '2.0');
CALL pg_temp.route_writes(128, '2.0');
CALL pg_temp.route_writes(512, '2.0');
CALL pg_temp.route_writes(32, '2.1');
CALL pg_temp.route_writes(128, '2.1');
CALL pg_temp.route_writes(512, '2.1');

CREATE TABLE routed (k bigint) WITH (autovacuum_enabled = false);
CREATE INDEX routed_idx ON routed USING sift_col (k) WITH (key_order = 'k');
DO $$ BEGIN PERFORM pg_temp.routes(); END $$;
BEGIN;
INSERT INTO routed VALUES (100), (99);
SELECT sift._test_f2_split('routed_idx', 1, NULL, 100) AS right_id \gset
SAVEPOINT s;
INSERT INTO routed VALUES (101);
ROLLBACK TO s;
COMMIT;
\pset format unaligned
\pset tuples_only on
SELECT moved = 1 AND misses = 1 AND pages = 0 AS split_rerouted FROM pg_temp.routes();
SELECT count(*) = 2 AND bool_and(has_slab) AS both_owners FROM sift._test_f2_partitions('routed_idx');
SET enable_seqscan = off;
SELECT array_agg(k ORDER BY k) = ARRAY[99,100]::bigint[] AS split_rows FROM routed;
SELECT count(*) = 0 AS clean FROM sift.check('routed_idx', false, 100);
DROP TABLE routed;

CREATE PROCEDURE pg_temp.hot_split(href bool) LANGUAGE plpgsql AS $$
BEGIN
	CREATE TABLE routed (k bigint) WITH (autovacuum_enabled = false);
	CREATE INDEX routed_idx ON routed USING sift_col (k) WITH (key_order = 'k');
	COMMIT;
	INSERT INTO routed VALUES (99), (100);
	PERFORM sift._test_f2_split('routed_idx', 1, NULL, 100);
	IF NOT sift._test_f2_l0_hot_promote('routed_idx', href) THEN
		RAISE EXCEPTION 'failed to promote left partition';
	END IF;
	PERFORM pg_temp.routes();
	COMMIT;
	IF (SELECT walked_rows FROM sift._test_f2_l0_totals('routed_idx')) IS DISTINCT FROM 1
		OR NOT EXISTS (SELECT FROM sift._test_f2_partitions('routed_idx') WHERE key_lo = 100 AND has_slab)
		OR (SELECT moved FROM pg_temp.routes()) <> 1 THEN
		RAISE EXCEPTION 'wrong partition after hot promotion (heap references %)', href;
	END IF;
	SET LOCAL enable_seqscan = off;
	IF (SELECT array_agg(k ORDER BY k) FROM routed WHERE k > 0) IS DISTINCT FROM ARRAY[99,100]::bigint[]
		OR EXISTS (SELECT FROM sift.check('routed_idx', true, 100)) THEN
		RAISE EXCEPTION 'wrong rows after hot promotion (heap references %)', href;
	END IF;
	INSERT INTO routed VALUES (98);
	COMMIT;
	SET LOCAL enable_seqscan = off;
	IF (SELECT array_agg(k ORDER BY k) FROM routed WHERE k > 0) IS DISTINCT FROM ARRAY[98,99,100]::bigint[] THEN
		RAISE EXCEPTION 'wrong rows after a later write (heap references %)', href;
	END IF;
	DROP TABLE routed;
END $$;
CALL pg_temp.hot_split(true);
CALL pg_temp.hot_split(false);
DROP EXTENSION pg_sift_test, pg_sift;
