-- An index-fetch miss after a manifest change must not stamp the newer manifest_version
-- onto a still-cached granule and partition entry, or a subsequent hit in that granule
-- would read the retired/recycled PartTail block as current (XX002 corruption).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE fsv_sift (id int PRIMARY KEY, v int NOT NULL, w text NOT NULL) USING sift_table WITH (autovacuum_enabled = off);
CREATE TABLE fsv_heap (id int PRIMARY KEY, v int NOT NULL, w text NOT NULL);
INSERT INTO fsv_sift SELECT g, g, repeat(md5(g::text), 700) FROM generate_series(1, 20) g;
INSERT INTO fsv_heap SELECT g, g, repeat(md5(g::text), 700) FROM generate_series(1, 20) g;
DELETE FROM fsv_sift WHERE id = 20;
DELETE FROM fsv_heap WHERE id = 20;
VACUUM (FREEZE) fsv_sift;
VACUUM (FREEZE) fsv_heap;
DELETE FROM fsv_sift WHERE id = 2;
DELETE FROM fsv_heap WHERE id = 2;
INSERT INTO fsv_sift SELECT g, g, repeat(md5(g::text), 700) FROM generate_series(30, 40) g;
INSERT INTO fsv_heap SELECT g, g, repeat(md5(g::text), 700) FROM generate_series(30, 40) g;

BEGIN;
SELECT pg_current_xact_id() IS NOT NULL AS has_xid;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_bitmapscan = off;
DECLARE c_sift CURSOR FOR SELECT id, v, length(w) FROM fsv_sift WHERE id BETWEEN 1 AND 10 ORDER BY id;
DECLARE c_heap CURSOR FOR SELECT id, v, length(w) FROM fsv_heap WHERE id BETWEEN 1 AND 10 ORDER BY id;
FETCH 1 FROM c_sift;
FETCH 1 FROM c_heap;
DO $$
BEGIN
	FOR i IN 1..60 LOOP
		INSERT INTO fsv_sift VALUES (100 + i, i, repeat(md5(i::text), 700));
		UPDATE fsv_sift SET v = v + 1 WHERE id = 100 + i;
		PERFORM sift.table_maintain('fsv_sift'::regclass);
	END LOOP;
END $$;
FETCH ALL FROM c_sift;
FETCH ALL FROM c_heap;
COMMIT;

SELECT problem FROM sift.check('fsv_sift'::regclass, true);
DROP TABLE fsv_sift, fsv_heap;
