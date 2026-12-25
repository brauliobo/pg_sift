-- On sift_col with time_slice, closed past-epoch L1 parts must promote to L2
-- during sift.maintain() and maint_due must use the relation's cut so it clears
-- once maintenance settles.
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts_ts_l1 CASCADE;
CREATE TABLE facts_ts_l1 (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX facts_ts_l1_idx ON facts_ts_l1
    USING sift_col (entity_id, ts, val, t1)
    WITH (key_order = 'entity_id, ts', time_slice = '1 day');

INSERT INTO facts_ts_l1 SELECT  0*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 0*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  1*500 + i, (i % 50) + 1, timestamptz '2025-01-02 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 1*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  2*500 + i, (i % 50) + 1, timestamptz '2025-01-03 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 2*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  3*500 + i, (i % 50) + 1, timestamptz '2025-01-04 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 3*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  4*500 + i, (i % 50) + 1, timestamptz '2025-01-05 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 4*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  5*500 + i, (i % 50) + 1, timestamptz '2025-01-06 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 5*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  6*500 + i, (i % 50) + 1, timestamptz '2025-01-07 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 6*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  7*500 + i, (i % 50) + 1, timestamptz '2025-01-08 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 7*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  8*500 + i, (i % 50) + 1, timestamptz '2025-01-09 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 8*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT  9*500 + i, (i % 50) + 1, timestamptz '2025-01-10 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 9*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT 10*500 + i, (i % 50) + 1, timestamptz '2025-01-11 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((10*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
INSERT INTO facts_ts_l1 SELECT 11*500 + i, (i % 50) + 1, timestamptz '2025-01-12 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((11*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');
SELECT busy, status FROM sift.maintain('facts_ts_l1_idx');

SELECT l0_parts = 0 AS l0_ok,
       l1_parts <= 1 AS l1_ok,
       l2_parts >= 11 AS l2_ok,
       maint_due IS NULL AS due_clear
  FROM sift.status('facts_ts_l1_idx');

SET sift.enable_col_scan = on;
SET sift.enable_agg = on;
CREATE TEMP TABLE _on AS
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM facts_ts_l1 GROUP BY 1;
SET sift.enable_col_scan = off;
SET sift.enable_agg = off;
CREATE TEMP TABLE _off AS
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM facts_ts_l1 GROUP BY 1;
RESET sift.enable_col_scan;
RESET sift.enable_agg;

SELECT count(*) AS diff_cnt FROM (
    (TABLE _on EXCEPT ALL TABLE _off)
    UNION ALL
    (TABLE _off EXCEPT ALL TABLE _on)
) d;

DROP TABLE facts_ts_l1 CASCADE;
