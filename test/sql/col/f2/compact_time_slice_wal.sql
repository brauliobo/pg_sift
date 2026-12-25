-- Steady small-batch INSERT + sift.maintain() on sift_col with time_slice must
-- compress L0 inline string chunks, emit closed epochs directly to L2 on L0
-- compaction, and avoid multi-hop or eager append-phase tail relocation so
-- maintenance WAL amplification stays bounded while L1 promotes cleanly to L2.
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts_ts_wal CASCADE;
CREATE TABLE facts_ts_wal (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX facts_ts_wal_idx ON facts_ts_wal
    USING sift_col (entity_id, ts, val, t1)
    WITH (key_order = 'entity_id, ts', time_slice = '1 day');

CREATE TEMP TABLE _ts_wal (batch int, wal_maint bigint);

INSERT INTO facts_ts_wal SELECT  0*500 + i, (i % 50) + 1, timestamptz '2025-01-01 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 0*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (1, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  1*500 + i, (i % 50) + 1, timestamptz '2025-01-02 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 1*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (2, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  2*500 + i, (i % 50) + 1, timestamptz '2025-01-03 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 2*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (3, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  3*500 + i, (i % 50) + 1, timestamptz '2025-01-04 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 3*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (4, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  4*500 + i, (i % 50) + 1, timestamptz '2025-01-05 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 4*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (5, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  5*500 + i, (i % 50) + 1, timestamptz '2025-01-06 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 5*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (6, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  6*500 + i, (i % 50) + 1, timestamptz '2025-01-07 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 6*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (7, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  7*500 + i, (i % 50) + 1, timestamptz '2025-01-08 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 7*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (8, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  8*500 + i, (i % 50) + 1, timestamptz '2025-01-09 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 8*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (9, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT  9*500 + i, (i % 50) + 1, timestamptz '2025-01-10 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5(( 9*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (10, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT 10*500 + i, (i % 50) + 1, timestamptz '2025-01-11 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((10*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (11, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

INSERT INTO facts_ts_wal SELECT 11*500 + i, (i % 50) + 1, timestamptz '2025-01-12 00:00:00+00' + (i || ' minutes')::interval, i, repeat(md5((11*500 + i)::text), 4) FROM generate_series(1, 500) i;
SELECT pg_current_wal_lsn() AS l0 \gset
SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null
INSERT INTO _ts_wal VALUES (12, pg_wal_lsn_diff(pg_current_wal_lsn(), :'l0'));

SELECT * FROM sift.maintain('facts_ts_wal_idx') \g /dev/null

SELECT (SELECT sum(wal_maint) FROM _ts_wal)::numeric / greatest(st.data_bytes, 1) <= 4.0 AS wal_ok,
       st.l0_parts = 0 AS l0_ok,
       st.l1_parts <= 1 AS l1_ok,
       st.l2_parts >= 11 AS l2_ok,
       st.maint_due IS NULL AS due_clear
  FROM sift.status('facts_ts_wal_idx') st;

SELECT count(*) AS problems FROM sift.check('facts_ts_wal_idx', true);

SET sift.enable_col_scan = on;
SET sift.enable_agg = on;
CREATE TEMP TABLE _on AS
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM facts_ts_wal GROUP BY 1;
SET sift.enable_col_scan = off;
SET sift.enable_agg = off;
CREATE TEMP TABLE _off AS
    SELECT entity_id, count(*) AS cnt, sum(val) AS sv FROM facts_ts_wal GROUP BY 1;
RESET sift.enable_col_scan;
RESET sift.enable_agg;

SELECT count(*) AS diff_cnt FROM (
    (TABLE _on EXCEPT ALL TABLE _off)
    UNION ALL
    (TABLE _off EXCEPT ALL TABLE _on)
) d;

DROP TABLE facts_ts_wal CASCADE;
