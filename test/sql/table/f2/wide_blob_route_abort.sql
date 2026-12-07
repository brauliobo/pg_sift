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

-- Post-WAL manifest_drop_snap failure during < 256-row append_slab() must disarm wide blobs.
CREATE TABLE wbr2 (id int, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wbr2 SELECT g, md5(g::text) FROM generate_series(1, 256) g;
SELECT count(*) AS wbr2_warm FROM wbr2;

BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
INSERT INTO wbr2 SELECT g, pg_temp.big_val(g) FROM generate_series(1001, 1002) g;
SELECT count(*) FROM wbr2;
COMMIT;

SELECT count(*) = 0 AS check_clean_after_slab_dsm_fail FROM sift.check('wbr2', true);
INSERT INTO wbr2 SELECT g, pg_temp.big_val(g) FROM generate_series(257, 260) g;
VACUUM wbr2;
SELECT count(*) = 0 AS check_clean_after_slab_vac FROM sift.check('wbr2', true);
SELECT count(*) AS wbr2_warm_2 FROM wbr2;

BEGIN;
SET LOCAL sift.test_dsm_fail = 'manifest_drop_snap';
DELETE FROM wbr2 WHERE id = 257;
INSERT INTO wbr2 VALUES (257, pg_temp.big_val(2257));
COMMIT;

SELECT count(*) = 0 AS check_clean_after_slab_del_dsm_fail FROM sift.check('wbr2', true);
INSERT INTO wbr2 SELECT g, pg_temp.big_val(g) FROM generate_series(261, 262) g;
VACUUM wbr2;
SELECT count(*) = 0 AS check_clean_after_slab_del_vac FROM sift.check('wbr2', true);
SELECT count(*) AS wbr2_rows,
       bool_and(pad = CASE WHEN id <= 256 THEN md5(id::text) ELSE pg_temp.big_val(id) END) AS wbr2_intact
FROM wbr2;

DROP TABLE wbr, wbr2;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
