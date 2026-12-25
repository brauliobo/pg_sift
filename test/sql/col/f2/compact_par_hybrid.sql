\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_par0 (
    k1 int NOT NULL,
    k2 int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    tag text NOT NULL,
    t2 text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO facts_par0
SELECT i,
       (i % 50) + 1,
       timestamptz '2025-01-01 00:00:00+00' + (i || ' seconds')::interval,
       i % 1000,
       repeat(md5((i % 200)::text || 'a'), 6),
       repeat(md5(i::text || 'b'), 4)
FROM generate_series(1, 80000) i; -- 80k rows fill multiple hybrid parts to exercise parallel compaction

CREATE TABLE facts_par2 (LIKE facts_par0) WITH (autovacuum_enabled = off);
INSERT INTO facts_par2 SELECT * FROM facts_par0;

SET max_parallel_maintenance_workers = 0;
CREATE INDEX idx_par0 ON facts_par0 USING sift_col (k1, k2, ts, val, tag, t2) WITH (key_order = 'k1');
CREATE INDEX idx_par2 ON facts_par2 USING sift_col (k1, k2, ts, val, tag, t2) WITH (key_order = 'k1');
VACUUM (FREEZE) facts_par0;
VACUUM (FREEZE) facts_par2;

-- Delete 12% of rows, localized to the first ~2 of 10 granules (8 granules clean).
DELETE FROM facts_par0 WHERE k1 <= 9600;
DELETE FROM facts_par2 WHERE k1 <= 9600;

CREATE TEMP TABLE _par_metrics (
    wal0 bigint,
    wal2 bigint,
    gdelta0 bigint,
    gdelta2 bigint
);

SELECT max(gen) AS gen_before0 FROM sift.col_segments('idx_par0') \gset
SELECT max(gen) AS gen_before2 FROM sift.col_segments('idx_par2') \gset

-- Checkpoint before each VACUUM so both sides start from identical FPI state
-- and a background checkpoint cannot fire between PARALLEL 0 and PARALLEL 2.
CHECKPOINT;
SET max_parallel_maintenance_workers = 0;
SELECT pg_current_wal_lsn() AS lsn0_a \gset
VACUUM (PARALLEL 0) facts_par0;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn0_a') AS wal_par0 \gset

CHECKPOINT;
SET max_parallel_maintenance_workers = 2;
SELECT pg_current_wal_lsn() AS lsn2_a \gset
VACUUM (PARALLEL 2) facts_par2;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn2_a') AS wal_par2 \gset

SELECT max(gen) AS gen_after0 FROM sift.col_segments('idx_par0') \gset
SELECT max(gen) AS gen_after2 FROM sift.col_segments('idx_par2') \gset

INSERT INTO _par_metrics VALUES (
    :wal_par0,
    :wal_par2,
    :gen_after0 - :gen_before0,
    :gen_after2 - :gen_before2
);

DO $$
DECLARE
    diff0 bigint;
    diff2 bigint;
    wal0 bigint;
    wal2 bigint;
    gdelta0 bigint;
    gdelta2 bigint;
BEGIN
    SELECT m.wal0, m.wal2, m.gdelta0, m.gdelta2
      INTO wal0, wal2, gdelta0, gdelta2
      FROM _par_metrics m;

    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL sift.enable_agg = on;
    CREATE TEMP TABLE _p0_on ON COMMIT DROP AS
        SELECT k2, count(*) AS cnt, sum(val) AS sv FROM facts_par0 GROUP BY 1;
    CREATE TEMP TABLE _p2_on ON COMMIT DROP AS
        SELECT k2, count(*) AS cnt, sum(val) AS sv FROM facts_par2 GROUP BY 1;

    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _p0_off ON COMMIT DROP AS
        SELECT k2, count(*) AS cnt, sum(val) AS sv FROM facts_par0 GROUP BY 1;
    CREATE TEMP TABLE _p2_off ON COMMIT DROP AS
        SELECT k2, count(*) AS cnt, sum(val) AS sv FROM facts_par2 GROUP BY 1;
    RESET sift.enable_col_scan;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff0 FROM (
        (TABLE _p0_on EXCEPT ALL TABLE _p0_off)
        UNION ALL
        (TABLE _p0_off EXCEPT ALL TABLE _p0_on)
    ) d;
    SELECT count(*) INTO diff2 FROM (
        (TABLE _p2_on EXCEPT ALL TABLE _p2_off)
        UNION ALL
        (TABLE _p2_off EXCEPT ALL TABLE _p2_on)
    ) d;

    IF diff0 <> 0 OR diff2 <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: diff0=%, diff2=%', diff0, diff2;
    END IF;

    IF wal2 > (wal0 * 115) / 100 OR gdelta2 > gdelta0 + 1 THEN
        RAISE EXCEPTION 'parallel compaction bypassed hybrid zero-decode and double-wrote parts: wal_par0=%, wal_par2=% (ratio=%x), gen_delta_par0=%, gen_delta_par2=%',
            wal0, wal2, round(wal2::numeric / greatest(wal0, 1), 2), gdelta0, gdelta2;
    END IF;
END $$;

SELECT 'ok';
DROP TABLE facts_par0, facts_par2 CASCADE;
DROP EXTENSION pg_sift;
