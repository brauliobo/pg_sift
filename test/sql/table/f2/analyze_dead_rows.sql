-- ANALYZE counts as dead only the rows whose delete its snapshot sees (the 10 deleted ones): the rows of a transaction that is still running (here a prepared one) are neither live nor dead
-- to it, as in heap.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE adr (id int, v int) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO adr SELECT g, g FROM generate_series(1, 1000) g;
DELETE FROM adr WHERE id <= 10;
SELECT pg_stat_force_next_flush();
SELECT 1 AS flushed;
BEGIN;
INSERT INTO adr SELECT g, g FROM generate_series(1001, 1500) g;
PREPARE TRANSACTION 'adr_running';
ANALYZE adr;
SELECT pg_stat_clear_snapshot();
SELECT n_live_tup, n_dead_tup FROM pg_stat_user_tables WHERE relid = 'adr'::regclass;
ROLLBACK PREPARED 'adr_running';
SELECT count(*) AS rows FROM adr;
DROP TABLE adr;
