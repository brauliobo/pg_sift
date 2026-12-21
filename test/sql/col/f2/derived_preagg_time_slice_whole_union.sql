-- Hybrid compaction under time_slice must preserve WHOLE_UNION / WHOLE_PARTS
-- when all inputs stay within a single output epoch and conserve live rows.
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE t_ts_wu (
    id int PRIMARY KEY,
    grp_id int NOT NULL,
    ts date NOT NULL,
    val int NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO t_ts_wu
SELECT (m * 16384) + i,
       1 + (i % 50),
       DATE '2025-01-01' + (m * interval '1 month')::interval + ((i % 25) * interval '1 day'),
       (i % 100) + 1
FROM generate_series(0, 10) m,
     generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) t_ts_wu;

CREATE INDEX t_ts_wu_col ON t_ts_wu
    USING sift_col (id, grp_id, ts, val)
    WITH (key_order = 'ts, id', time_slice = 'month', preagg = 'off');

CREATE INDEX t_ts_wu_gran ON t_ts_wu
    USING sift_preagg (grp_id, date_trunc('month', ts::timestamp))
    WITH (granularity = 'granule', measures = 'sum(val), min(val)', refresh = 'manual');

CREATE INDEX t_ts_wu_part ON t_ts_wu
    USING sift_preagg (grp_id, date_trunc('month', ts::timestamp))
    WITH (granularity = 'part', measures = 'sum(val), min(val)', refresh = 'manual');

CREATE TEMP TABLE t_ts_wu_before AS SELECT part_gen FROM sift.parts('t_ts_wu_col');

UPDATE t_ts_wu SET val = 888 WHERE id = (10 * 16384) + 11;
VACUUM (FREEZE) t_ts_wu;

SELECT count(*) >= 10 AS cold_parts_kept
FROM t_ts_wu_before b
JOIN sift.parts('t_ts_wu_col') a ON a.part_gen = b.part_gen;

SELECT sift.stats_reset() IS NULL AS reset_gran;
SELECT sift.maintain('t_ts_wu_gran') IS NOT NULL AS maint_gran;
SELECT coalesce(value, 0) AS gran_rescanned
FROM sift.stats(local => true)
WHERE name = 'base_rows_rescanned';

SELECT sift.stats_reset() IS NULL AS reset_part;
SELECT sift.maintain('t_ts_wu_part') IS NOT NULL AS maint_part;
SELECT coalesce(value, 0) AS part_rescanned
FROM sift.stats(local => true)
WHERE name = 'base_rows_rescanned';

DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _wu_on ON COMMIT DROP AS
        SELECT grp_id, date_trunc('month', ts::timestamp) AS m,
               count(*) AS cnt, sum(val) AS sv, min(val) AS mn
        FROM t_ts_wu GROUP BY 1, 2;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _wu_off ON COMMIT DROP AS
        SELECT grp_id, date_trunc('month', ts::timestamp) AS m,
               count(*) AS cnt, sum(val) AS sv, min(val) AS mn
        FROM t_ts_wu GROUP BY 1, 2;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _wu_on EXCEPT ALL TABLE _wu_off)
        UNION ALL
        (TABLE _wu_off EXCEPT ALL TABLE _wu_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

DROP TABLE t_ts_wu;
