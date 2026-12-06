-- Wide-blob retry-exhaustion release & wide extent accounting in sift_table under stage_route_moved faults.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pg_temp.big_val(i int) RETURNS text LANGUAGE sql IMMUTABLE AS
$$ SELECT string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, 512) g $$;

CREATE TABLE wbr (id int, pad text, extra text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wbr SELECT 0, pg_temp.big_val(0), pg_temp.big_val(999);
SELECT used_blocks AS base_blocks FROM sift.space('wbr') \gset

-- K=1 vs K=4 wide-blob bursts exhausting stage routing retries at commit must free all staged blob extents.
BEGIN;
SET LOCAL sift.test_dsm_fail = 'stage_route_moved';
INSERT INTO wbr SELECT 1, pg_temp.big_val(1), pg_temp.big_val(-1);
COMMIT;

BEGIN;
SET LOCAL sift.test_dsm_fail = 'stage_route_moved';
INSERT INTO wbr SELECT g, pg_temp.big_val(g), pg_temp.big_val(-g) FROM generate_series(1, 16) g;
COMMIT;

SELECT count(*) = 0 AS check_clean_after_aborts FROM sift.check('wbr', false, 100);
SELECT used_blocks <= :base_blocks + 4 AS no_wide_extent_leak FROM sift.space('wbr');
SELECT count(*) AS rows_left, pad = pg_temp.big_val(0) AS base_intact FROM wbr GROUP BY pad;

-- Also verify DROP COLUMN + VACUUM with wide blobs passes sift.check with zero false positives or missed leaks.
INSERT INTO wbr SELECT g, pg_temp.big_val(g), pg_temp.big_val(-g) FROM generate_series(1, 10) g;
ALTER TABLE wbr DROP COLUMN extra;
DELETE FROM wbr WHERE id % 2 = 1;
VACUUM wbr;
SELECT count(*) = 0 AS check_clean_after_drop_col FROM sift.check('wbr', false, 100);
SELECT count(*) AS live_rows, bool_and(pad = pg_temp.big_val(id)) AS all_intact FROM wbr;

DROP TABLE wbr;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
