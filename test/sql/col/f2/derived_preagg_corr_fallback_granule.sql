-- Updating one row in a single granule when correction application falls back
-- (e.g. raising a unique minimum) must only rescan that dirty granule, not
-- clean sibling granules from the same prior batch record.
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_corr_fb (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts_corr_fb
SELECT i, 1 + (i % 5), CASE WHEN i = 100 THEN -999 ELSE (i % 100) + 1 END
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_corr_fb;

CREATE INDEX idx_facts_corr_fb_preagg ON facts_corr_fb
    USING sift_preagg (k1)
    WITH (granularity = 'granule', measures = 'sum(val), min(val), max(val)', refresh = 'manual');

-- Raise the unique minimum (-999 -> 55) on one row in granule 0 only.
UPDATE facts_corr_fb SET val = 55 WHERE id = 100;
VACUUM (FREEZE) facts_corr_fb;

SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('idx_facts_corr_fb_preagg');

DO $$
DECLARE
    rescanned bigint;
    diff_cnt bigint;
BEGIN
    SELECT coalesce(value, 0) INTO rescanned
    FROM sift.stats(local => true)
    WHERE name = 'base_rows_rescanned';

    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _corr_fb_on ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv, min(val) AS mn, max(val) AS mx
        FROM facts_corr_fb GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _corr_fb_off ON COMMIT DROP AS
        SELECT k1, count(*) AS cnt, sum(val) AS sv, min(val) AS mn, max(val) AS mx
        FROM facts_corr_fb GROUP BY 1;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _corr_fb_on EXCEPT ALL TABLE _corr_fb_off)
        UNION ALL
        (TABLE _corr_fb_off EXCEPT ALL TABLE _corr_fb_on)
    ) d;
    DROP TABLE _corr_fb_on, _corr_fb_off;

    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;
    IF rescanned > 8192 THEN
        RAISE EXCEPTION 'dirty granule fallback rescanned clean granules: base_rows_rescanned=% (expected <= 8192)', rescanned;
    END IF;
    RAISE NOTICE 'ok: base_rows_rescanned <= 8192';
END $$;

DROP TABLE facts_corr_fb CASCADE;
DROP EXTENSION pg_sift;
