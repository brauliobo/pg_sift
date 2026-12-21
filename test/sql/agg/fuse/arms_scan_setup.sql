-- Fused multi-arm UNION ALL aggregate scan shares the single-arm scan setup:
-- settled-part visibility (zero heap fetches), per-arm OR'd zone pruning,
-- runtime scope router, deferred decoding, and dictionary leaves.

SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE f_arms_dims (
    id     int PRIMARY KEY,
    grp    text NOT NULL
);
INSERT INTO f_arms_dims (id, grp)
SELECT g, CASE WHEN g <= 20 THEN 'G1' ELSE 'G2' END
FROM generate_series(1, 2000) AS g;
VACUUM ANALYZE f_arms_dims;

CREATE TABLE f_arms_items (
    id         int PRIMARY KEY,
    dim_id     int NOT NULL,
    d          date NOT NULL,
    deleted_at timestamp,
    pad        text NOT NULL
);

-- Do not VACUUM f_arms_items so heap VM bits remain clear while parts settle.
INSERT INTO f_arms_items (id, dim_id, d, deleted_at, pad)
SELECT
    g,
    1 + ((g - 1) % 2000),
    date '2025-01-01' + ((g - 1) % 60),
    NULL,
    repeat('x', 80)
FROM generate_series(1, 100000) AS g; -- 100k rows build multiple settled granules for multi-arm OR zone pruning and scope routing

ANALYZE f_arms_items;

CREATE INDEX f_arms_items_col ON f_arms_items
USING sift_col (id, dim_id, d, deleted_at)
WITH (key_order = 'dim_id, d');

-- 1. Exact EXCEPT ALL parity against sift.enable_agg = off.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;

CREATE TEMP TABLE f_arms_on AS
WITH target_dims AS MATERIALIZED (
    SELECT id FROM f_arms_dims WHERE grp = 'G1'
)
SELECT tag, count(*) AS cnt
FROM (
    SELECT 'w1'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-01-01' AND i.d <= date '2025-01-20'
    UNION ALL
    SELECT 'w2'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-02-01' AND i.d <= date '2025-02-20'
) x
GROUP BY 1
ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL enable_seqscan = on;

CREATE TEMP TABLE f_arms_off AS
WITH target_dims AS MATERIALIZED (
    SELECT id FROM f_arms_dims WHERE grp = 'G1'
)
SELECT tag, count(*) AS cnt
FROM (
    SELECT 'w1'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-01-01' AND i.d <= date '2025-01-20'
    UNION ALL
    SELECT 'w2'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-02-01' AND i.d <= date '2025-02-20'
) x
GROUP BY 1
ORDER BY 1;

DO $$
DECLARE
    diff_cnt int;
BEGIN
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM f_arms_on EXCEPT ALL SELECT * FROM f_arms_off)
        UNION ALL
        (SELECT * FROM f_arms_off EXCEPT ALL SELECT * FROM f_arms_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity failed: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'parity ok';
END $$;
COMMIT;

-- 2. Disjoint date windows across arms must never prune a needed granule.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;

WITH target_dims AS MATERIALIZED (
    SELECT id FROM f_arms_dims WHERE grp = 'G1'
)
SELECT tag, count(*) AS cnt
FROM (
    SELECT 'early'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-01-01' AND i.d <= date '2025-01-05'
    UNION ALL
    SELECT 'late'::text AS tag, i.id
    FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
    WHERE i.deleted_at IS NULL AND i.d >= date '2025-02-20' AND i.d <= date '2025-02-28'
) x
GROUP BY 1
ORDER BY 1;
COMMIT;

-- 3. Buffer ratio check: 2-arm fused UNION ALL must stay near 2x of 1-arm.
DO $$
DECLARE
    j1    json;
    j2    json;
    blks1 bigint;
    blks2 bigint;
    q1    text := $q1$
        WITH target_dims AS MATERIALIZED (
            SELECT id FROM f_arms_dims WHERE grp = 'G1'
        )
        SELECT count(*)
        FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
        WHERE i.deleted_at IS NULL AND i.d >= date '2025-01-01' AND i.d <= date '2025-01-20'
    $q1$;
    q2    text := $q2$
        WITH target_dims AS MATERIALIZED (
            SELECT id FROM f_arms_dims WHERE grp = 'G1'
        )
        SELECT tag, count(*)
        FROM (
            SELECT 'w1'::text AS tag, i.id
            FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
            WHERE i.deleted_at IS NULL AND i.d >= date '2025-01-01' AND i.d <= date '2025-01-20'
            UNION ALL
            SELECT 'w2'::text AS tag, i.id
            FROM f_arms_items i JOIN target_dims d ON d.id = i.dim_id
            WHERE i.deleted_at IS NULL AND i.d >= date '2025-02-01' AND i.d <= date '2025-02-20'
        ) x
        GROUP BY 1
    $q2$;
BEGIN
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q1 INTO j1;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q2 INTO j2;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q1 INTO j1;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q2 INTO j2;

    IF position('Sift Two-Level Aggregate' IN j2::text) = 0 THEN
        RAISE EXCEPTION 'expected Sift Two-Level Aggregate in q2, got: %', left(j2::text, 400);
    END IF;

    blks1 := COALESCE((j1->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
           + COALESCE((j1->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
    blks2 := COALESCE((j2->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
           + COALESCE((j2->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

    IF blks2 > blks1 * 3 + 50 THEN
        RAISE EXCEPTION 'fused 2-arm buffer amplification: 1-arm=% blks, 2-arm=% blks', blks1, blks2;
    END IF;
    RAISE NOTICE 'buffer ratio ok';
END $$;

DROP TABLE f_arms_items;
DROP TABLE f_arms_dims;
