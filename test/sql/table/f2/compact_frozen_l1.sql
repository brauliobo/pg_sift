-- Small-batch INSERT + sift.maintain() / VACUUM on sift_table must merge
-- frozen L1 parts into L2 so l1_parts drains, size_bytes stays bounded
-- relative to data_bytes, and maint_due clears.
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts_l1_strand CASCADE;
CREATE TABLE facts_l1_strand (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);
SELECT sift.table_set_option('facts_l1_strand', 'time_slice', '1 day') IS NOT NULL;

INSERT INTO facts_l1_strand SELECT  0*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 0*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  1*500 + i, (i % 50) + 1, timestamptz '2025-01-02 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 1*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  2*500 + i, (i % 50) + 1, timestamptz '2025-01-03 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 2*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  3*500 + i, (i % 50) + 1, timestamptz '2025-01-04 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 3*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  4*500 + i, (i % 50) + 1, timestamptz '2025-01-05 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 4*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  5*500 + i, (i % 50) + 1, timestamptz '2025-01-06 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 5*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  6*500 + i, (i % 50) + 1, timestamptz '2025-01-07 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 6*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  7*500 + i, (i % 50) + 1, timestamptz '2025-01-08 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 7*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  8*500 + i, (i % 50) + 1, timestamptz '2025-01-09 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 8*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT  9*500 + i, (i % 50) + 1, timestamptz '2025-01-10 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 9*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT 10*500 + i, (i % 50) + 1, timestamptz '2025-01-11 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((10*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');
INSERT INTO facts_l1_strand SELECT 11*500 + i, (i % 50) + 1, timestamptz '2025-01-12 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((11*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand');

SELECT busy, status FROM sift.maintain('facts_l1_strand');
VACUUM (FREEZE) facts_l1_strand;

-- Across 12 distinct days, daily epoch partitioning keeps per-day L2 parts.
SELECT l1_parts <= 3 AS l1_ok,
       l2_parts >= 11 AS l2_ok,
       maint_due IS NULL AS due_clear
  FROM sift.status('facts_l1_strand');

CREATE TEMP TABLE _ref AS SELECT * FROM facts_l1_strand;
SELECT count(*) AS diff_cnt FROM (
    (SELECT entity_id, count(*), sum(val) FROM facts_l1_strand GROUP BY 1
     EXCEPT ALL
     SELECT entity_id, count(*), sum(val) FROM _ref GROUP BY 1)
    UNION ALL
    (SELECT entity_id, count(*), sum(val) FROM _ref GROUP BY 1
     EXCEPT ALL
     SELECT entity_id, count(*), sum(val) FROM facts_l1_strand GROUP BY 1)
) d;

DROP TABLE facts_l1_strand CASCADE;

-- Within a single day, frozen L1 merges collapse small parts and stay within 3*data_bytes.
CREATE TABLE facts_l1_strand_day (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts_l1_strand_day SELECT  0*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 0*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 0*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  1*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 1*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 1*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  2*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 2*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 2*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  3*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 3*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 3*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  4*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 4*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 4*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  5*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 5*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 5*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  6*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 6*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 6*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  7*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 7*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 7*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  8*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 8*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 8*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT  9*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (( 9*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5(( 9*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT 10*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + ((10*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5((10*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
INSERT INTO facts_l1_strand_day SELECT 11*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + ((11*60 + (i % 60)) || ' minutes')::interval, i, repeat(md5((11*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_l1_strand_day');

SELECT busy, status FROM sift.maintain('facts_l1_strand_day');
VACUUM (FREEZE) facts_l1_strand_day;

SELECT l1_parts <= 3 AS l1_ok,
       l2_parts >= 1 AS l2_ok,
       size_bytes <= 3 * data_bytes AS size_ok,
       maint_due IS NULL AS due_clear
  FROM sift.status('facts_l1_strand_day');

DROP TABLE facts_l1_strand_day CASCADE;
