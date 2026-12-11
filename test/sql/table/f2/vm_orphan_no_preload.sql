-- A server without pg_sift in shared_preload_libraries never turns on the visibility map of a sift_table: the maintenance of a table whose dropped parts left orphans in
-- its indexes, run while a writer of the table is open, marks the orphans but leaves the map off, and DML on it goes on.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE TABLE vo (id int PRIMARY KEY, ts timestamptz NOT NULL, v int) USING sift_table;
INSERT INTO vo SELECT i, '2030-01-01', i FROM generate_series(1, 3000) i;
VACUUM (FREEZE) vo;
SELECT parts_dropped, rows_dropped FROM sift.drop_parts_before('vo', '2030-01-02');

BEGIN;
INSERT INTO vo SELECT i, '2030-01-03', i FROM generate_series(1, 3000) i;
SELECT busy FROM sift.table_maintain('vo');
SELECT ro_compat_flags & 32 AS vm_feature, sift._test_f2_state_flags('vo') & 16 AS orphan_mark, pg_relation_size('vo', 'vm') AS vm_bytes
FROM sift._test_f2_meta_caps('vo');
UPDATE vo SET v = v + 1 WHERE id % 5 = 0;
COMMIT;
VACUUM vo;
SELECT ro_compat_flags & 32 AS vm_feature FROM sift._test_f2_meta_caps('vo');
DELETE FROM vo WHERE id % 7 = 0;
SELECT count(*), sum(v) FROM vo;

DROP TABLE vo;
DROP EXTENSION pg_sift_test, pg_sift;
