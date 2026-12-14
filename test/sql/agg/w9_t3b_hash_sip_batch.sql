-- Wave 9 Track 3B (T3-10, T3-11, T3-15, T3-16):
-- T3-10: Generation-cached dictionary string hashes + single-key direct row-ID cache
-- T3-11: Bounded per-column projected distinct sets for composite SIP pushdown
-- T3-15: Semi-join build deduplication + tail-free reverse chaining
-- T3-16: Shared selection masks + selective column loading in Sift Batch Aggregate
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.find_node(p jsonb, key_name text, val text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    child jsonb;
    found jsonb;
BEGIN
    IF p IS NULL THEN
        RETURN NULL;
    END IF;
    IF p->>key_name = val THEN
        RETURN p;
    END IF;
    IF p ? 'Plans' THEN
        FOR child IN SELECT jsonb_array_elements(p->'Plans') LOOP
            found := pg_temp.find_node(child, key_name, val);
            IF found IS NOT NULL THEN
                RETURN found;
            END IF;
        END LOOP;
    END IF;
    RETURN NULL;
END $$;

-- ============================================================================
-- T3-10: Dict-code hash caching scales hashed bytes with dict cardinality
-- ============================================================================
CREATE TEMP TABLE t_dim_code (
    code  text PRIMARY KEY,
    grp   text NOT NULL
);

INSERT INTO t_dim_code
SELECT 'code_' || repeat('a', 24) || lpad(g::text, 3, '0'),
       'g_' || (g % 4)
FROM generate_series(1, 16) g;
ANALYZE t_dim_code;

CREATE TEMP TABLE t_fact_dict (
    id   int4 NOT NULL,
    code text NOT NULL,
    val  int4 NOT NULL
);

INSERT INTO t_fact_dict
SELECT g,
       'code_' || repeat('a', 24) || lpad(((g % 16) + 1)::text, 3, '0'),
       (g % 10) + 1
FROM generate_series(1, 24000) g;

CREATE INDEX t_fact_dict_col ON t_fact_dict USING sift_col (code, val);
ANALYZE t_fact_dict;

SELECT pg_temp.check_parity($$
    SELECT d.grp, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_dict f
    JOIN t_dim_code d ON d.code = f.code
    GROUP BY d.grp
    ORDER BY d.grp
$$) AS t3_10_dict_parity;

-- Reset counter, run once with sift agg enabled, assert hashed bytes << 24000 * 32 (768KB)
SELECT sift._test_star_dict_hash_bytes(true) >= 0 AS counter_reset;

SET sift.enable_agg = on;
SET enable_seqscan = off;
SELECT count(*) AS groups_cnt FROM (
    SELECT d.grp, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_dict f
    JOIN t_dim_code d ON d.code = f.code
    GROUP BY d.grp
) q;
RESET sift.enable_agg;
RESET enable_seqscan;

SELECT sift._test_star_dict_hash_bytes(false) < 16384 AS hashed_bytes_scale_with_dict;

-- ============================================================================
-- T3-11: Composite-key SIP pushdown projects selective per-column distinct sets
-- ============================================================================
CREATE TEMP TABLE t_fact_comp (
    id  int4 NOT NULL,
    k1  int4 NOT NULL,
    k2  int4 NOT NULL,
    val int4 NOT NULL
);

-- 32768 rows (4+ granules) ordered by k1 so granule zones cleanly separate k1 values
INSERT INTO t_fact_comp
SELECT g,
       (g - 1) / 32 + 1,
       (g % 600) + 1,
       (g % 20) + 1
FROM generate_series(1, 32768) g;

CREATE INDEX t_fact_comp_col ON t_fact_comp USING sift_col (k1, k2, val);
ANALYZE t_fact_comp;

CREATE TEMP TABLE t_dim_comp (
    k1    int4 NOT NULL,
    k2    int4 NOT NULL,
    label text NOT NULL
);

-- 2400 composite pairs (> exact_max=1024 at 2MB work_mem), but k1 has only 4 distinct values!
INSERT INTO t_dim_comp
SELECT a, b, 'c_' || a
FROM (VALUES (2), (4), (6), (8)) AS v(a)
CROSS JOIN generate_series(1, 600) AS b;
ANALYZE t_dim_comp;

SET work_mem = '2MB';

SELECT pg_temp.check_parity($$
    SELECT d.label, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_comp f
    JOIN t_dim_comp d ON d.k1 = f.k1 AND d.k2 = f.k2
    GROUP BY d.label
    ORDER BY d.label
$$) AS t3_11_composite_sip_parity;

WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT d.label, count(*) AS cnt, sum(f.val) AS s
        FROM t_fact_comp f
        JOIN t_dim_comp d ON d.k1 = f.k1 AND d.k2 = f.k2
        GROUP BY d.label
    $$) AS plan
),
agg AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Custom Plan Provider', 'Sift Aggregate') AS n FROM j
)
SELECT n IS NOT NULL AS has_sift_agg,
       (n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint > 0 AS composite_pruned_granules
FROM agg;

RESET work_mem;

-- ============================================================================
-- T3-15: Duplicate-heavy semi-join deduplication + tail-free reverse chaining
-- ============================================================================
CREATE TEMP TABLE t_dim_dups_semi (
    k   int4 NOT NULL,
    seq int4 NOT NULL
);

-- 50 distinct keys x 100 duplicates = 5000 rows
INSERT INTO t_dim_dups_semi
SELECT ((g - 1) % 50) + 1, g
FROM generate_series(1, 5000) g;
ANALYZE t_dim_dups_semi;

CREATE TEMP TABLE t_fact_semi (
    id  int4 NOT NULL,
    k   int4 NOT NULL,
    grp int4 NOT NULL,
    val int4 NOT NULL
);

INSERT INTO t_fact_semi
SELECT g, ((g * 7) % 100) + 1, g % 5, (g % 15) + 1
FROM generate_series(1, 12000) g;

CREATE INDEX t_fact_semi_col ON t_fact_semi USING sift_col (k, grp, val);
ANALYZE t_fact_semi;

SELECT pg_temp.check_parity($$
    SELECT f.grp, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_semi f
    WHERE EXISTS (SELECT 1 FROM t_dim_dups_semi d WHERE d.k = f.k)
    GROUP BY f.grp
    ORDER BY f.grp
$$) AS t3_15_semi_parity;

SELECT pg_temp.check_parity($$
    SELECT f.grp, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_semi f
    JOIN t_dim_dups_semi d ON d.k = f.k
    GROUP BY f.grp
    ORDER BY f.grp
$$) AS t3_15_inner_parity;

-- Verify semi-join deduplicates duplicate keys during build (lower Peak Memory than inner join)
WITH semi_j AS (
    SELECT pg_temp.find_node(
        pg_temp.plan_json($$
            SELECT f.grp, count(*) AS cnt, sum(f.val) AS s
            FROM t_fact_semi f
            WHERE EXISTS (SELECT 1 FROM t_dim_dups_semi d WHERE d.k = f.k)
            GROUP BY f.grp
        $$)->0->'Plan', 'Node Type', 'Custom Scan') AS n
),
inner_j AS (
    SELECT pg_temp.find_node(
        pg_temp.plan_json($$
            SELECT f.grp, count(*) AS cnt, sum(f.val) AS s
            FROM t_fact_semi f
            JOIN t_dim_dups_semi d ON d.k = f.k
            GROUP BY f.grp
        $$)->0->'Plan', 'Node Type', 'Custom Scan') AS n
)
SELECT (semi_j.n IS NOT NULL AND inner_j.n IS NOT NULL) AS both_sift_agg,
       (semi_j.n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint
       < (inner_j.n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint AS semi_smaller_than_inner
FROM semi_j, inner_j;

-- ============================================================================
-- T3-16: Batch aggregate shared selection masks (8 filtered sums, 2 predicates)
-- ============================================================================
CREATE TEMP TABLE t_fact_batch (
    id  int4 NOT NULL,
    grp int4 NOT NULL,
    p   int4 NOT NULL,
    v1  int4 NOT NULL,
    v2  int4 NOT NULL,
    v3  int4 NOT NULL,
    v4  int4 NOT NULL,
    v5  int4 NOT NULL,
    v6  int4 NOT NULL,
    v7  int4 NOT NULL,
    v8  int4 NOT NULL
);

INSERT INTO t_fact_batch
SELECT g, g % 8, (g % 3) + 1,
       g % 5, g % 7, g % 9, g % 11, g % 13, g % 17, g % 19, g % 23
FROM generate_series(1, 4096) g;

CREATE INDEX t_fact_batch_col ON t_fact_batch USING sift_col (id, grp, p, v1, v2, v3, v4, v5, v6, v7, v8);
ANALYZE t_fact_batch;

CREATE TEMP TABLE t_dim_grp (
    grp   int4 PRIMARY KEY,
    label text NOT NULL
);

INSERT INTO t_dim_grp SELECT g, 'g_' || g FROM generate_series(0, 7) g;
ANALYZE t_dim_grp;

SET sift.agg_force = on;

SELECT pg_temp.check_parity($$
    SELECT g.label,
           sum(u.v1) FILTER (WHERE u.p = 1) AS s1,
           sum(u.v2) FILTER (WHERE u.p = 1) AS s2,
           sum(u.v3) FILTER (WHERE u.p = 1) AS s3,
           sum(u.v4) FILTER (WHERE u.p = 1) AS s4,
           sum(u.v5) FILTER (WHERE u.p = 2) AS s5,
           sum(u.v6) FILTER (WHERE u.p = 2) AS s6,
           sum(u.v7) FILTER (WHERE u.p = 2) AS s7,
           sum(u.v8) FILTER (WHERE u.p = 2) AS s8
    FROM t_dim_grp g
    JOIN (
        SELECT id, grp, p,
               min(v1) AS v1, min(v2) AS v2, min(v3) AS v3, min(v4) AS v4,
               min(v5) AS v5, min(v6) AS v6, min(v7) AS v7, min(v8) AS v8
        FROM t_fact_batch
        GROUP BY id, grp, p
        OFFSET 0
    ) u ON u.grp = g.grp
    GROUP BY g.label
    ORDER BY g.label
$$) AS t3_16_shared_filter_parity;

WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT g.label,
               sum(u.v1) FILTER (WHERE u.p = 1) AS s1,
               sum(u.v2) FILTER (WHERE u.p = 1) AS s2,
               sum(u.v3) FILTER (WHERE u.p = 1) AS s3,
               sum(u.v4) FILTER (WHERE u.p = 1) AS s4,
               sum(u.v5) FILTER (WHERE u.p = 2) AS s5,
               sum(u.v6) FILTER (WHERE u.p = 2) AS s6,
               sum(u.v7) FILTER (WHERE u.p = 2) AS s7,
               sum(u.v8) FILTER (WHERE u.p = 2) AS s8
        FROM t_dim_grp g
        JOIN (
            SELECT id, grp, p,
                   min(v1) AS v1, min(v2) AS v2, min(v3) AS v3, min(v4) AS v4,
                   min(v5) AS v5, min(v6) AS v6, min(v7) AS v7, min(v8) AS v8
            FROM t_fact_batch
            GROUP BY id, grp, p
            OFFSET 0
        ) u ON u.grp = g.grp
        GROUP BY g.label
    $$) AS plan
),
bagg AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Custom Plan Provider', 'Sift Batch Aggregate') AS n FROM j
)
SELECT n IS NOT NULL AS has_batch_agg,
       (n->>'Shared Filters')::int = 2 AS shared_two_predicates
FROM bagg;

RESET sift.agg_force;
DROP TABLE t_dim_code, t_fact_dict, t_fact_comp, t_dim_comp, t_dim_dups_semi, t_fact_semi, t_fact_batch, t_dim_grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
