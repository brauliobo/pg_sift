-- A no-op sift.maintain() on an already-vacuumed sift_table does not re-scan secondary indexes or emit pg_class WAL.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE mnc (
    id int PRIMARY KEY,
    g int NOT NULL,
    val int NOT NULL,
    tags text[] NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

CREATE INDEX mnc_g ON mnc (g, id);
CREATE INDEX mnc_gin ON mnc USING gin (tags);

INSERT INTO mnc
SELECT i, (i % 50) + 1, i % 100,
       ARRAY['k' || (i % 200), 'm' || (i % 500)]
FROM generate_series(1, 50000) i;

VACUUM (FREEZE) mnc;

DELETE FROM mnc WHERE id <= 15000;
VACUUM mnc;
-- Settle tail relocation for the part written by the first VACUUM (07682a2a72 skips current-pass parts).
VACUUM mnc;

SELECT pg_stat_force_next_flush();
SELECT pg_stat_get_blocks_fetched('mnc_pkey'::regclass) AS pkey_f0,
       pg_stat_get_blocks_fetched('mnc_g'::regclass)    AS g_f0,
       pg_stat_get_blocks_fetched('mnc_gin'::regclass)  AS gin_f0,
       pg_current_wal_lsn() AS lsn0 \gset

SELECT busy, status FROM sift.maintain('mnc');

SELECT pg_stat_force_next_flush();
SELECT pg_stat_get_blocks_fetched('mnc_pkey'::regclass) AS pkey_f1,
       pg_stat_get_blocks_fetched('mnc_g'::regclass)    AS g_f1,
       pg_stat_get_blocks_fetched('mnc_gin'::regclass)  AS gin_f1,
       pg_current_wal_lsn() AS lsn1 \gset

SELECT busy, status FROM sift.maintain('mnc');

SELECT pg_stat_force_next_flush();
SELECT pg_stat_get_blocks_fetched('mnc_pkey'::regclass) AS pkey_f2,
       pg_stat_get_blocks_fetched('mnc_g'::regclass)    AS g_f2,
       pg_stat_get_blocks_fetched('mnc_gin'::regclass)  AS gin_f2,
       pg_current_wal_lsn() AS lsn2 \gset

SELECT (pg_wal_lsn_diff(:'lsn1', :'lsn0') < 1024) AS m1_wal_small,
       (pg_wal_lsn_diff(:'lsn2', :'lsn1') < 1024) AS m2_wal_small,
       ((:pkey_f1 - :pkey_f0) + (:g_f1 - :g_f0) + (:gin_f1 - :gin_f0) = 0) AS m1_idx_zero,
       ((:pkey_f2 - :pkey_f1) + (:g_f2 - :g_f1) + (:gin_f2 - :gin_f1) = 0) AS m2_idx_zero;

CREATE TEMP TABLE mnc_ref AS SELECT * FROM mnc;
SET sift.enable_agg = on;
CREATE TEMP TABLE mnc_on AS SELECT g, count(*) AS cnt, sum(val) AS sv FROM mnc GROUP BY 1;
SET sift.enable_agg = off;
CREATE TEMP TABLE mnc_off AS SELECT g, count(*) AS cnt, sum(val) AS sv FROM mnc_ref GROUP BY 1;
RESET sift.enable_agg;

SELECT count(*) AS diff_cnt FROM (
    (TABLE mnc_on EXCEPT ALL TABLE mnc_off)
    UNION ALL
    (TABLE mnc_off EXCEPT ALL TABLE mnc_on)
) d;

SELECT index, segment, problem, detail FROM sift.check('mnc');

DROP TABLE mnc CASCADE;
DROP EXTENSION pg_sift CASCADE;
