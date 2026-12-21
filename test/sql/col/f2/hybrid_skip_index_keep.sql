-- Hybrid compaction and col_delta fold keep explicit skip indexes on rewritten granules.
\set ON_ERROR_STOP 1

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE hybrid_skip_tbl (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL,
    t2 text NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('hybrid_skip_tbl', 'key_order', 'id');
SELECT sift.table_set_option('hybrid_skip_tbl', 'skip_index', 't1:bloom, t2:bloom');

INSERT INTO hybrid_skip_tbl
SELECT i, (i % 50) + 1, i % 100,
       'tok_' || (i / 10)::text,
       'alt_' || (i / 10)::text
FROM generate_series(1, 32768) i;
VACUUM (FREEZE) hybrid_skip_tbl;

CREATE TABLE hybrid_skip_col (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL,
    t2 text NOT NULL
) WITH (autovacuum_enabled = off);
INSERT INTO hybrid_skip_col SELECT * FROM hybrid_skip_tbl;

CREATE INDEX idx_hybrid_skip_col ON hybrid_skip_col
    USING sift_col (id, entity_id, val, t1, t2)
    WITH (key_order = 'id', skip_index = 't1:bloom, t2:bloom');
VACUUM (FREEZE) hybrid_skip_col;

CREATE TEMP TABLE _skip_metrics (
    tbl_skip_before bigint,
    tbl_skip_after bigint,
    tbl_units_before bigint,
    tbl_units_after bigint,
    col_skip_before bigint,
    col_skip_after bigint,
    col_units_before bigint,
    col_units_after bigint
);
INSERT INTO _skip_metrics VALUES (0, 0, 0, 0, 0, 0, 0, 0);

UPDATE _skip_metrics SET
    tbl_skip_before = (SELECT skip_bytes FROM sift.status('hybrid_skip_tbl')),
    col_skip_before = (SELECT skip_bytes FROM sift.status('idx_hybrid_skip_col'));

SELECT sift.stats_reset();
SELECT count(*) FROM hybrid_skip_tbl WHERE t1 = 'tok_999999';
UPDATE _skip_metrics SET
    tbl_units_before = coalesce((SELECT value FROM sift.stats(local => true) WHERE name = 'units'), 0);

SELECT sift.stats_reset();
SELECT count(*) FROM hybrid_skip_col WHERE t1 = 'tok_999999';
UPDATE _skip_metrics SET
    col_units_before = coalesce((SELECT value FROM sift.stats(local => true) WHERE name = 'units'), 0);

-- Fold a 1-row unrelated int update on granule 0 of hybrid_skip_tbl.
UPDATE hybrid_skip_tbl SET val = val + 1 WHERE id = 10;
SELECT count(*) FROM sift.maintain('hybrid_skip_tbl') WHERE false;

-- Compact localized deletes in granule 0 of idx_hybrid_skip_col.
DELETE FROM hybrid_skip_col WHERE id <= 4000;
SELECT count(*) FROM sift.maintain('idx_hybrid_skip_col') WHERE false;

UPDATE _skip_metrics SET
    tbl_skip_after = (SELECT skip_bytes FROM sift.status('hybrid_skip_tbl')),
    col_skip_after = (SELECT skip_bytes FROM sift.status('idx_hybrid_skip_col'));

SELECT sift.stats_reset();
SELECT count(*) FROM hybrid_skip_tbl WHERE t1 = 'tok_999999';
UPDATE _skip_metrics SET
    tbl_units_after = coalesce((SELECT value FROM sift.stats(local => true) WHERE name = 'units'), 0);

SELECT sift.stats_reset();
SELECT count(*) FROM hybrid_skip_col WHERE t1 = 'tok_999999';
UPDATE _skip_metrics SET
    col_units_after = coalesce((SELECT value FROM sift.stats(local => true) WHERE name = 'units'), 0);

SELECT
    tbl_skip_before > 0 AS tbl_had_skip,
    tbl_skip_after = tbl_skip_before AS tbl_skip_unchanged,
    tbl_units_before = 0 AND tbl_units_after = 0 AS tbl_units_zero,
    col_skip_before > 0 AS col_had_skip,
    col_skip_after > 0 AND col_skip_after >= col_skip_before / 2 AS col_skip_kept,
    col_units_before = 0 AND col_units_after = 0 AS col_units_zero
FROM _skip_metrics;

-- Bidirectional EXCEPT ALL parity check on both tables.
DO $$
DECLARE
    diff_tbl bigint;
    diff_col bigint;
BEGIN
    CREATE TEMP TABLE _tref ON COMMIT DROP AS SELECT * FROM hybrid_skip_tbl;
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _ton ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM hybrid_skip_tbl GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _toff ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM _tref GROUP BY 1;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_tbl FROM (
        (TABLE _ton EXCEPT ALL TABLE _toff) UNION ALL (TABLE _toff EXCEPT ALL TABLE _ton)
    ) d;

    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _con ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM hybrid_skip_col GROUP BY 1;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _coff ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM hybrid_skip_col GROUP BY 1;
    RESET sift.enable_col_scan;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_col FROM (
        (TABLE _con EXCEPT ALL TABLE _coff) UNION ALL (TABLE _coff EXCEPT ALL TABLE _con)
    ) d;

    IF diff_tbl <> 0 OR diff_col <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: diff_tbl=%, diff_col=%', diff_tbl, diff_col;
    END IF;
END $$;

SELECT count(*) = 0 AS tbl_check_clean FROM sift.check('hybrid_skip_tbl', true);
SELECT count(*) = 0 AS col_check_clean FROM sift.check('idx_hybrid_skip_col', true);

DROP TABLE hybrid_skip_tbl, hybrid_skip_col CASCADE;
DROP EXTENSION pg_sift;
