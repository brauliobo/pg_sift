-- A part that holds frozen rows beside rows of a recent transaction is rewritten once, when VACUUM freezes it, and not by every
-- maintenance pass before that. The rewrite copies the granules without deleted rows as they are and encodes only the others again.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE mixed_part (id int PRIMARY KEY, v text NOT NULL) USING sift_table WITH (autovacuum_enabled = off);

CREATE FUNCTION add_batch(lo int, hi int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO mixed_part SELECT i, 'row ' || i FROM generate_series(lo, hi) i;
	PERFORM sift.promote('mixed_part');
END $$;
CREATE VIEW compacted AS
	SELECT calls, granules_copied, granules_reencoded, dead_dropped FROM sift._test_f2_compact_stats(true);

SELECT add_batch(1, 1536);
SELECT add_batch(1537, 3072);
SELECT * FROM compacted;
SELECT level, rows, unfrozen, min_xid::text::int > 2 AS tells_oldest FROM sift.parts('mixed_part') ORDER BY part_gen;

SELECT add_batch(3073, 4608);
SELECT * FROM compacted;

DELETE FROM mixed_part WHERE id % 97 = 0 AND id < 600;
VACUUM (FREEZE) mixed_part;
SELECT * FROM compacted;
SELECT level, rows, dead_rows, unfrozen FROM sift.parts('mixed_part') ORDER BY part_gen;

SELECT add_batch(4609, 6144);
SELECT sift.merge('mixed_part', true) AS merged;
SELECT calls > 0 AS called, granules_copied >= 6 AS copied, granules_reencoded FROM compacted;

SELECT count(*), sum(id) = (SELECT sum(i) FROM generate_series(1, 6144) i WHERE i % 97 <> 0 OR i >= 600) AS same_rows
FROM mixed_part;
SELECT count(*) AS check_errors FROM sift.check('mixed_part');

DROP VIEW compacted;
DROP TABLE mixed_part;
DROP FUNCTION add_batch(int, int);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
