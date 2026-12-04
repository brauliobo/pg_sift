-- The lazy slot of a Format 2 sift_table keeps what its values point into until they are copied, a slot of another kind gets copies, a column delta replaces a wide
-- value kept in its reference, the rows of a virtual block are read as a page however many versions it holds, and ANALYZE counts the rows of a rolled back insert as dead.
-- Each runs with the backend cache and without it (sift.backend_cache_kb = 0), where a granule goes with its last reference.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/table/f2/slot_wide_stage.sql
SET sift.backend_cache_kb = 0;
\ir test/common/sql/table/f2/slot_wide_stage.sql
RESET sift.backend_cache_kb;
