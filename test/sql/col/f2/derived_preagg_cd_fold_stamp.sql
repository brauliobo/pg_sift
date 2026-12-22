\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_cd_fold (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    val int NOT NULL
) USING sift_table;

INSERT INTO facts_cd_fold
SELECT i, i % 8, (i % 100) + 1
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_cd_fold;

CREATE INDEX preagg_cd_fold ON facts_cd_fold USING sift_preagg (entity_id)
    WITH (granularity = 'part', measures = 'sum(val)', refresh = 'manual');

CREATE FUNCTION pg_temp.assert_parity(tag text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv
        FROM facts_cd_fold GROUP BY 1;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, count(*) AS cnt, sum(val) AS sv
        FROM facts_cd_fold GROUP BY 1;
    RESET sift.enable_agg;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off)
        UNION ALL
        (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '[%] parity mismatch: % differing rows', tag, diff_cnt;
    END IF;
END $$;

-- Update 1 interior row in granule 0 only.
UPDATE facts_cd_fold SET val = 60 WHERE id = 49;
SELECT pg_temp.assert_parity('before_maintain_1');

-- Maintain #1: incremental col_delta fold decodes only granule 0 (<= 8,192 rows).
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('preagg_cd_fold');
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) <= 8192 AS first_fold_one_granule;
SELECT pg_temp.assert_parity('after_maintain_1');

-- Update another interior row in granule 0 only.
UPDATE facts_cd_fold SET val = 61 WHERE id = 50;
SELECT pg_temp.assert_parity('before_maintain_2');

-- Maintain #2: incremental col_delta fold decodes only granule 0 (<= 8,192 rows).
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('preagg_cd_fold');

SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) <= 8192 AS folded_one_granule;

-- Live overlay before VACUUM must not double-apply the folded patch.
SELECT pg_temp.assert_parity('after_maintain_1_before_vacuum');

-- Second maintain with no new changes must be a no-op.
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('preagg_cd_fold');
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) = 0 AS second_maintain_noop;
SELECT pg_temp.assert_parity('after_noop_maintain');

-- VACUUM (FREEZE) folds col_delta into base part; rebase must decode zero rows.
VACUUM (FREEZE) facts_cd_fold;
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('preagg_cd_fold');
SELECT coalesce((SELECT value FROM sift.stats(local => true)
                 WHERE name = 'base_rows_rescanned'), 0) = 0 AS vacuum_rebase_zero_decode;
SELECT pg_temp.assert_parity('after_vacuum_maintain');

SELECT count(*) AS check_problems FROM sift.check('preagg_cd_fold');

DROP TABLE facts_cd_fold CASCADE;
DROP EXTENSION pg_sift;
