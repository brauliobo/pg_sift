CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_dv_miss_rescan (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    val int NOT NULL
) WITH (autovacuum_enabled = off);

-- 4 granules (32,768 rows at 8,192 rows/granule), with a unique min (-999) in granule 0.
INSERT INTO facts_dv_miss_rescan
SELECT i, 1 + (i % 5), CASE WHEN i = 100 THEN -999 ELSE (i % 100) + 1 END
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_dv_miss_rescan;

CREATE INDEX facts_dv_miss_col ON facts_dv_miss_rescan
    USING sift_col (id, entity_id, val)
    WITH (key_order = 'id');

CREATE INDEX preagg_dv_miss_gran ON facts_dv_miss_rescan
    USING sift_preagg (entity_id)
    WITH (granularity = 'granule', measures = 'sum(val), min(val), max(val)', refresh = 'manual');

-- Touch ONLY granule 0: delete the unique min row (id = 100) and update 1 row (id = 101).
DELETE FROM facts_dv_miss_rescan WHERE id = 100;
UPDATE facts_dv_miss_rescan SET val = 55 WHERE id = 101;
VACUUM (FREEZE) facts_dv_miss_rescan;

SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('preagg_dv_miss_gran');

DO $$
DECLARE
    rescanned bigint;
    diff_cnt bigint;
    chk_cnt bigint;
BEGIN
    SELECT coalesce(value, 0) INTO rescanned
    FROM sift.stats(local => true)
    WHERE name = 'base_rows_rescanned';

    SELECT count(*) INTO chk_cnt FROM sift.check('preagg_dv_miss_gran');
    IF chk_cnt <> 0 THEN
        RAISE EXCEPTION 'sift.check() reported % issues', chk_cnt;
    END IF;

    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv, min(val) AS mn, max(val) AS mx
        FROM facts_dv_miss_rescan GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv, min(val) AS mn, max(val) AS mx
        FROM facts_dv_miss_rescan GROUP BY 1;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off)
        UNION ALL
        (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;

    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;

    IF rescanned > 8192 THEN
        RAISE EXCEPTION 'dv_miss in granule 0 rescanned entire 4-granule part: base_rows_rescanned=% (expected <= 8192)', rescanned;
    END IF;
END $$;

DROP TABLE facts_dv_miss_rescan CASCADE;
DROP EXTENSION pg_sift;
