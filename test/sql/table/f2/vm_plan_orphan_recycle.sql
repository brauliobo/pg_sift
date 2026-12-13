-- VACUUM visibility-map planning must keep manifest parts and PartTail in sync across L0 slab flushes,
-- and orphan sweeps must drain recycled vblock runs and respect active checkout reservations so live
-- rows never lose their primary-key index entries during WITH HOLD cursors and maintenance.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE vmpr_sift (id int8 PRIMARY KEY, grp int, v int8, body text) USING sift_table WITH (autovacuum_enabled = off);
CREATE TABLE vmpr_heap (id int8 PRIMARY KEY, grp int, v int8, body text);

INSERT INTO vmpr_sift SELECT g, g % 16, g * 3, 'row' || g FROM generate_series(1, 512) g;
INSERT INTO vmpr_heap SELECT g, g % 16, g * 3, 'row' || g FROM generate_series(1, 512) g;
VACUUM vmpr_sift;
VACUUM vmpr_heap;

-- Free early vblocks into the recycle pool.
DELETE FROM vmpr_sift WHERE id <= 256;
DELETE FROM vmpr_heap WHERE id <= 256;
VACUUM vmpr_sift;
VACUUM vmpr_heap;

-- Open a WITH HOLD cursor, then mix recycled-vblock inserts, aborted inserts (orphan sweep),
-- slab-flushing updates, deletes, VACUUM, and sift.maintain().
BEGIN ISOLATION LEVEL REPEATABLE READ;
DECLARE c_sift CURSOR WITH HOLD FOR SELECT id, v FROM vmpr_sift WHERE id BETWEEN 257 AND 320 ORDER BY id;
DECLARE c_heap CURSOR WITH HOLD FOR SELECT id, v FROM vmpr_heap WHERE id BETWEEN 257 AND 320 ORDER BY id;
COMMIT;

INSERT INTO vmpr_sift SELECT g, g % 16, g, 'new' || g FROM generate_series(1001, 1200) g;
INSERT INTO vmpr_heap SELECT g, g % 16, g, 'new' || g FROM generate_series(1001, 1200) g;

-- Aborted insert marks orphans pending while recycled vblock runs exist.
BEGIN;
INSERT INTO vmpr_sift VALUES (999999, 0, 0, 'aborted');
ROLLBACK;

UPDATE vmpr_sift SET v = v + 10 WHERE id BETWEEN 1001 AND 1100 AND id % 3 = 0;
UPDATE vmpr_heap SET v = v + 10 WHERE id BETWEEN 1001 AND 1100 AND id % 3 = 0;
DELETE FROM vmpr_sift WHERE id BETWEEN 1001 AND 1100 AND id % 4 = 0;
DELETE FROM vmpr_heap WHERE id BETWEEN 1001 AND 1100 AND id % 4 = 0;

VACUUM vmpr_sift;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('vmpr_sift');
VACUUM vmpr_heap;

-- Held cursor must still match heap after commit + maintenance.
SELECT count(*) AS held_diff FROM (
  (SELECT id, v FROM vmpr_sift WHERE id BETWEEN 257 AND 320 EXCEPT SELECT id, v FROM vmpr_heap WHERE id BETWEEN 257 AND 320)
  UNION ALL
  (SELECT id, v FROM vmpr_heap WHERE id BETWEEN 257 AND 320 EXCEPT SELECT id, v FROM vmpr_sift WHERE id BETWEEN 257 AND 320)
) d;
FETCH 16 FROM c_sift;
FETCH 16 FROM c_heap;
CLOSE c_sift;
CLOSE c_heap;

-- Both index scan and seq scan on sift_table must agree with stock PostgreSQL heap.
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
SELECT (SELECT count(*) || '|' || count(DISTINCT id) || '|' || sum(id) || '|' || sum(v) FROM vmpr_sift WHERE id >= 1000)
     = (SELECT count(*) || '|' || count(DISTINCT id) || '|' || sum(id) || '|' || sum(v) FROM vmpr_heap WHERE id >= 1000) AS idx_matches_heap;
COMMIT;

BEGIN;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SELECT (SELECT count(*) || '|' || count(DISTINCT id) || '|' || sum(id) || '|' || sum(v) FROM vmpr_sift WHERE id >= 1000)
     = (SELECT count(*) || '|' || count(DISTINCT id) || '|' || sum(id) || '|' || sum(v) FROM vmpr_heap WHERE id >= 1000) AS seq_matches_heap;
COMMIT;

SELECT problem FROM sift.check('vmpr_sift'::regclass, true);
DROP TABLE vmpr_sift, vmpr_heap;
