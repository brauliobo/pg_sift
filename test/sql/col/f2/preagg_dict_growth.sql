-- Dictionary growth on granularity = 'part' sift_preagg reuses clean
-- per-granule SEC_PREAGG_ROLLUP partials instead of rescanning the whole part.
\set ON_ERROR_STOP 1
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

-- Case A: sift_table pre-VACUUM col_delta dictionary growth.
CREATE TABLE facts_dg_tbl (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    tag text COLLATE "C" NOT NULL,
    val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts_dg_tbl
SELECT i, 1 + (i % 5), 't_' || (i % 8)::text, (i % 100) + 1
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_dg_tbl;

CREATE INDEX pa_dg_tbl_part ON facts_dg_tbl USING sift_preagg (entity_id, tag)
    WITH (granularity = 'part', measures = 'sum(val), min(val)', refresh = 'manual');

UPDATE facts_dg_tbl SET tag = 't_new_999' WHERE id = 20;

SELECT sift.stats_reset() IS NULL AS reset_ok;
SELECT (sift.maintain('pa_dg_tbl_part')).status;
SELECT name, value FROM sift.stats(local => true)
WHERE name IN ('base_rows_rescanned', 'summary_granules_reused')
ORDER BY name;

-- Case B: sift_col post-VACUUM compaction dictionary growth.
CREATE TABLE facts_dg_col (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    tag text COLLATE "C" NOT NULL,
    val int NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO facts_dg_col
SELECT i, 1 + (i % 5), 't_' || (i % 8)::text, (i % 100) + 1
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_dg_col;

CREATE INDEX facts_dg_col_idx ON facts_dg_col USING sift_col (id, entity_id, tag, val)
    WITH (key_order = 'id', preagg = 'off');
CREATE INDEX pa_dg_col_part ON facts_dg_col USING sift_preagg (entity_id, tag)
    WITH (granularity = 'part', measures = 'sum(val), min(val)', refresh = 'manual');

UPDATE facts_dg_col SET tag = 't_000_aaa' WHERE id = 20;
VACUUM (FREEZE) facts_dg_col;

SELECT sift.stats_reset() IS NULL AS reset_ok;
SELECT (sift.maintain('pa_dg_col_part')).status;
SELECT coalesce((SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned'), 0) AS col_part_rescanned;

-- Parity check on Case A.
DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _dg_on ON COMMIT DROP AS
        SELECT entity_id, tag, count(*) AS cnt, sum(val) AS sv, min(val) AS mn FROM facts_dg_tbl GROUP BY 1, 2;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _dg_off ON COMMIT DROP AS
        SELECT entity_id, tag, count(*) AS cnt, sum(val) AS sv, min(val) AS mn FROM facts_dg_tbl GROUP BY 1, 2;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _dg_on EXCEPT ALL TABLE _dg_off)
        UNION ALL
        (TABLE _dg_off EXCEPT ALL TABLE _dg_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'Case A parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

-- Parity check on Case B.
DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _dg_on ON COMMIT DROP AS
        SELECT entity_id, tag, count(*) AS cnt, sum(val) AS sv, min(val) AS mn FROM facts_dg_col GROUP BY 1, 2;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _dg_off ON COMMIT DROP AS
        SELECT entity_id, tag, count(*) AS cnt, sum(val) AS sv, min(val) AS mn FROM facts_dg_col GROUP BY 1, 2;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _dg_on EXCEPT ALL TABLE _dg_off)
        UNION ALL
        (TABLE _dg_off EXCEPT ALL TABLE _dg_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'Case B parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

DROP TABLE facts_dg_tbl, facts_dg_col CASCADE;
