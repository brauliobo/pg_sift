-- Partition-shared column delta mapcache across multiple part_gens in one partition:
-- interleaved UPDATEs, savepoint rollbacks, point index fetches, full scans, and maintenance GC
-- match the heap twin across all parts.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE sp (id int PRIMARY KEY, grp int, val int, tag text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE sph (LIKE sp INCLUDING ALL);

-- Create multiple distinct parts in the same partition via separate bulk loads.
INSERT INTO sp SELECT g, g % 16, g, 'p1_' || g FROM generate_series(1, 1500) g;
INSERT INTO sp SELECT g, g % 16, g, 'p2_' || g FROM generate_series(1501, 3000) g;
INSERT INTO sp SELECT g, g % 16, g, 'p3_' || g FROM generate_series(3001, 4500) g;
INSERT INTO sp SELECT g, g % 16, g, 'p4_' || g FROM generate_series(4501, 6000) g;
INSERT INTO sph SELECT * FROM sp;

CREATE FUNCTION sp_same() RETURNS boolean LANGUAGE sql AS $$
	SELECT NOT EXISTS (SELECT * FROM sp EXCEPT SELECT * FROM sph)
	   AND NOT EXISTS (SELECT * FROM sph EXCEPT SELECT * FROM sp) $$;

CREATE FUNCTION sp_point_same(ids int[]) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	k int;
	r1 record;
	r2 record;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	FOREACH k IN ARRAY ids LOOP
		SELECT id, grp, val, tag INTO r1 FROM sp WHERE id = k;
		SELECT id, grp, val, tag INTO r2 FROM sph WHERE id = k;
		IF r1 IS DISTINCT FROM r2 THEN
			RETURN false;
		END IF;
	END LOOP;
	RETURN true;
END $$;

-- Patch rows across all 4 parts in multiple transactions to populate the shared partition col_delta chain.
UPDATE sp SET val = val + 10 WHERE id IN (10, 1600, 3100, 4600);
UPDATE sph SET val = val + 10 WHERE id IN (10, 1600, 3100, 4600);
SELECT sp_point_same(ARRAY[10, 500, 1600, 2500, 3100, 4000, 4600, 5900]) AS pts_1, sp_same() AS full_1;

UPDATE sp SET val = val + 20, tag = tag || '_u' WHERE id % 13 = 0;
UPDATE sph SET val = val + 20, tag = tag || '_u' WHERE id % 13 = 0;
SELECT sp_point_same(ARRAY[13, 1508, 3003, 4511, 5993]) AS pts_2, sp_same() AS full_2;

-- Savepoint rollback + committed update across multiple parts in one transaction.
BEGIN;
UPDATE sp SET val = val + 5 WHERE id % 17 = 0;
UPDATE sph SET val = val + 5 WHERE id % 17 = 0;
SAVEPOINT s1;
UPDATE sp SET val = -999, tag = 'aborted' WHERE id % 19 = 0;
ROLLBACK TO s1;
SELECT sp_point_same(ARRAY[17, 19, 1513, 1520, 3009, 3021, 4505, 4522]) AS pts_in_tx, sp_same() AS full_in_tx;
COMMIT;
SELECT sp_point_same(ARRAY[17, 19, 1513, 1520, 3009, 3021, 4505, 4522]) AS pts_after_tx, sp_same() AS full_after_tx;

-- Delete subset and run maintenance (compaction + col_delta GC), then patch and probe again.
DELETE FROM sp WHERE id % 23 = 0;
DELETE FROM sph WHERE id % 23 = 0;
SELECT sift.table_maintain('sp') IS NOT NULL AS maintained;
UPDATE sp SET val = val + 100 WHERE id % 29 = 0;
UPDATE sph SET val = val + 100 WHERE id % 29 = 0;
SELECT sp_point_same(ARRAY[23, 29, 1508, 3016, 4524, 5974]) AS pts_post_maint, sp_same() AS full_post_maint;

-- Full-table UPDATE across all parts under a tight backend cache budget exercises
-- per-part_gen non-MVCC lookups and MVCC fallback when the chain exceeds half the budget.
SET sift.backend_cache_kb = '64kB';
UPDATE sp SET val = val + 1, tag = tag || '_all';
UPDATE sph SET val = val + 1, tag = tag || '_all';
SELECT sp_point_same(ARRAY[1, 1500, 1501, 3000, 3001, 4500, 4501, 6000]) AS pts_tight, sp_same() AS full_tight;
RESET sift.backend_cache_kb;

SELECT count(*) AS check_problems FROM sift.check('sp'::regclass, true);

DROP TABLE sp, sph;
DROP FUNCTION sp_same(), sp_point_same(int[]);
