-- Test #26: sift_f2_scan_collect/part_open/scan_granules/prepare must not leak per-part x per-rescan memory into ExecutorState.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.enable_agg = off;

CREATE TABLE items (id int, tag text, score int) WITH (autovacuum_enabled = false);
CREATE INDEX items_idx ON items USING sift_col (id, tag, score)
	WITH (skip_index = 'tag: bloom');

CREATE PROCEDURE fill_parts() LANGUAGE plpgsql AS $$
BEGIN
	FOR b IN 0 .. 15 LOOP
		INSERT INTO items
		SELECT i, 't' || ((i + b) % 50), b * 100 + (i % 100)
		FROM generate_series(1, 2500) i;
		COMMIT;
	END LOOP;
END $$;
CALL fill_parts();
DROP PROCEDURE fill_parts();

CREATE TABLE probe (id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO probe SELECT g FROM generate_series(1, 300) g;
ANALYZE items, probe;

SET enable_seqscan = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;

EXPLAIN (COSTS OFF)
SELECT p.id, x.score
FROM probe p, LATERAL (
	SELECT i.score FROM items i WHERE i.id = p.id AND i.tag = 't7' LIMIT 5
) x;

BEGIN;
DECLARE c CURSOR FOR
	SELECT p.id, x.score
	FROM probe p, LATERAL (
		SELECT i.score FROM items i WHERE i.id = p.id AND i.tag = 't7' LIMIT 5
	) x;
FETCH ALL FROM c;
SELECT max(used_bytes) < 2 * 1024 * 1024 AS exec_mem_under_2mb
FROM pg_backend_memory_contexts
WHERE name = 'ExecutorState';
CLOSE c;
COMMIT;

RESET enable_seqscan;
RESET enable_hashjoin;
RESET enable_mergejoin;
RESET enable_material;
RESET sift.enable_agg;

DROP TABLE probe, items;
DROP EXTENSION pg_sift;
