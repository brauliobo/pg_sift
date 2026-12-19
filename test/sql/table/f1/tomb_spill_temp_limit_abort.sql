-- Format 1 sift_table tombstone spill under temp_file_limit: when a DELETE
-- exceeds temp_file_limit while spilling sorted runs, transaction abort must
-- close the runs cleanly instead of raising temp_file_limit recursively inside
-- AbortTransaction until PANIC: ERRORDATA_STACK_SIZE exceeded.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = on;

CREATE TABLE f1_ts_abort (id bigint PRIMARY KEY, ts timestamptz NOT NULL, grp int, y bigint) USING sift_table;
INSERT INTO f1_ts_abort
SELECT g, '2026-01-01'::timestamptz + (g / 1000) * interval '1 day', g % 64, (g * 7) % 500
FROM generate_series(1, 60000) g; -- 60000 rows so the two DELETEs exceed the 2MB tombstone cache and 1MB temp_file_limit
VACUUM (FREEZE, ANALYZE) f1_ts_abort;

SET sift.backend_cache_kb = 2048;
SET temp_file_limit = '1MB';

DELETE FROM f1_ts_abort WHERE id % 2 = 0;
-- Exceeds temp_file_limit during tombstone spill; must raise a single clean ERROR
DELETE FROM f1_ts_abort WHERE id % 4 = 1;

-- Backend is still alive and the aborted DELETE did not commit
RESET temp_file_limit;
SELECT count(*) FROM f1_ts_abort;
DELETE FROM f1_ts_abort WHERE id = 1;
SELECT count(*) FROM f1_ts_abort;

DROP TABLE f1_ts_abort;
RESET sift.backend_cache_kb;
RESET sift.test_create_format1;
