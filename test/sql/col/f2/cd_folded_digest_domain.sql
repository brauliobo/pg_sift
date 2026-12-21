\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    val int NOT NULL,
    other_col int NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts
SELECT i, 1 + (i % 5), (i % 100) + 1, i
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX pa_part ON facts
    USING sift_preagg (entity_id)
    WITH (granularity = 'part', measures = 'sum(val), min(val)', refresh = 'manual');

CREATE INDEX pa_gran ON facts
    USING sift_preagg (entity_id)
    WITH (granularity = 'granule', measures = 'sum(val), min(val)', refresh = 'manual');

-- 1) Update one relevant row and maintain both preaggs so both carry SIFT_DERIVED_BATCH_CD.
UPDATE facts SET val = 999 WHERE id = 10;
SELECT busy, status FROM sift.maintain('pa_part');
SELECT busy, status FROM sift.maintain('pa_gran');

-- 2) Update only an unrelated column (same granule and another granule) and compact.
UPDATE facts SET other_col = -1 WHERE id = 20;
UPDATE facts SET other_col = -2 WHERE id = 20000;
VACUUM (FREEZE) facts;

-- 3) Zero referenced columns changed: both preaggs must rescan 0 rows.
SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('pa_part');
SELECT coalesce(value, 0) AS part_base_rows_rescanned
FROM sift.stats(local => true)
WHERE name = 'base_rows_rescanned';

SELECT sift.stats_reset();
SELECT busy, status FROM sift.maintain('pa_gran');
SELECT coalesce(value, 0) AS gran_base_rows_rescanned
FROM sift.stats(local => true)
WHERE name = 'base_rows_rescanned';

-- Parity check against native scan.
WITH accel AS (
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv, min(val) AS mn
    FROM facts GROUP BY 1
)
SELECT count(*) AS accel_groups, sum(cnt) AS accel_rows, sum(sv) AS accel_sum, min(mn) AS accel_min
FROM accel;

SET sift.enable_agg = off;
WITH native AS (
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv, min(val) AS mn
    FROM facts GROUP BY 1
)
SELECT count(*) AS native_groups, sum(cnt) AS native_rows, sum(sv) AS native_sum, min(mn) AS native_min
FROM native;
RESET sift.enable_agg;

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
