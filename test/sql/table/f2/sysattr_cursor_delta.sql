-- The system columns of a row that a later command of the transaction updates in place (a column delta) are those of the version the snapshot of the reader sees: a cursor opened before the
-- update reads the old value with the insert as its xmin and the update as its xmax, as on a heap; RETURNING of the update itself reads the new version.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE scd_sift (id int PRIMARY KEY, counter_a int) USING sift_table WITH (autovacuum_enabled = off);
CREATE TABLE scd_heap (id int PRIMARY KEY, counter_a int);
INSERT INTO scd_sift SELECT g, g FROM generate_series(1, 3) g;
INSERT INTO scd_heap SELECT g, g FROM generate_series(1, 3) g;
BEGIN;
DECLARE c_sift CURSOR FOR SELECT id, counter_a, xmin = pg_current_xact_id()::xid AS own_xmin, xmax = pg_current_xact_id()::xid AS own_xmax FROM scd_sift ORDER BY id;
DECLARE c_heap CURSOR FOR SELECT id, counter_a, xmin = pg_current_xact_id()::xid AS own_xmin, xmax = pg_current_xact_id()::xid AS own_xmax FROM scd_heap ORDER BY id;
UPDATE scd_sift SET counter_a = counter_a + 10 RETURNING id, counter_a, xmin = pg_current_xact_id()::xid AS own_xmin, xmax AS xmax_raw;
UPDATE scd_heap SET counter_a = counter_a + 10 RETURNING id, counter_a, xmin = pg_current_xact_id()::xid AS own_xmin, xmax AS xmax_raw;
FETCH ALL FROM c_sift;
FETCH ALL FROM c_heap;
COMMIT;
DROP TABLE scd_sift;
DROP TABLE scd_heap;
