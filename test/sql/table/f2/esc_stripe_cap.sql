-- Format 2.0 coarse row-lock stripe-full fallback: when a directory stripe fills,
-- compatible coarse locks fall back to PG heavyweight LOCKTAG_PAGE locks with 0 53400 errors,
-- while conflicting coarse/row locks still block or fail with 55P03.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'rowlock_escalate_at=4';
SET sift.test_esc_buckets = 4;

CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE TABLE items (id int, val int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, g FROM generate_series(1, 20) g;

-- Six compatible FOR KEY SHARE coarse escalations exceed the 4-entry stripe cap (0 53400 errors).
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_1';
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_2';
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_3';
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_4';
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_5';
BEGIN; SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s; PREPARE TRANSACTION 'esc_k_6';

-- A 7th compatible FOR KEY SHARE lock succeeds.
BEGIN;
SELECT count(*) AS compat_locks FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s;
COMMIT;

-- A conflicting FOR UPDATE NOWAIT still fails with lock_not_available (55P03).
SELECT pg_temp.state_of('SELECT 1 FROM items WHERE id = 1 FOR UPDATE NOWAIT') AS conflict_nowait;

COMMIT PREPARED 'esc_k_1';
COMMIT PREPARED 'esc_k_2';
COMMIT PREPARED 'esc_k_3';
COMMIT PREPARED 'esc_k_4';
COMMIT PREPARED 'esc_k_5';
COMMIT PREPARED 'esc_k_6';

DROP TABLE items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
