-- Fast synthetic regression test for Wave 2 delta optimizations:
-- 1) Parallel sift_col scan with 1 dirty col_delta granule out of many clean granules:
--    clean granules skip TID decoding & heap vetting, while dirty granule keeps SIFT_VET_COL_DELTA active.
-- 2) MVCC correctness under concurrent uncommitted col_delta update (dblink) and own-txn rollback.
-- 3) sift_table multi-granule unmaintained col_delta (1..20 updated rows) parity for serial & parallel
--    scans across unpatched dictionary-coded columns and patched columns.
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=1024';
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET jit = off;

CREATE FUNCTION dcfp_md5(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    EXECUTE format('SELECT coalesce(md5(string_agg(r::text, E''\n'' ORDER BY r::text)), '''') FROM (%s) r', q) INTO r;
    RETURN r;
END $$;

CREATE FUNCTION dcfp_explain_lines(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, SIFT, COSTS OFF, TIMING OFF) ' || q;
    ELSE
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF) ' || q;
    END IF;
END $$;

-- 1) sift_col with 20 granules, track_changes='id', settled inserts, 1 dirty col_delta granule
CREATE TABLE dcfp_col (
    id int PRIMARY KEY,
    grp int NOT NULL,
    val int NOT NULL,
    tag text NOT NULL,
    note text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE dcfp_col_h (LIKE dcfp_col INCLUDING ALL) WITH (autovacuum_enabled = false);

INSERT INTO dcfp_col
SELECT g, g % 19, g % 100, 'tag-' || (g % 25), 'note-' || (g % 40)
FROM generate_series(1, 12288) g;
INSERT INTO dcfp_col_h SELECT * FROM dcfp_col;

CREATE INDEX dcfp_col_idx ON dcfp_col
    USING sift_col (id, grp, val, tag, note)
    WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) dcfp_col, dcfp_col_h;

-- Single-row col_delta update -> 1 dirty granule out of ~20
UPDATE dcfp_col   SET note = 'patched-single' WHERE id = 5000;
UPDATE dcfp_col_h SET note = 'patched-single' WHERE id = 5000;

SELECT live_rows = 12288 AND dead_rows = 0 AS stayed_col_delta
FROM sift.status('dcfp_col_idx');

-- Serial and parallel parity on unpatched & patched columns
SET max_parallel_workers_per_gather = 4;
SELECT
    dcfp_md5('SELECT grp, count(*), sum(val) FROM dcfp_col GROUP BY grp')
        = dcfp_md5('SELECT grp, count(*), sum(val) FROM dcfp_col_h GROUP BY grp') AS par_unpatched_same,
    dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col GROUP BY tag')
        = dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col_h GROUP BY tag') AS par_patched_same;

-- Verify parallel Sift Aggregate node AND SIFT_VET_COL_DELTA active on dirty granule (only ~1 heap block vetted, not full heap)
WITH plan AS (
    SELECT line FROM dcfp_explain_lines('SELECT grp, count(*), sum(val) FROM dcfp_col GROUP BY grp') AS line
)
SELECT
    bool_or(line LIKE '%Parallel Custom Scan (Sift Aggregate)%') AS uses_par_agg,
    (current_setting('server_version_num')::int < 180000
        OR bool_or(line LIKE '%rows checked against heap%col_delta=%')) AS has_col_delta_vet
FROM plan;

-- 2) MVCC correctness under concurrent uncommitted col_delta update via dblink
SELECT dblink_connect('dcfp_w', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('dcfp_w', 'BEGIN');
SELECT dblink_exec('dcfp_w', 'UPDATE dcfp_col SET note = ''uncommitted-x'' WHERE id = 8000');
-- Force flush of uncommitted col_delta into the chain
SELECT n FROM dblink('dcfp_w', 'SELECT count(*) FROM dcfp_col WHERE id = 8000') AS t(n bigint);

-- Concurrent reader must NOT see uncommitted col_delta update in parallel scan
SELECT
    dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col GROUP BY tag')
        = dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col_h GROUP BY tag') AS par_hides_uncommitted;

SELECT dblink_exec('dcfp_w', 'COMMIT');
SELECT dblink_disconnect('dcfp_w');
UPDATE dcfp_col_h SET note = 'uncommitted-x' WHERE id = 8000;

-- After commit, parallel reader MUST see committed col_delta update
SELECT
    dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col GROUP BY tag')
        = dcfp_md5('SELECT tag, count(*), count(DISTINCT note) FROM dcfp_col_h GROUP BY tag') AS par_sees_committed;

-- Own-transaction uncommitted col_delta update + ROLLBACK
BEGIN;
UPDATE dcfp_col SET note = 'own-uncommitted' WHERE id = 10000;
SELECT count(*) = 1 AS own_txn_sees_update FROM dcfp_col WHERE note = 'own-uncommitted';
ROLLBACK;
SELECT count(*) = 0 AS rollback_hides_update FROM dcfp_col WHERE note = 'own-uncommitted';

-- 3) sift_table multi-granule unmaintained col_delta (1..20 updated rows) serial & parallel parity
CREATE TABLE dcfp_tbl (
    id int NOT NULL,
    grp int NOT NULL,
    val int NOT NULL,
    tag text NOT NULL,
    note text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE dcfp_tbl_h (LIKE dcfp_tbl) WITH (autovacuum_enabled = false);

INSERT INTO dcfp_tbl
SELECT g, g % 19, g % 100, 'tag-' || (g % 25), 'note-' || (g % 40)
FROM generate_series(1, 12288) g;
INSERT INTO dcfp_tbl_h SELECT * FROM dcfp_tbl;
SELECT busy FROM sift.table_maintain('dcfp_tbl');
VACUUM (ANALYZE) dcfp_tbl, dcfp_tbl_h;

-- Small-to-medium unmaintained col_delta: 12 rows updated across a few granules
UPDATE dcfp_tbl   SET note = 'tbl-patched-' || id, val = val + 500 WHERE id % 1021 = 0;
UPDATE dcfp_tbl_h SET note = 'tbl-patched-' || id, val = val + 500 WHERE id % 1021 = 0;

SET max_parallel_workers_per_gather = 0;
SELECT
    dcfp_md5('SELECT tag, count(*), sum(val) FROM dcfp_tbl GROUP BY tag')
        = dcfp_md5('SELECT tag, count(*), sum(val) FROM dcfp_tbl_h GROUP BY tag') AS tbl_ser_tag_val_same,
    dcfp_md5('SELECT grp, count(*), count(DISTINCT note) FROM dcfp_tbl WHERE val > 50 GROUP BY grp')
        = dcfp_md5('SELECT grp, count(*), count(DISTINCT note) FROM dcfp_tbl_h WHERE val > 50 GROUP BY grp') AS tbl_ser_filt_same;

SET max_parallel_workers_per_gather = 4;
SELECT
    dcfp_md5('SELECT tag, count(*), sum(val) FROM dcfp_tbl GROUP BY tag')
        = dcfp_md5('SELECT tag, count(*), sum(val) FROM dcfp_tbl_h GROUP BY tag') AS tbl_par_tag_val_same,
    dcfp_md5('SELECT grp, count(*), count(DISTINCT note) FROM dcfp_tbl WHERE val > 50 GROUP BY grp')
        = dcfp_md5('SELECT grp, count(*), count(DISTINCT note) FROM dcfp_tbl_h WHERE val > 50 GROUP BY grp') AS tbl_par_filt_same;

DROP TABLE dcfp_col, dcfp_col_h, dcfp_tbl, dcfp_tbl_h;
DROP FUNCTION dcfp_md5(text), dcfp_explain_lines(text);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
