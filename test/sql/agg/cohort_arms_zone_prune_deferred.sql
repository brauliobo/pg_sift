-- Fused multi-arm UNION ALL cohort scans (sift_col and sift_table):
-- 1. Union (OR) zone pruning across per-arm gates prunes middle granules between disjoint periods.
-- 2. Gate-first staged materialization skips deferred payload leaves for non-matching granules/rows.
-- 3. Soundness: if any arm is ungated, no granule is pruned by other arms' gates.

SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE f_cohort_zp (
    id     bigint PRIMARY KEY,
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    v1     text NOT NULL
);

INSERT INTO f_cohort_zp (id, ent_id, dt, c1, v1)
SELECT g,
       CASE WHEN g <= 100000 THEN 5 ELSE (g % 50) + 10 END,
       DATE '2025-01-01' + ((g - 1) % 365),
       g % 10,
       repeat('w', 180) || '_' || (g % 50000)::text
FROM generate_series(1, 110000) g; -- spans multiple granules so zone-pruning skips most granules

CREATE INDEX f_cohort_zp_col ON f_cohort_zp USING sift_col (ent_id, dt, c1, v1)
    WITH (key_order = 'ent_id, dt');
VACUUM ANALYZE f_cohort_zp;

-- 1. Parity + zone pruning on sift_col fused 2-period UNION ALL vs OR control.
CREATE TEMP TABLE f_cohort_zp_sift AS
SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
FROM f_cohort_zp
WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
GROUP BY c1
UNION ALL
SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
FROM f_cohort_zp
WHERE ent_id = 5 AND dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
GROUP BY c1;

BEGIN;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
CREATE TEMP TABLE f_cohort_zp_pg AS
SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
FROM f_cohort_zp
WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
GROUP BY c1
UNION ALL
SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
FROM f_cohort_zp
WHERE ent_id = 5 AND dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
GROUP BY c1;
COMMIT;

SELECT
    (SELECT count(*) FROM (SELECT * FROM f_cohort_zp_sift EXCEPT ALL SELECT * FROM f_cohort_zp_pg) a) +
    (SELECT count(*) FROM (SELECT * FROM f_cohort_zp_pg   EXCEPT ALL SELECT * FROM f_cohort_zp_sift) b) AS parity_diffs,
    (SELECT sum(cnt) FROM f_cohort_zp_sift) AS matched_rows;

DROP TABLE f_cohort_zp_sift, f_cohort_zp_pg;

DO $$
DECLARE
    j_or   jsonb;
    j_ua   jsonb;
    p_or   jsonb;
    p_arm0 jsonb;
    or_scanned int;
    or_pruned  int;
    ua_scanned int;
    ua_pruned  int;
    ua_sharing int;
BEGIN
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, VERBOSE, FORMAT JSON)
        SELECT c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_zp
        WHERE ent_id = 5
          AND (
            dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
            OR dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
          )
        GROUP BY c1
    $q$ INTO j_or;

    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, VERBOSE, FORMAT JSON)
        SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_zp
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
        GROUP BY c1
        UNION ALL
        SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_zp
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
        GROUP BY c1
    $q$ INTO j_ua;

    p_or   := j_or->0->'Plan';
    p_arm0 := j_ua->0->'Plan'->'Plans'->0;

    or_scanned := (p_or->'Sift'->'Granules'->>'Scanned')::int;
    or_pruned  := (p_or->'Sift'->'Granules'->>'Pruned By Zone Map')::int;
    ua_scanned := (p_arm0->'Sift'->'Granules'->>'Scanned')::int;
    ua_pruned  := (p_arm0->'Sift'->'Granules'->>'Pruned By Zone Map')::int;
    ua_sharing := (p_arm0->>'Aggregates Sharing Scan')::int;

    IF ua_sharing <> 2 THEN
        RAISE EXCEPTION 'expected 2 aggregates sharing scan, got %', ua_sharing;
    END IF;
    IF ua_scanned > or_scanned OR ua_pruned < or_pruned THEN
        RAISE EXCEPTION 'fused UNION ALL did not match OR zone pruning: ua=(%, %) vs or=(%, %)',
            ua_scanned, ua_pruned, or_scanned, or_pruned;
    END IF;
    RAISE NOTICE 'sift_col union zone pruning ok';
END $$;

-- 2. Soundness: when one arm has no per-arm gate, all granules for ent_id = 5 must be scanned.
SELECT arm, sum(cnt) AS total
FROM (
    SELECT 1 AS arm, c1, count(*) AS cnt
    FROM f_cohort_zp
    WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
    GROUP BY c1
    UNION ALL
    SELECT 2 AS arm, c1, count(*) AS cnt
    FROM f_cohort_zp
    WHERE ent_id = 5
    GROUP BY c1
) x
GROUP BY arm
ORDER BY arm;

-- 3. Gate-first deferred payload skipping: unsorted dt inside granules where gates match 0 rows
--    must skip decoding wide payload column v1.
CREATE TABLE f_cohort_def (
    id     int PRIMARY KEY,
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    v1     text NOT NULL
);

INSERT INTO f_cohort_def (id, ent_id, dt, c1, v1)
SELECT g,
       5,
       CASE WHEN g % 100 = 0 THEN DATE '2025-12-31' ELSE DATE '2025-01-01' END,
       g % 10,
       repeat('p', 200) || '_' || g::text
FROM generate_series(1, 30000) g;

CREATE INDEX f_cohort_def_col ON f_cohort_def USING sift_col (ent_id, dt, c1, v1)
    WITH (key_order = 'ent_id');
