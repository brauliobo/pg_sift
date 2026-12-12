-- Scans that end in any order (cursors closed early, a savepoint rollback, a failed scan) keep retired pages of a sift_table
-- until the last scan that depends on them ends, and every answer matches a heap twin. Ten cursors over sixteen partitions
-- exceed the per-file reader slots, so this also covers the backend-wide protection. Runs on Format 2.0 and 2.1 tables.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.async_maintenance = off;
\set VERBOSITY terse
\set fmt '2.0'
\ir test/common/sql/table/f2/cursor_release_order.sql
\set fmt '2.1'
\ir test/common/sql/table/f2/cursor_release_order.sql
DROP EXTENSION pg_sift_test;