VACUUM ANALYZE f_cohort_def;

DO $$
DECLARE
    j_ua      jsonb;
    p_arm0    jsonb;
    decoded   bigint;
BEGIN
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, VERBOSE, FORMAT JSON)
        SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_def
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-06-01' AND DATE '2025-06-05'
        GROUP BY c1
        UNION ALL
        SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_def
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-07-01' AND DATE '2025-07-05'
        GROUP BY c1
    $q$ INTO j_ua;

    p_arm0  := j_ua->0->'Plan'->'Plans'->0;
    decoded := (p_arm0->'Sift'->'Decode Bytes'->>'Decoded Bytes')::bigint;
    IF decoded IS NULL OR decoded > 1000000 THEN
        RAISE EXCEPTION 'expected deferred gate-first to skip 6MB v1 payload, got decoded_bytes=%', decoded;
    END IF;
    RAISE NOTICE 'sift_col deferred gate-first ok';
END $$;

-- 4. sift_table fused 2-period UNION ALL: parity + union zone pruning.
CREATE TABLE f_cohort_tbl (
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    v1     text NOT NULL
) USING sift_table;

INSERT INTO f_cohort_tbl (ent_id, dt, c1, v1)
SELECT ent_id, dt, c1, v1
FROM (
    SELECT CASE WHEN g <= 60000 THEN 5 ELSE (g % 20) + 10 END AS ent_id,
           DATE '2025-01-01' + ((g - 1) % 365) AS dt,
           g % 10 AS c1,
           repeat('t', 120) || '_' || (g % 10000)::text AS v1
    FROM generate_series(1, 70000) g -- spans multiple granules for multi-arm zone-pruning coverage
) s
ORDER BY ent_id, dt;
VACUUM ANALYZE f_cohort_tbl;

SELECT arm, sum(cnt) AS total
FROM (
    SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
    FROM f_cohort_tbl
    WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
    GROUP BY c1
    UNION ALL
    SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
    FROM f_cohort_tbl
    WHERE ent_id = 5 AND dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
    GROUP BY c1
) x
GROUP BY arm
ORDER BY arm;

DO $$
DECLARE
    j_ua      jsonb;
    p_arm0    jsonb;
    ua_pruned int;
BEGIN
    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, VERBOSE, FORMAT JSON)
        SELECT 1 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_tbl
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-03'
        GROUP BY c1
        UNION ALL
        SELECT 2 AS arm, c1, count(*) AS cnt, max(v1) AS mv1
        FROM f_cohort_tbl
        WHERE ent_id = 5 AND dt BETWEEN DATE '2025-12-28' AND DATE '2025-12-30'
        GROUP BY c1
    $q$ INTO j_ua;

    p_arm0    := j_ua->0->'Plan'->'Plans'->0;
    ua_pruned := (p_arm0->'Sift'->'Granules'->>'Pruned By Zone Map')::int;
    IF ua_pruned IS NULL OR ua_pruned <= 0 THEN
        RAISE EXCEPTION 'expected sift_table union zone pruning > 0, got %', ua_pruned;
    END IF;
    RAISE NOTICE 'sift_table union zone pruning ok';
END $$;

-- 5. Small granule (<= SIFT_VEC_LEN) deferred sparse-decode soundness:
--    arm 0 with a selective gate must not sparsely decode a shared leaf and zero out later arms,
--    and dual-FILTER queries sharing a leaf with different casts must decode all surviving rows.
CREATE TABLE f_cohort_small_tbl (
    id  int NOT NULL,
    grp int,
    qty int NOT NULL
) USING sift_table;
INSERT INTO f_cohort_small_tbl
SELECT g, CASE WHEN g % 16 = 0 THEN NULL ELSE g % 7 END, g
FROM generate_series(1, 400) g;
VACUUM ANALYZE f_cohort_small_tbl;

CREATE TABLE f_cohort_small_col (
    id  int PRIMARY KEY,
    grp int,
    qty int NOT NULL
);
INSERT INTO f_cohort_small_col SELECT * FROM f_cohort_small_tbl;
CREATE INDEX f_cohort_small_col_idx ON f_cohort_small_col USING sift_col (id, grp, qty);
VACUUM ANALYZE f_cohort_small_col;

BEGIN;
SET LOCAL seq_page_cost = 1000;
SET LOCAL random_page_cost = 1000;
SELECT 'null' AS op, count(*) AS n, sum(qty) AS q FROM f_cohort_small_tbl WHERE grp IS NULL
UNION ALL
SELECT 'notnull', count(*), sum(qty) FROM f_cohort_small_tbl WHERE grp IS NOT NULL
UNION ALL
SELECT 'all', count(*), sum(qty) FROM f_cohort_small_tbl
ORDER BY 1;

SELECT 'null' AS op, count(*) AS n, sum(qty) AS q FROM f_cohort_small_col WHERE grp IS NULL
UNION ALL
SELECT 'notnull', count(*), sum(qty) FROM f_cohort_small_col WHERE grp IS NOT NULL
UNION ALL
SELECT 'all', count(*), sum(qty) FROM f_cohort_small_col
ORDER BY 1;

SELECT
    sum(qty::bigint) FILTER (WHERE grp IS NULL) AS s_null,
    sum(qty::double precision) FILTER (WHERE grp IS NOT NULL) AS s_notnull
FROM f_cohort_small_tbl;
COMMIT;

DROP TABLE f_cohort_small_col;
DROP TABLE f_cohort_small_tbl;
DROP TABLE f_cohort_tbl;
DROP TABLE f_cohort_def;
DROP TABLE f_cohort_zp;
